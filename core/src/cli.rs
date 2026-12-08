use std::io::{self, IsTerminal, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::abi::bus::{BusEvent, EventBus};
use crate::abi::capabilities::Capabilities;
use crate::abi::{BrainStats, ChatMessage, ChatRole, CoreResult, ThinkingGear};
use crate::brain::{self, BrainEngine};
use crate::capsule::{PatchProposal, SessionBundle};
use crate::config::Config;
use crate::flywheel::{self, VerifiedEdit};
use crate::hands::{self, oracle, StagedFile};

pub fn print_help() {
    println!(
        "tsanga v0.4\n\
         Usage:\n\
         \ttsanga                                        Interactive REPL (reads stdin if piped)\n\
         \ttsanga -p \"prompt\"                            Single prompt and exit\n\
         \ttsanga --caps                                 Show active capabilities\n\
         \ttsanga --import-api <kind> <src> <out.cap>    Build binary TSCAP001 capsule (kind: godot|json)\n\
         \ttsanga --map <project_dir>                    Print compressed AST RepoMap\n\
         \ttsanga --api <ClassName>                      Inspect class methods/signals/constants\n\
         \ttsanga --replay <file>                        Verify and print an event trace\n\
         Flags: --project <dir> | --capsule <name> | --patch | --apply | --yes | --fast | --deep | --no-trace | --model <path> | --root <dir>"
    );
}

pub struct TurnContext<'a> {
    pub system_prefix: Option<&'a str>,
    pub context_tail: Option<&'a str>,
    pub grammar: Option<&'a str>,
}

pub struct PatchOptions {
    pub two_phase: bool,
    pub apply: bool,
    pub auto_yes: bool,
}

pub fn run_turn(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    history: &mut Vec<ChatMessage>,
    gear: ThinkingGear,
    cancel: &AtomicBool,
    tctx: &TurnContext<'_>,
    prompt: &str,
    stream_to_stdout: bool,
) -> CoreResult<(BrainStats, String)> {
    cancel.store(false, Ordering::Relaxed);
    let effective_prompt = match tctx.context_tail {
        Some(ctx) if !ctx.is_empty() => format!("{ctx}\nTask: {prompt}"),
        _ => prompt.to_string(),
    };
    history.push(ChatMessage {
        role: ChatRole::User,
        content: effective_prompt,
    });
    let sys_ref = tctx.system_prefix.unwrap_or(&cfg.system_prompt);
    let dropped = brain::trim_history(
        history,
        sys_ref,
        cfg.ctx_size,
        cfg.max_tokens_for(gear),
    );
    if dropped > 0 {
        eprintln!("[context] trimmed {dropped} oldest message(s)");
    }

    let req = brain::build_request(
        cfg,
        tctx.system_prefix,
        history,
        gear,
        tctx.grammar.map(str::to_string),
    );
    bus.emit(BusEvent::PromptSent {
        gear: gear.as_str().into(),
        msg_count: req.messages.len(),
    });

    let is_tty = io::stdout().is_terminal();
    let use_ansi = stream_to_stdout && is_tty;
    let mut in_reasoning = false;
    let mut printed_stdout = false;
    let resp = engine.complete(&req, cancel, &mut |chunk, is_reason| {
        if !stream_to_stdout {
            return;
        }
        if is_reason {
            if is_tty {
                if !in_reasoning {
                    print!("\x1b[2m[think] ");
                    in_reasoning = true;
                }
                print!("{chunk}");
                let _ = io::stdout().flush();
                printed_stdout = true;
            } else {
                if !in_reasoning {
                    eprint!("[think] ");
                    in_reasoning = true;
                }
                eprint!("{chunk}");
                let _ = io::stderr().flush();
            }
        } else {
            if in_reasoning {
                if is_tty {
                    println!("\x1b[0m");
                } else {
                    eprintln!();
                }
                in_reasoning = false;
            }
            print!("{chunk}");
            let _ = io::stdout().flush();
            printed_stdout = true;
        }
    });

    if in_reasoning {
        if is_tty && use_ansi {
            print!("\x1b[0m");
        } else if !is_tty {
            eprintln!();
        }
    }
    if printed_stdout {
        println!();
    }

    match resp {
        Ok(r) => {
            if r.finish_reason.as_deref() == Some("length") {
                eprintln!("[warning] output truncated at max_tokens");
            }
            history.push(ChatMessage {
                role: ChatRole::Assistant,
                content: r.content.clone(),
            });
            bus.emit(BusEvent::ReplyDone {
                chars: r.content.len(),
                reasoning_chars: r.reasoning.len(),
                finish_reason: r.finish_reason.unwrap_or_else(|| "stop".into()),
                cache_n: r.stats.cache_n,
                prompt_n: r.stats.prompt_n,
                predicted_n: r.stats.predicted_n,
                tok_per_sec_x10: (r.stats.predicted_per_sec * 10.0) as u32,
            });
            Ok((r.stats, r.content))
        }
        Err(e) => {
            history.pop();
            bus.emit(BusEvent::Error {
                source: engine.name().into(),
                message: e.clone(),
            });
            Err(e)
        }
    }
}

pub fn run_patch_verified(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    bundle: &mut SessionBundle,
    opts: &PatchOptions,
    cancel: &AtomicBool,
    prompt: &str,
) -> CoreResult<BrainStats> {
    let prep = bundle.prepare_turn(prompt, true)?;
    let mut hist: Vec<ChatMessage> = Vec::new();
    let mut last_stats: BrainStats;
    let mut raw_json: String;

    if opts.two_phase {
        let shared_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: prep.context_tail.as_deref(),
            grammar: None,
        };
        let draft_prompt = format!(
            "{prompt}\n\nShow the complete updated function or code block cleanly. Keep thinking concise."
        );
        let (_, draft_answer) = run_turn(
            engine,
            bus,
            cfg,
            &mut hist,
            ThinkingGear::Deep,
            cancel,
            &shared_tctx,
            &draft_prompt,
            false,
        )?;

        let pack_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: None,
            grammar: prep.grammar.as_deref(),
        };
        let (st2, json_out) = if draft_answer.trim().is_empty() {
            eprintln!("[warning] deep draft produced no final text; packing directly from context");
            hist.clear();
            let fallback_tctx = TurnContext {
                system_prefix: prep.system_override.as_deref(),
                context_tail: prep.context_tail.as_deref(),
                grammar: prep.grammar.as_deref(),
            };
            let fallback_prompt = format!(
                "Output ONLY valid JSON matching the schema. Put a short step-by-step plan in \"plan\", then \"edits\" with inclusive 1-based start_line/end_line (not exceeding END FILE line count) and no L-prefixes in \"replace\".\nTask: {prompt}"
            );
            run_turn(
                engine,
                bus,
                cfg,
                &mut hist,
                ThinkingGear::Fast,
                cancel,
                &fallback_tctx,
                &fallback_prompt,
                false,
            )?
        } else {
            let pack_prompt = "Pack your solution above into valid JSON matching the schema. Put a short plan in \"plan\", and in \"edits\" set inclusive 1-based \"start_line\" and \"end_line\" (never exceeding the line count in END FILE) of the modified function, with no L-prefixes in \"replace\".".to_string();
            run_turn(
                engine,
                bus,
                cfg,
                &mut hist,
                ThinkingGear::Fast,
                cancel,
                &pack_tctx,
                &pack_prompt,
                false,
            )?
        };
        last_stats = st2;
        raw_json = json_out;
    } else {
        let direct_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: prep.context_tail.as_deref(),
            grammar: prep.grammar.as_deref(),
        };
        let direct_prompt = format!(
            "{prompt}\n\nOutput ONLY valid JSON matching the schema with inclusive 1-based start_line/end_line and no L-prefixes in \"replace\"."
        );
        let (st, json_out) = run_turn(
            engine,
            bus,
            cfg,
            &mut hist,
            ThinkingGear::Fast,
            cancel,
            &direct_tctx,
            &direct_prompt,
            false,
        )?;
        last_stats = st;
        raw_json = json_out;
    }

    let max_attempts = cfg.max_repair_attempts.max(1);
    let mut final_proposal: Option<PatchProposal> = None;
    let mut final_staged: Vec<StagedFile> = Vec::new();

    for attempt in 1..=max_attempts {
        match verify_candidate(cfg, bundle, &raw_json) {
            Ok((proposal, staged)) => {
                final_proposal = Some(proposal);
                final_staged = staged;
                println!("[oracle] PASS on attempt {attempt}/{max_attempts}");
                break;
            }
            Err(errs) => {
                eprintln!("[oracle] attempt {attempt}/{max_attempts} failed:");
                for e in &errs {
                    eprintln!("  [FAIL] {e}");
                }
                if attempt == max_attempts {
                    break;
                }
                let mut repair_hist = Vec::with_capacity(3);
                let pinned_user = match prep.context_tail.as_deref() {
                    Some(ctx) if !ctx.is_empty() => format!("{ctx}\nTask: {prompt}"),
                    _ => prompt.to_string(),
                };
                repair_hist.push(ChatMessage {
                    role: ChatRole::User,
                    content: pinned_user,
                });
                repair_hist.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: raw_json.clone(),
                });
                let hints = bundle.error_hints(&errs);
                let hint_block = if hints.is_empty() {
                    String::new()
                } else {
                    format!("\nValid API signatures:\n- {}", hints.join("\n- "))
                };
                let repair_prompt = format!(
                    "Fix ALL errors below and output ONLY the corrected JSON patch:\n- {}{hint_block}",
                    errs.join("\n- ")
                );
                let repair_tctx = TurnContext {
                    system_prefix: prep.system_override.as_deref(),
                    context_tail: None,
                    grammar: prep.grammar.as_deref(),
                };
                let (st_rep, rep_json) = run_turn(
                    engine,
                    bus,
                    cfg,
                    &mut repair_hist,
                    ThinkingGear::Fast,
                    cancel,
                    &repair_tctx,
                    &repair_prompt,
                    false,
                )?;
                last_stats = st_rep;
                raw_json = rep_json;
            }
        }
    }

    let Some(proposal) = final_proposal else {
        println!("{raw_json}");
        return Err(format!("patch verification failed after {max_attempts} attempt(s)"));
    };

    println!("[plan] {}", proposal.plan);
    if final_staged.is_empty() {
        println!("[info] no file edits proposed");
        return Ok(last_stats);
    }

    for f in &final_staged {
        if f.normalized_indent {
            println!("[indent] adapted indentation for {}", f.rel_path);
        }
    }
    let use_ansi = io::stdout().is_terminal();
    let diff = hands::format_diff(&final_staged, use_ansi);
    print!("{diff}");

    if !opts.apply {
        println!("[dry-run] files untouched; pass --apply to write changes");
        return Ok(last_stats);
    }

    let confirmed = if opts.auto_yes {
        true
    } else if io::stdin().is_terminal() {
        print!("Apply edits to {} file(s)? [y/N]: ", final_staged.len());
        let _ = io::stdout().flush();
        let mut ans = String::new();
        io::stdin()
            .read_line(&mut ans)
            .map_err(|e| format!("failed to read confirmation: {e}"))?;
        matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    } else {
        println!("[dry-run] non-interactive stdin without --yes; files untouched");
        false
    };

    if !confirmed {
        println!("[cancelled] edits not applied");
        return Ok(last_stats);
    }

    let proj_root = bundle
        .project
        .as_ref()
        .map(|p| p.root.as_path())
        .ok_or("no project root available for atomic commit")?;
    let backup = hands::commit_with_backup(proj_root, &cfg.backups_dir, &final_staged)?;
    println!("[applied] {} file(s) updated | backup: {}", final_staged.len(), backup.display());

    let verified_edits: Vec<VerifiedEdit> = proposal
        .edits
        .iter()
        .map(|e| VerifiedEdit {
            file: e.file.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            replace: e.replace.clone(),
        })
        .collect();
    let oracle_tag = bundle.oracle_tag();
    let saved = flywheel::save_verified(
        &cfg.verified_dir,
        &bundle.loaded_names,
        prompt,
        &proposal.plan,
        &verified_edits,
        &oracle_tag,
    )?;
    println!("[flywheel] saved verified sample -> {}", saved.display());

    Ok(last_stats)
}

fn verify_candidate(
    cfg: &Config,
    bundle: &SessionBundle,
    raw_json: &str,
) -> Result<(PatchProposal, Vec<StagedFile>), Vec<String>> {
    let proposal = bundle
        .parse_proposal(raw_json)
        .map_err(|e| vec![e])?;

    let static_errs = bundle.verify_proposal_static(&proposal);
    if !static_errs.is_empty() {
        return Err(static_errs);
    }

    let project_files = bundle
        .project
        .as_ref()
        .map(|p| p.files.as_slice())
        .unwrap_or(&[]);
    let staged = hands::stage_proposal(project_files, &proposal)
        .map_err(|e| vec![e])?;
    if staged.is_empty() {
        return Ok((proposal, staged));
    }

    let work_root = cfg.root.join("run");
    let proj_root = bundle.project.as_ref().map(|p| p.root.as_path());
    let sandbox = oracle::Sandbox::create(
        proj_root,
        &staged,
        &work_root,
        &bundle.sandbox_files,
        &bundle.sandbox_exts,
    )
    .map_err(|e| vec![e])?;

    let oracle_errs = oracle::run_oracles(
        &cfg.tools,
        &bundle.oracles,
        &sandbox.dir,
        &staged,
        cfg.oracle_timeout_secs,
    )
    .map_err(|e| vec![e])?;

    if oracle_errs.is_empty() {
        Ok((proposal, staged))
    } else {
        Err(oracle_errs)
    }
}

pub fn run_piped(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    bundle: &mut SessionBundle,
    gear: ThinkingGear,
    patch_mode: bool,
    patch_opts: &PatchOptions,
    cancel: &AtomicBool,
) -> CoreResult<()> {
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| format!("failed to read stdin: {e}"))?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let st = if patch_mode {
        run_patch_verified(engine, bus, cfg, bundle, patch_opts, cancel, trimmed)?
    } else {
        let prep = bundle.prepare_turn(trimmed, false)?;
        let tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: prep.context_tail.as_deref(),
            grammar: None,
        };
        let mut history = Vec::new();
        let (st, _) = run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, trimmed, true)?;
        st
    };
    print_stats_line(&st, bus);
    Ok(())
}

pub fn run_interactive(
    engine: &BrainEngine,
    bus: &mut EventBus,
    caps: &Capabilities,
    cfg: &Config,
    bundle: &mut SessionBundle,
    mut gear: ThinkingGear,
    cancel: &Arc<AtomicBool>,
) -> CoreResult<()> {
    if !io::stdin().is_terminal() {
        let opts = PatchOptions {
            two_phase: false,
            apply: false,
            auto_yes: false,
        };
        return run_piped(engine, bus, cfg, bundle, gear, false, &opts, cancel);
    }

    println!(
        "mode: {} | backend: {} ({})",
        caps.mode_label(),
        engine.name(),
        if engine.is_healthy() { "ok" } else { "unhealthy" }
    );
    println!("commands: /fast, /deep, /paste, /caps, /stats, /clear, /help, /exit");

    let mut rl = DefaultEditor::new().map_err(|e| format!("terminal init failed: {e}"))?;
    let mut history: Vec<ChatMessage> = Vec::new();
    let mut last_stats = BrainStats::default();

    loop {
        let prompt_label = format!("ai[{}]> ", gear.as_str());
        match rl.readline(&prompt_label) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let _ = rl.add_history_entry(trimmed);

                match trimmed {
                    "/exit" | "/quit" => break,
                    "/fast" => {
                        gear = ThinkingGear::Fast;
                        println!("gear: fast (thinking off)");
                    }
                    "/deep" => {
                        gear = ThinkingGear::Deep;
                        println!("gear: deep (thinking on)");
                    }
                    "/caps" => caps.print_report(),
                    "/clear" => {
                        history.clear();
                        println!("history cleared");
                    }
                    "/help" => println!("commands: /fast, /deep, /paste, /caps, /stats, /clear, /exit"),
                    "/stats" => {
                        println!(
                            "last: cache_n={}, prompt_n={} ({:.1} ms), gen_n={}, speed={:.1} tok/s | history={} | events={}",
                            last_stats.cache_n,
                            last_stats.prompt_n,
                            last_stats.prompt_ms,
                            last_stats.predicted_n,
                            last_stats.predicted_per_sec,
                            history.len(),
                            bus.count()
                        );
                        if let Some(p) = bus.trace_path() {
                            println!("trace: {}", p.display());
                        }
                    }
                    "/paste" => match read_multiline_block(&mut rl) {
                        Ok(Some(block)) => {
                            let prep = bundle.prepare_turn(&block, false)?;
                            let tctx = TurnContext {
                                system_prefix: prep.system_override.as_deref(),
                                context_tail: prep.context_tail.as_deref(),
                                grammar: None,
                            };
                            match run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, &block, true) {
                                Ok((st, _)) => last_stats = st,
                                Err(e) if e == "generation cancelled" => eprintln!("[cancelled]"),
                                Err(e) => eprintln!("error: {e}"),
                            }
                        }
                        Ok(None) => println!("cancelled"),
                        Err(e) => eprintln!("error: {e}"),
                    },
                    _ => {
                        let prep = bundle.prepare_turn(trimmed, false)?;
                        let tctx = TurnContext {
                            system_prefix: prep.system_override.as_deref(),
                            context_tail: prep.context_tail.as_deref(),
                            grammar: None,
                        };
                        match run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, trimmed, true) {
                            Ok((st, _)) => last_stats = st,
                            Err(e) if e == "generation cancelled" => eprintln!("[cancelled]"),
                            Err(e) => eprintln!("error: {e}"),
                        }
                    }
                }
            }
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(format!("terminal read error: {e}")),
        }
    }
    Ok(())
}

fn read_multiline_block(rl: &mut DefaultEditor) -> CoreResult<Option<String>> {
    println!("multiline mode: finish with a line containing only '.' or '/end'");
    let mut lines = Vec::new();
    loop {
        match rl.readline("...> ") {
            Ok(l) => {
                let t = l.trim();
                if t == "." || t == "/end" {
                    break;
                }
                lines.push(l);
            }
            Err(ReadlineError::Interrupted) => return Ok(None),
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(format!("multiline read error: {e}")),
        }
    }
    let joined = lines.join("\n");
    if joined.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(joined))
    }
}

pub fn print_stats_line(st: &BrainStats, bus: &EventBus) {
    println!(
        "[stats] cache_n={} | prompt_n={} ({:.1} ms) | gen_n={} | {:.1} tok/s | events={}",
        st.cache_n, st.prompt_n, st.prompt_ms, st.predicted_n, st.predicted_per_sec, bus.count()
    );
    if let Some(p) = bus.trace_path() {
        println!("[trace] {}", p.display());
    }
}

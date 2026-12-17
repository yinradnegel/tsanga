use std::io::{self, IsTerminal, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::abi::bus::{BusEvent, EventBus};
use crate::abi::capabilities::Capabilities;
use crate::abi::{BrainStats, ChatMessage, ChatRole, CoreResult, ThinkingGear};
use crate::brain::{self, BrainEngine};
use crate::capsule::SessionBundle;
use crate::config::Config;
use crate::hands::pipeline::{self, PatchOptions};

pub fn print_help() {
    println!(
        "tsanga v0.5\n\
         Usage:\n\
         \ttsanga                                        Interactive REPL (reads stdin if piped)\n\
         \ttsanga -p \"prompt\"                            Single prompt and exit\n\
         \ttsanga --caps                                 Show active capabilities\n\
         \ttsanga --import-api <kind> <src> <out.cap>    Build binary TSCAP001 capsule (kind: godot|json)\n\
         \ttsanga --map <project_dir>                    Print compressed AST RepoMap\n\
         \ttsanga --api <ClassName>                      Inspect class methods/signals/constants\n\
         \ttsanga --replay <file>                        Verify and print an event trace\n\
         \ttsanga eval <suite.jsonl> [--out r.json]     Run deterministic benchmark suite\n\
         Flags: --project <dir> | --capsule <name> | --schema <file|json> | --patch | --apply | --yes | --fast | --deep | --no-trace | --model <path> | --root <dir>"
    );
}

pub struct TurnContext<'a> {
    pub system_prefix: Option<&'a str>,
    pub context_tail: Option<&'a str>,
    pub grammar: Option<&'a str>,
    pub json_schema: Option<&'a serde_json::Value>,
    pub pin_context_in_history: bool,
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
    let tail = tctx.context_tail.filter(|c| !c.is_empty());
    let schema_hint = tctx
        .json_schema
        .and_then(|s| serde_json::to_string(s).ok())
        .map(|s| format!("Return ONLY valid JSON matching this schema: {s}"));
    let prompt_with_ctx = match (tail, schema_hint.as_deref()) {
        (Some(ctx), Some(sh)) => format!("{ctx}\n{sh}\nTask: {prompt}"),
        (Some(ctx), None) => format!("{ctx}\nTask: {prompt}"),
        (None, Some(sh)) => format!("{sh}\nTask: {prompt}"),
        (None, None) => prompt.to_string(),
    };
    let stored_prompt = if tctx.pin_context_in_history {
        prompt_with_ctx.clone()
    } else {
        prompt.to_string()
    };
    history.push(ChatMessage {
        role: ChatRole::User,
        content: stored_prompt,
    });

    let sys_ref = tctx.system_prefix.unwrap_or(&cfg.system_prompt);
    let extra_tokens = if tctx.pin_context_in_history {
        0
    } else {
        tail.map_or(0, |c| (c.len() / 2) as u32)
    };
    let dropped = brain::trim_history(
        history,
        sys_ref,
        cfg.ctx_size.saturating_sub(extra_tokens),
        cfg.max_tokens_for(gear),
    );
    if dropped > 0 {
        eprintln!("[context] trimmed {dropped} oldest message(s)");
    }

    let mut req = brain::build_request(
        cfg,
        tctx.system_prefix,
        history,
        gear,
        tctx.grammar.map(str::to_string),
        tctx.json_schema.cloned(),
    );
    if !tctx.pin_context_in_history && tail.is_some() {
        if let Some(last) = req.messages.last_mut() {
            last.content = prompt_with_ctx;
        }
    }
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
        pipeline::run_patch_verified(engine, bus, cfg, bundle, patch_opts, cancel, trimmed)?
    } else {
        let prep = bundle.prepare_turn(trimmed, false)?;
        let tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: prep.context_tail.as_deref(),
            grammar: None,
            json_schema: bundle.output_schema.as_ref(),
            pin_context_in_history: false,
        };
        let mut history = Vec::new();
        let (st, content) = run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, trimmed, true)?;
        verify_schema_output(bundle.output_schema.as_ref(), &content)?;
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
        let prompt_label = format!("tsanga[{}]> ", gear.as_str());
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
                                json_schema: bundle.output_schema.as_ref(),
                                pin_context_in_history: false,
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
                            json_schema: bundle.output_schema.as_ref(),
                            pin_context_in_history: false,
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

pub fn verify_schema_output(schema: Option<&serde_json::Value>, content: &str) -> CoreResult<()> {
    let Some(s) = schema else {
        return Ok(());
    };
    let clean = crate::capsule::extract_json_object(content);
    let parsed: serde_json::Value = serde_json::from_str(clean)
        .map_err(|e| format!("schema check failed (invalid JSON): {e}"))?;
    let errs = crate::capsule::validate_json_against_schema(&parsed, s);
    if errs.is_empty() {
        Ok(())
    } else {
        Err(format!("schema check failed: {}", errs.join("; ")))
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

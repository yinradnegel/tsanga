use std::io::{self, IsTerminal, Write};
use std::sync::atomic::AtomicBool;

use crate::abi::bus::EventBus;
use crate::abi::{BrainStats, ChatMessage, CoreResult, ThinkingGear};
use crate::brain::BrainEngine;
use crate::capsule::{PatchProposal, SessionBundle};
use crate::cli::{self, TurnContext};
use crate::config::Config;
use crate::flywheel::{self, VerifiedEdit};
use crate::hands::{self, oracle, StagedFile};

pub struct PatchOptions {
    pub two_phase: bool,
    pub apply: bool,
    pub auto_yes: bool,
}

pub struct VerifiedPatchOutput {
    pub stats: BrainStats,
    pub proposal: PatchProposal,
    pub staged: Vec<StagedFile>,
}

pub fn run_patch_dry(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    bundle: &mut SessionBundle,
    two_phase: bool,
    seed: Option<i64>,
    cancel: &AtomicBool,
    prompt: &str,
) -> CoreResult<(BrainStats, Result<VerifiedPatchOutput, String>)> {
    let prep = bundle.prepare_turn(prompt, true)?;
    let mut hist: Vec<ChatMessage> = Vec::new();
    let mut total_stats = BrainStats::default();
    let mut raw_json: String;

    if two_phase {
        let shared_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: prep.context_tail.as_deref(),
            grammar: None,
            json_schema: None,
            pin_context_in_history: true,
            seed,
        };
        let draft_prompt = format!(
            "{prompt}\n\nShow the complete updated function or code block cleanly. Keep thinking concise."
        );
        let (st1, draft_answer) = cli::run_turn(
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
        cli::accumulate_stats(&mut total_stats, &st1);

        let pack_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: None,
            grammar: prep.grammar.as_deref(),
            json_schema: None,
            pin_context_in_history: true,
            seed,
        };
        let (st2, json_out) = if draft_answer.trim().is_empty() {
            eprintln!("[warning] deep draft produced no final text; packing directly from context");
            hist.clear();
            let fallback_tctx = TurnContext {
                system_prefix: prep.system_override.as_deref(),
                context_tail: prep.context_tail.as_deref(),
                grammar: prep.grammar.as_deref(),
                json_schema: None,
                pin_context_in_history: true,
                seed,
                };
            let fallback_prompt = format!(
                "Output ONLY valid JSON matching the schema. Put a short step-by-step plan in \"plan\", then \"edits\" with inclusive 1-based start_line/end_line (not exceeding END FILE line count) and no L-line prefixes (like L6#a3:) in \"replace\".\nTask: {prompt}"
            );
            cli::run_turn(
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
            let pack_prompt = "Pack your solution above into valid JSON matching the schema. Put a short plan in \"plan\", and in \"edits\" set inclusive 1-based \"start_line\" and \"end_line\" (never exceeding the line count in END FILE) of the modified function, with no L-line prefixes (like L6#a3:) in \"replace\".".to_string();
            cli::run_turn(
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
        cli::accumulate_stats(&mut total_stats, &st2);
        raw_json = json_out;
    } else {
        let direct_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: prep.context_tail.as_deref(),
            grammar: prep.grammar.as_deref(),
            json_schema: None,
            pin_context_in_history: true,
            seed,
        };
        let direct_prompt = format!(
            "{prompt}\n\nOutput ONLY valid JSON matching the schema with inclusive 1-based start_line/end_line and no L-prefixes in \"replace\"."
        );
        let (st, json_out) = cli::run_turn(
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
        cli::accumulate_stats(&mut total_stats, &st);
        raw_json = json_out;
    }

    let first_user_content = hist.first().map(|m| m.content.clone()).unwrap_or_else(|| {
        match prep.context_tail.as_deref() {
            Some(ctx) if !ctx.is_empty() => format!("{ctx}\nTask: {prompt}"),
            _ => prompt.to_string(),
        }
    });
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
                repair_hist.push(ChatMessage {
                    role: crate::abi::ChatRole::User,
                    content: first_user_content.clone(),
                });
                let compact_prev = if raw_json.len() > 600 {
                    let mut end = 600;
                    while end > 0 && !raw_json.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}... [truncated]", &raw_json[..end])
                } else {
                    raw_json.clone()
                };
                repair_hist.push(ChatMessage {
                    role: crate::abi::ChatRole::Assistant,
                    content: compact_prev,
                });
                let hints = bundle.error_hints(&errs);
                let hint_block = if hints.is_empty() {
                    String::new()
                } else {
                    format!("\nValid API signatures:\n- {}", hints.join("\n- "))
                };
                let no_change_hint = if errs.iter().any(|e| e.contains("no change")) {
                    "\nYour previous replacement matched the existing lines unchanged. You MUST modify the buggy code."
                } else {
                    ""
                };
                let repair_prompt = format!(
                    "Fix ALL errors below and output ONLY the corrected JSON patch with at least one edit. Never write 'L1:', 'L2:' prefixes in 'replace', and never include lines before start_line (keep any 'func ...' header line if start_line is a function header):\n- {}{no_change_hint}{hint_block}",
                    errs.join("\n- ")
                );
                let repair_tctx = TurnContext {
                    system_prefix: prep.system_override.as_deref(),
                    context_tail: None,
                    grammar: prep.grammar.as_deref(),
                    json_schema: None,
                    pin_context_in_history: true,
                    seed,
                        };
                let (st_rep, rep_json) = cli::run_turn(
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
                cli::accumulate_stats(&mut total_stats, &st_rep);
                raw_json = rep_json;
            }
        }
    }

    let Some(proposal) = final_proposal else {
        return Ok((
            total_stats,
            Err(format!("patch verification failed after {max_attempts} attempt(s): {raw_json}")),
        ));
    };

    Ok((
        total_stats.clone(),
        Ok(VerifiedPatchOutput {
            stats: total_stats,
            proposal,
            staged: final_staged,
        }),
    ))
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
    let (_, dry_res) = run_patch_dry(engine, bus, cfg, bundle, opts.two_phase, None, cancel, prompt)?;
    let out = dry_res?;
    let last_stats = out.stats;
    let proposal = out.proposal;
    let final_staged = out.staged;

    println!("[plan] {}", proposal.plan);
    if final_staged.is_empty() {
        println!("[info] no effective file changes");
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

pub fn verify_candidate(
    cfg: &Config,
    bundle: &SessionBundle,
    raw_json: &str,
) -> Result<(PatchProposal, Vec<StagedFile>), Vec<String>> {
    let proposal = bundle
        .parse_proposal(raw_json)
        .map_err(|e| vec![e])?;

    if proposal.edits.is_empty() && bundle.project.is_some() {
        return Err(vec!["edits array cannot be empty in patch mode".into()]);
    }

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
        return Err(vec!["proposed edits produced no change to target files".into()]);
    }
    let inv_errs = hands::invariants::check_staged_invariants(&staged);
    if !inv_errs.is_empty() {
        return Err(inv_errs);
    }

    let work_root = cfg.root.join("run");
    let proj_root = bundle.project.as_ref().map(|p| p.root.as_path());
    let sandbox = oracle::Sandbox::create(
        proj_root,
        &staged,
        &work_root,
        &bundle.sandbox_files,
        &bundle.sandbox_exts,
        &cfg.ignore_dirs,
    )
    .map_err(|e| vec![e])?;

    let oracle_errs = oracle::run_oracles(
        &cfg.root,
        cfg.sandbox_mode,
        &cfg.sandbox_ro_binds,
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

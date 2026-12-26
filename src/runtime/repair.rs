use std::io::{self, IsTerminal, Write};

use crate::config::Config;
use crate::patch::{self, PatchProposal, StagedFile};
use crate::runtime::{self, RuntimeCtx, SessionBundle, TurnContext};
use crate::sandbox::bwrap::{self, SandboxPolicy};
use crate::trace::verified::{self, VerifiedEdit};
use crate::types::{BrainStats, ChatMessage, ChatRole, CoreResult, ThinkingGear};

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

struct RepairFail<'a> {
    first_user_content: &'a str,
    prev_json: &'a str,
    errs: &'a [String],
    seed: Option<i64>,
}

pub fn run_patch_dry(
    rt: &mut RuntimeCtx<'_>,
    bundle: &mut SessionBundle,
    two_phase: bool,
    seed: Option<i64>,
    prompt: &str,
) -> CoreResult<(BrainStats, Result<VerifiedPatchOutput, String>)> {
    let prep = bundle.prepare_turn(prompt, true)?;
    let mut hist: Vec<ChatMessage> = Vec::new();
    let mut total_stats = BrainStats::default();
    let mut raw_json = if two_phase {
        run_two_phase_patch(rt, &prep, &mut hist, seed, prompt, &mut total_stats)?
    } else {
        run_direct_patch(rt, &prep, &mut hist, seed, prompt, &mut total_stats)?
    };

    let first_user_content = hist.first().map(|m| m.content.clone()).unwrap_or_else(|| {
        match prep.context_tail.as_deref() {
            Some(ctx) if !ctx.is_empty() => format!("{ctx}\nTask: {prompt}"),
            _ => prompt.to_string(),
        }
    });
    let max_attempts = rt.cfg.max_repair_attempts.max(1);
    let mut final_proposal: Option<PatchProposal> = None;
    let mut final_staged: Vec<StagedFile> = Vec::new();
    let mut reusable_sandbox: Option<bwrap::Sandbox> = None;

    for attempt in 1..=max_attempts {
        match verify_with_sandbox(rt.cfg, bundle, &raw_json, &mut reusable_sandbox) {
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
                let fail = RepairFail {
                    first_user_content: &first_user_content,
                    prev_json: &raw_json,
                    errs: &errs,
                    seed,
                };
                raw_json = run_repair_attempt(rt, bundle, &prep, &fail, &mut total_stats)?;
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

fn run_two_phase_patch(
    rt: &mut RuntimeCtx<'_>,
    prep: &runtime::TurnPreparation,
    hist: &mut Vec<ChatMessage>,
    seed: Option<i64>,
    prompt: &str,
    total_stats: &mut BrainStats,
) -> CoreResult<String> {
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
    let (st1, draft_answer) = runtime::run_turn(rt, hist, ThinkingGear::Deep, &shared_tctx, &draft_prompt, false)?;
    runtime::accumulate_stats(total_stats, &st1);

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
        runtime::run_turn(rt, hist, ThinkingGear::Fast, &fallback_tctx, &fallback_prompt, false)?
    } else {
        let pack_tctx = TurnContext {
            system_prefix: prep.system_override.as_deref(),
            context_tail: None,
            grammar: prep.grammar.as_deref(),
            json_schema: None,
            pin_context_in_history: true,
            seed,
        };
        let pack_prompt = "Pack your solution above into valid JSON matching the schema. Put a short plan in \"plan\", and in \"edits\" set inclusive 1-based \"start_line\" and \"end_line\" (never exceeding the line count in END FILE) of the modified function, with no L-line prefixes (like L6#a3:) in \"replace\".";
        runtime::run_turn(rt, hist, ThinkingGear::Fast, &pack_tctx, pack_prompt, false)?
    };
    runtime::accumulate_stats(total_stats, &st2);
    Ok(json_out)
}

fn run_direct_patch(
    rt: &mut RuntimeCtx<'_>,
    prep: &runtime::TurnPreparation,
    hist: &mut Vec<ChatMessage>,
    seed: Option<i64>,
    prompt: &str,
    total_stats: &mut BrainStats,
) -> CoreResult<String> {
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
    let (st, json_out) = runtime::run_turn(rt, hist, ThinkingGear::Fast, &direct_tctx, &direct_prompt, false)?;
    runtime::accumulate_stats(total_stats, &st);
    Ok(json_out)
}

fn run_repair_attempt(
    rt: &mut RuntimeCtx<'_>,
    bundle: &SessionBundle,
    prep: &runtime::TurnPreparation,
    fail: &RepairFail<'_>,
    total_stats: &mut BrainStats,
) -> CoreResult<String> {
    let mut repair_hist = Vec::with_capacity(3);
    repair_hist.push(ChatMessage {
        role: ChatRole::User,
        content: fail.first_user_content.to_string(),
    });
    let compact_prev = if fail.prev_json.len() > 1200 {
        let mut end = 1200;
        while end > 0 && !fail.prev_json.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}... [truncated]", &fail.prev_json[..end])
    } else {
        fail.prev_json.to_string()
    };
    repair_hist.push(ChatMessage {
        role: ChatRole::Assistant,
        content: compact_prev,
    });
    let hints = bundle.error_hints(fail.errs);
    let hint_block = if hints.is_empty() {
        String::new()
    } else {
        format!("\nValid API signatures:\n- {}", hints.join("\n- "))
    };
    let no_change_hint = if fail.errs.iter().any(|e| e.contains("no change")) {
        "\nYour previous replacement matched the existing lines unchanged. You MUST modify the buggy code."
    } else {
        ""
    };
    let repair_prompt = format!(
        "Fix ALL errors below and output ONLY the corrected JSON patch with at least one edit. Never write 'L1:', 'L2:' prefixes in 'replace', and never include lines before start_line (keep any 'func ...' header line if start_line is a function header):\n- {}{no_change_hint}{hint_block}",
        fail.errs.join("\n- ")
    );
    let repair_tctx = TurnContext {
        system_prefix: prep.system_override.as_deref(),
        context_tail: None,
        grammar: prep.grammar.as_deref(),
        json_schema: None,
        pin_context_in_history: true,
        seed: fail.seed,
    };
    let (st_rep, rep_json) = runtime::run_turn(rt, &mut repair_hist, ThinkingGear::Fast, &repair_tctx, &repair_prompt, false)?;
    runtime::accumulate_stats(total_stats, &st_rep);
    Ok(rep_json)
}

pub fn run_patch_verified(
    rt: &mut RuntimeCtx<'_>,
    bundle: &mut SessionBundle,
    opts: &PatchOptions,
    prompt: &str,
) -> CoreResult<BrainStats> {
    let (_, dry_res) = run_patch_dry(rt, bundle, opts.two_phase, None, prompt)?;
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
    let diff = patch::format_diff(&final_staged, use_ansi);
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
    let backup = patch::commit_with_backup(proj_root, &rt.cfg.backups_dir, &final_staged)?;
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
    let saved = verified::save_verified(
        &rt.cfg.verified_dir,
        &bundle.loaded_names,
        prompt,
        &proposal.plan,
        &verified_edits,
        &oracle_tag,
    )?;
    println!("[verified] saved sample -> {}", saved.display());

    Ok(last_stats)
}

pub fn verify_candidate(
    cfg: &Config,
    bundle: &SessionBundle,
    raw_json: &str,
) -> Result<(PatchProposal, Vec<StagedFile>), Vec<String>> {
    let mut one_shot = None;
    verify_with_sandbox(cfg, bundle, raw_json, &mut one_shot)
}

fn verify_with_sandbox(
    cfg: &Config,
    bundle: &SessionBundle,
    raw_json: &str,
    reusable_sandbox: &mut Option<bwrap::Sandbox>,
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
    let staged = patch::stage_proposal(project_files, &proposal)
        .map_err(|e| vec![e])?;
    if staged.is_empty() {
        return Err(vec!["proposed edits produced no change to target files".into()]);
    }
    let inv_errs = patch::invariants::check_staged_invariants(&staged);
    if !inv_errs.is_empty() {
        return Err(inv_errs);
    }

    let sandbox_dir = match reusable_sandbox.as_mut() {
        Some(sbx) => {
            sbx.restage(&staged).map_err(|e| vec![e])?;
            sbx.dir.clone()
        }
        None => {
            let work_root = cfg.root.join("run");
            let proj_root = bundle.project.as_ref().map(|p| p.root.as_path());
            let sbx = bwrap::Sandbox::create(
                proj_root,
                &staged,
                &work_root,
                &bundle.sandbox_files,
                &bundle.sandbox_exts,
                &cfg.ignore_dirs,
            )
            .map_err(|e| vec![e])?;
            let dir = sbx.dir.clone();
            *reusable_sandbox = Some(sbx);
            dir
        }
    };

    let policy = SandboxPolicy {
        root: &cfg.root,
        mode: cfg.sandbox_mode,
        ro_binds: &cfg.sandbox_ro_binds,
        tools: &cfg.tools,
        timeout_secs: cfg.oracle_timeout_secs,
    };
    let oracle_errs = bwrap::run_oracles(&policy, &bundle.oracles, &sandbox_dir, &staged)
        .map_err(|e| vec![e])?;

    if oracle_errs.is_empty() {
        Ok((proposal, staged))
    } else {
        Err(oracle_errs)
    }
}

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::abi::bus::{BusEvent, EventBus};
use crate::abi::{BrainStats, ChatMessage, ChatRole, CoreResult, ThinkingGear};
use crate::brain::{self, BrainEngine};
use crate::config::Config;

#[derive(Default)]
pub struct TurnContext<'a> {
    pub system_prefix: Option<&'a str>,
    pub context_tail: Option<&'a str>,
    pub grammar: Option<&'a str>,
    pub json_schema: Option<&'a serde_json::Value>,
    pub pin_context_in_history: bool,
    pub seed: Option<i64>,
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
        let tail_len = tail.map_or(0, |c| c.len());
        let sh_len = schema_hint.as_deref().map_or(0, |s| s.len());
        ((tail_len + sh_len) / 2) as u32
    };
    let dropped = brain::trim_history(
        history,
        sys_ref,
        cfg.ctx_size.saturating_sub(extra_tokens),
        cfg.max_tokens_for(gear),
        tctx.pin_context_in_history,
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
        tctx.seed,
    );
    if !tctx.pin_context_in_history && (tail.is_some() || schema_hint.is_some()) {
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

pub fn accumulate_stats(acc: &mut BrainStats, next: &BrainStats) {
    acc.cache_n = acc.cache_n.saturating_add(next.cache_n);
    acc.prompt_n = acc.prompt_n.saturating_add(next.prompt_n);
    acc.prompt_ms += next.prompt_ms;
    acc.predicted_n = acc.predicted_n.saturating_add(next.predicted_n);
    if next.predicted_per_sec > 0.0 {
        acc.predicted_per_sec = next.predicted_per_sec;
    }
}

pub fn run_turn_dccd(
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
    let use_dccd = !matches!(gear, ThinkingGear::Fast)
        || tctx.context_tail.filter(|c| !c.is_empty()).is_none();
    let Some(schema) = tctx.json_schema.filter(|_| use_dccd) else {
        return run_turn(engine, bus, cfg, history, gear, cancel, tctx, prompt, stream_to_stdout);
    };

    let mut work_hist = history.clone();
    let mut total_stats = BrainStats::default();
    let draft_tctx = TurnContext {
        system_prefix: tctx.system_prefix,
        context_tail: tctx.context_tail,
        grammar: None,
        json_schema: None,
        pin_context_in_history: true,
        seed: tctx.seed,
    };
    let draft_prompt = format!(
        "{prompt}\n\nSolve step by step and state the exact final answer clearly before any JSON formatting."
    );
    let (st1, draft_answer) = run_turn(
        engine,
        bus,
        cfg,
        &mut work_hist,
        gear,
        cancel,
        &draft_tctx,
        &draft_prompt,
        false,
    )?;
    accumulate_stats(&mut total_stats, &st1);

    let mut final_json = if draft_answer.trim().is_empty() {
        work_hist = history.clone();
        let fallback_tctx = TurnContext {
            system_prefix: tctx.system_prefix,
            context_tail: tctx.context_tail,
            grammar: None,
            json_schema: Some(schema),
            pin_context_in_history: true,
            seed: tctx.seed,
        };
        let (st2, out) = run_turn(
            engine,
            bus,
            cfg,
            &mut work_hist,
            ThinkingGear::Fast,
            cancel,
            &fallback_tctx,
            prompt,
            stream_to_stdout,
        )?;
        accumulate_stats(&mut total_stats, &st2);
        out
    } else {
        let pack_tctx = TurnContext {
            system_prefix: tctx.system_prefix,
            context_tail: None,
            grammar: None,
            json_schema: Some(schema),
            pin_context_in_history: true,
            seed: tctx.seed,
        };
        let pack_prompt = "Using the original task and your analysis above, output ONLY valid JSON matching the schema. Keep string field values exact and concise without repeating data that belongs in separate schema fields.";
        let (st2, out) = run_turn(
            engine,
            bus,
            cfg,
            &mut work_hist,
            ThinkingGear::Fast,
            cancel,
            &pack_tctx,
            pack_prompt,
            stream_to_stdout,
        )?;
        accumulate_stats(&mut total_stats, &st2);
        out
    };

    if let Err(err_msg) = verify_schema_output(Some(schema), &final_json) {
        let rep_tctx = TurnContext {
            system_prefix: tctx.system_prefix,
            context_tail: None,
            grammar: None,
            json_schema: Some(schema),
            pin_context_in_history: true,
            seed: tctx.seed,
        };
        let rep_prompt = format!("Fix this schema validation error and output ONLY valid JSON: {err_msg}");
        if let Ok((st_rep, fixed)) = run_turn(
            engine,
            bus,
            cfg,
            &mut work_hist,
            ThinkingGear::Fast,
            cancel,
            &rep_tctx,
            &rep_prompt,
            false,
        ) {
            accumulate_stats(&mut total_stats, &st_rep);
            final_json = fixed;
        }
    }

    let stored_user = if tctx.pin_context_in_history {
        match tctx.context_tail.filter(|c| !c.is_empty()) {
            Some(ctx) => format!("{ctx}\nTask: {prompt}"),
            None => prompt.to_string(),
        }
    } else {
        prompt.to_string()
    };
    history.push(ChatMessage {
        role: ChatRole::User,
        content: stored_user,
    });
    history.push(ChatMessage {
        role: ChatRole::Assistant,
        content: final_json.clone(),
    });

    Ok((total_stats, final_json))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_schema_and_accumulates_stats() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["ok"],
            "properties": { "ok": { "type": "boolean" } }
        });
        assert!(verify_schema_output(Some(&schema), "{\"ok\": true}").is_ok());
        assert!(verify_schema_output(Some(&schema), "{\"ok\": 1}").is_err());

        let mut acc = BrainStats::default();
        accumulate_stats(&mut acc, &BrainStats { cache_n: 10, prompt_n: 20, prompt_ms: 12.0, predicted_n: 5, predicted_per_sec: 50.0 });
        accumulate_stats(&mut acc, &BrainStats { cache_n: 30, prompt_n: 5, prompt_ms: 3.0, predicted_n: 10, predicted_per_sec: 65.0 });
        assert_eq!(acc.cache_n, 40);
        assert_eq!(acc.prompt_n, 25);
        assert_eq!(acc.predicted_n, 15);
        assert!((acc.predicted_per_sec - 65.0).abs() < 0.01);
    }
}

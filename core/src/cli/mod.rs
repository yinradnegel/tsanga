pub mod turn;

use std::io::{self, IsTerminal, Read};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::abi::bus::EventBus;
use crate::abi::capabilities::Capabilities;
use crate::abi::{BrainStats, ChatMessage, CoreResult, ThinkingGear};
use crate::brain::BrainEngine;
use crate::capsule::SessionBundle;
use crate::config::Config;
use crate::hands::pipeline::{self, PatchOptions};

pub use turn::{TurnContext, accumulate_stats, run_turn, run_turn_dccd, verify_schema_output};

pub fn print_help() {
    println!(
        "tsanga v{}\n\
         Usage:\n\
         \ttsanga                                             Interactive REPL (reads stdin if piped)\n\
         \ttsanga -p \"prompt\"                                 Single prompt and exit\n\
         \ttsanga --caps                                      Show active capabilities\n\
         \ttsanga --import-api <kind> <src> <out.cap>         Build binary TSCAP001 capsule (kind: godot|json)\n\
         \ttsanga --map <project_dir>                         Print compressed AST RepoMap\n\
         \ttsanga --api <ClassName>                           Inspect class methods/signals/constants\n\
         \ttsanga --replay <file>                             Verify and print an event trace\n\
         \ttsanga eval <suite.jsonl> [--ab] [--out r.json]    Run deterministic benchmark suite\n\
         Flags: --project <dir> | --capsule <name> | --schema <file|json> | --patch | --apply | --yes | --fast | --deep | --no-trace | --model <path> | --root <dir>",
        env!("CARGO_PKG_VERSION")
    );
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
            seed: None,
        };
        let mut history = Vec::new();
        let (st, content) = run_turn_dccd(engine, bus, cfg, &mut history, gear, cancel, &tctx, trimmed, true)?;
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
                                seed: None,
                            };
                            match run_turn_dccd(engine, bus, cfg, &mut history, gear, cancel, &tctx, &block, true) {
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
                            seed: None,
                        };
                        match run_turn_dccd(engine, bus, cfg, &mut history, gear, cancel, &tctx, trimmed, true) {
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

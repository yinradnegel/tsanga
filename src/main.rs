#![forbid(unsafe_code)]

mod cli;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tsanga::trace::{self, BusEvent, EventBus};
use tsanga::trace::probe::Capabilities;
use tsanga::types::{CoreResult, ThinkingGear};
use tsanga::llm::BrainEngine;
use tsanga::config::{self, Config};
use tsanga::runtime::repair::{self, PatchOptions};
use tsanga::runtime::{RuntimeCtx, TurnContext, run_turn_dccd, verify_schema_output};
use tsanga::{eval, index, patch, runtime, sandbox, sdk};

enum Action {
    Help,
    Caps,
    ImportApi { kind: String, source: String, out_name: String },
    Map(PathBuf),
    Api(String),
    Replay(PathBuf),
    Eval { suite: PathBuf, out: Option<PathBuf>, ab: bool },
    Once(String),
    Chat,
}

struct CliArgs {
    root: Option<PathBuf>,
    model_override: Option<String>,
    project_dir: Option<PathBuf>,
    capsules: Vec<String>,
    schema_arg: Option<String>,
    patch_mode: bool,
    apply_mode: bool,
    auto_yes: bool,
    gear_override: Option<ThinkingGear>,
    trace_enabled: bool,
    action: Action,
}

fn parse_cli(args: &[String]) -> CoreResult<CliArgs> {
    let mut root = None;
    let mut model_override = None;
    let mut project_dir = None;
    let mut capsules = Vec::new();
    let mut schema_arg = None;
    let mut patch_mode = false;
    let mut apply_mode = false;
    let mut auto_yes = false;
    let mut gear_override = None;
    let mut trace_enabled = true;
    let mut eval_out: Option<PathBuf> = None;
    let mut eval_ab = false;
    let mut action = Action::Chat;
    let mut i = 1;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                action = Action::Help;
                i += 1;
            }
            "--caps" => {
                action = Action::Caps;
                i += 1;
            }
            "--import-api" => {
                let kind = args.get(i + 1).ok_or("missing importer kind (godot|json) after --import-api")?;
                let source = args.get(i + 2).ok_or("missing tool name or source path after --import-api <kind>")?;
                let out_name = args.get(i + 3).ok_or("missing output .cap name after --import-api <kind> <src>")?;
                action = Action::ImportApi {
                    kind: kind.clone(),
                    source: source.clone(),
                    out_name: out_name.clone(),
                };
                i += 4;
            }
            "--patch" => {
                patch_mode = true;
                i += 1;
            }
            "--apply" => {
                apply_mode = true;
                i += 1;
            }
            "-y" | "--yes" => {
                auto_yes = true;
                i += 1;
            }
            "--map" => {
                i += 1;
                let val = args.get(i).ok_or("missing dir after --map")?;
                action = Action::Map(PathBuf::from(val));
                i += 1;
            }
            "--api" => {
                i += 1;
                let val = args.get(i).ok_or("missing class name after --api")?;
                action = Action::Api(val.clone());
                i += 1;
            }
            "--project" => {
                i += 1;
                let val = args.get(i).ok_or("missing dir after --project")?;
                project_dir = Some(PathBuf::from(val));
                i += 1;
            }
            "--capsule" => {
                i += 1;
                let val = args.get(i).ok_or("missing name after --capsule")?;
                capsules.push(val.clone());
                i += 1;
            }
            "--schema" => {
                i += 1;
                let val = args.get(i).ok_or("missing file or JSON after --schema")?;
                schema_arg = Some(val.clone());
                i += 1;
            }
            "--fast" => {
                gear_override = Some(ThinkingGear::Fast);
                i += 1;
            }
            "--deep" => {
                gear_override = Some(ThinkingGear::Deep);
                i += 1;
            }
            "--no-trace" => {
                trace_enabled = false;
                i += 1;
            }
            "--root" => {
                i += 1;
                let val = args.get(i).ok_or("missing path after --root")?;
                root = Some(PathBuf::from(val));
                i += 1;
            }
            "--model" => {
                i += 1;
                let val = args.get(i).ok_or("missing path after --model")?;
                model_override = Some(val.clone());
                i += 1;
            }
            "--replay" => {
                i += 1;
                let val = args.get(i).ok_or("missing path after --replay")?;
                action = Action::Replay(PathBuf::from(val));
                i += 1;
            }
            "eval" => {
                if !matches!(action, Action::Chat) {
                    return Err("conflicting CLI actions before eval".into());
                }
                i += 1;
                let val = args.get(i).ok_or("missing suite.jsonl path after eval")?;
                action = Action::Eval {
                    suite: PathBuf::from(val),
                    out: None,
                    ab: false,
                };
                i += 1;
            }
            "--out" => {
                i += 1;
                let o = args.get(i).ok_or("missing file path after --out")?;
                eval_out = Some(PathBuf::from(o));
                i += 1;
            }
            "--ab" => {
                eval_ab = true;
                i += 1;
            }
            "-p" | "--once" => {
                i += 1;
                let val = args.get(i).ok_or("missing prompt after -p / --once")?;
                action = Action::Once(val.clone());
                i += 1;
            }
            other => {
                return Err(format!("unknown argument: {other} (try --help)"));
            }
        }
    }

    if eval_out.is_some() || eval_ab {
        match &mut action {
            Action::Eval { out, ab, .. } => {
                *out = eval_out;
                *ab = eval_ab;
            }
            _ => return Err("--ab and --out require the eval <suite.jsonl> command".into()),
        }
    }

    Ok(CliArgs {
        root,
        model_override,
        project_dir,
        capsules,
        schema_arg,
        patch_mode,
        apply_mode,
        auto_yes,
        gear_override,
        trace_enabled,
        action,
    })
}

fn run() -> CoreResult<()> {
    let raw_args: Vec<String> = std::env::args().collect();
    let args = parse_cli(&raw_args)?;

    match &args.action {
        Action::Help => {
            cli::print_help();
            return Ok(());
        }
        Action::Replay(path) => {
            let events = trace::replay_trace(path)?;
            println!("valid trace ({} events):", events.len());
            for (i, ev) in events.iter().enumerate() {
                println!("  [{}] {:?}", i + 1, ev);
            }
            return Ok(());
        }
        _ => {}
    }

    let root = sandbox::detect_root(args.root.as_deref())?;
    let mut cfg = Config::load(&root)?;
    if let Some(m) = &args.model_override {
        cfg.model_path = config::resolve_path(&root, m);
    }
    let caps = Capabilities::discover(&cfg);
    let gear = args.gear_override.unwrap_or(cfg.default_gear);

    match &args.action {
        Action::Caps => {
            caps.print_report();
            return Ok(());
        }
        Action::ImportApi { kind, source, out_name } => {
            let _ = patch::validate_rel_path(out_name)?;
            let out_cap = cfg.capsules_dir.join(if out_name.ends_with(".cap") {
                out_name.clone()
            } else {
                format!("{out_name}.cap")
            });
            let work = root.join("run");
            let api = match kind.as_str() {
                "godot" => {
                    let bin = cfg
                        .tools
                        .get(source.as_str())
                        .cloned()
                        .unwrap_or_else(|| config::resolve_path(&root, source));
                    sdk::import_godot::import_godot_api(&bin, &work, &out_cap)?
                }
                "json" => {
                    let src_path = config::resolve_path(&root, source);
                    sdk::import_json::import_json_api(&src_path, &out_cap)?
                }
                other => {
                    return Err(format!("unknown importer '{other}' (supported: godot, json)"));
                }
            };
            println!(
                "imported {} -> {} ({} classes, {} methods, {} utilities)",
                api.version,
                out_cap.display(),
                api.classes.len(),
                api.total_methods(),
                api.utility_functions.len()
            );
            return Ok(());
        }
        Action::Map(dir) => {
            let ctx = index::ProjectContext::scan(dir)?;
            println!("files: {}", ctx.files.len());
            let empty = BTreeSet::new();
            println!("{}", ctx.repo_map_excluding(&empty, 12_000));
            return Ok(());
        }
        Action::Api(class_name) => {
            let detail = runtime::lookup_api_detail(&cfg.capsules_dir, class_name)?;
            println!("{detail}");
            return Ok(());
        }
        _ => {}
    }

    let mut bundle = runtime::SessionBundle::init(&cfg, &args.capsules, args.project_dir.as_deref())?;
    if let Some(s_arg) = &args.schema_arg {
        let trimmed = s_arg.trim();
        let raw_s = if trimmed.starts_with('{') {
            trimmed.to_string()
        } else {
            let p = std::path::Path::new(trimmed);
            let full = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
            std::fs::read_to_string(&full)
                .map_err(|e| format!("failed to read schema {}: {e}", full.display()))?
        };
        let val: serde_json::Value = serde_json::from_str(&raw_s)
            .map_err(|e| format!("invalid --schema JSON: {e}"))?;
        bundle.output_schema = Some(val);
    }
    let two_phase_patch = args.patch_mode
        && !matches!(args.gear_override, Some(ThinkingGear::Fast))
        && matches!(cfg.api_compat, config::ApiCompat::Llama)
        && cfg.thinking_param.is_some();
    let patch_opts = PatchOptions {
        two_phase: two_phase_patch,
        apply: args.apply_mode,
        auto_yes: args.auto_yes,
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_signal = Arc::clone(&cancel);
    ctrlc::set_handler(move || {
        cancel_signal.store(true, Ordering::Relaxed);
    })
    .map_err(|e| format!("failed to install Ctrl+C handler: {e}"))?;

    let traces_dir = args.trace_enabled.then_some(cfg.traces_dir.as_path());
    let mut bus = EventBus::new(traces_dir, cfg.max_traces)?;
    bus.emit(BusEvent::SessionStart {
        mode: caps.mode_label().into(),
    });

    let engine = BrainEngine::connect_or_start(&cfg, &cancel)?;
    let mut rt = RuntimeCtx {
        engine: &engine,
        bus: &mut bus,
        cfg: &cfg,
        cancel: &cancel,
    };

    match &args.action {
        Action::Eval { suite, out, ab } => {
            let suite_abs = config::resolve_path(&root, &suite.to_string_lossy());
            let out_abs = out.as_ref().map(|p| config::resolve_path(&root, &p.to_string_lossy()));
            let opts = eval::EvalRunOpts {
                suite_path: &suite_abs,
                default_project: args.project_dir.as_deref(),
                default_capsules: &args.capsules,
                default_gear: gear,
                out_path: out_abs.as_deref(),
            };
            if *ab {
                let _ = eval::ab::run_suite_ab(&mut rt, &opts)?;
            } else {
                let _ = eval::run_suite(&mut rt, &opts)?;
            }
        }
        Action::Once(prompt) => {
            let st = if args.patch_mode {
                repair::run_patch_verified(&mut rt, &mut bundle, &patch_opts, prompt)?
            } else {
                let prep = bundle.prepare_turn(prompt, false)?;
                let tctx = TurnContext {
                    system_prefix: prep.system_override.as_deref(),
                    context_tail: prep.context_tail.as_deref(),
                    grammar: None,
                    json_schema: bundle.output_schema.as_ref(),
                    pin_context_in_history: false,
                    seed: None,
                };
                let mut history = Vec::new();
                let (st, content) = run_turn_dccd(&mut rt, &mut history, gear, &tctx, prompt, true)?;
                verify_schema_output(bundle.output_schema.as_ref(), &content)?;
                st
            };
            cli::print_stats_line(&st, rt.bus);
        }
        Action::Chat => {
            if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                cli::run_piped(&mut rt, &mut bundle, gear, args.patch_mode, &patch_opts)?;
            } else {
                cli::run_interactive(&mut rt, &caps, &mut bundle, gear)?;
            }
        }
        _ => {}
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("tsanga error: {err}");
        process::exit(1);
    }
}

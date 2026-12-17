use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::abi::bus::EventBus;
use crate::abi::{ChatMessage, CoreResult, ThinkingGear};
use crate::brain::BrainEngine;
use crate::capsule::{self, SessionBundle};
use crate::cli::{self, TurnContext};
use crate::config::{self, Config};
use crate::hands::pipeline;

#[derive(Debug, Deserialize)]
pub struct EvalCase {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub schema: Option<serde_json::Value>,
    #[serde(default)]
    pub expect_exact: Option<String>,
    #[serde(default)]
    pub expect_json: Option<serde_json::Value>,
    #[serde(default)]
    pub expect_contains: Vec<String>,
    #[serde(default)]
    pub expect_not_contains: Vec<String>,
    #[serde(default)]
    pub project_dir: Option<String>,
    #[serde(default)]
    pub capsules: Vec<String>,
    #[serde(default)]
    pub patch_mode: bool,
    #[serde(default)]
    pub gear: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EvalCaseResult {
    pub id: String,
    pub passed: bool,
    pub elapsed_ms: u128,
    pub cache_n: u32,
    pub prompt_n: u32,
    pub predicted_n: u32,
    pub tok_per_sec: f64,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct EvalReport {
    pub suite: String,
    pub total: usize,
    pub passed: usize,
    pub pass_rate_pct: f64,
    pub total_elapsed_ms: u128,
    pub avg_tok_per_sec: f64,
    pub cases: Vec<EvalCaseResult>,
}

pub fn load_suite(path: &Path) -> CoreResult<Vec<EvalCase>> {
    let file = File::open(path)
        .map_err(|e| format!("failed to open eval suite {}: {e}", path.display()))?;
    let reader = BufReader::new(file);
    let mut cases = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| format!("eval read error at line {}: {e}", idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let c: EvalCase = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid eval case at line {}: {e}", idx + 1))?;
        cases.push(c);
    }
    if cases.is_empty() {
        return Err("eval suite is empty".into());
    }
    Ok(cases)
}

pub fn run_suite(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    suite_path: &Path,
    default_project: Option<&Path>,
    default_capsules: &[String],
    default_gear: ThinkingGear,
    out_path: Option<&Path>,
    cancel: &AtomicBool,
) -> CoreResult<EvalReport> {
    let cases = load_suite(suite_path)?;
    let suite_start = Instant::now();
    let mut results = Vec::with_capacity(cases.len());
    let mut passed_count = 0usize;
    let mut spd_sum = 0.0f64;
    let mut spd_cnt = 0usize;

    for (idx, case) in cases.iter().enumerate() {
        let t0 = Instant::now();
        let gear = match case.gear.as_deref() {
            Some("deep") => ThinkingGear::Deep,
            Some("fast") => ThinkingGear::Fast,
            _ => default_gear,
        };
        let proj_path_buf: Option<PathBuf> = case
            .project_dir
            .as_deref()
            .map(|p| config::resolve_path(&cfg.root, p));
        let proj_ref = proj_path_buf.as_deref().or(default_project);
        let caps = if case.capsules.is_empty() {
            default_capsules
        } else {
            case.capsules.as_slice()
        };

        let eval_res = evaluate_one(
            engine,
            bus,
            cfg,
            case,
            proj_ref,
            caps,
            gear,
            cancel,
        );
        let elapsed_ms = t0.elapsed().as_millis();

        let (passed, stats, reason) = match eval_res {
            Ok((st, None)) => (true, st, String::new()),
            Ok((st, Some(why))) => (false, st, why),
            Err(e) => (false, Default::default(), e),
        };
        if passed {
            passed_count += 1;
        }
        if stats.predicted_per_sec > 0.0 {
            spd_sum += stats.predicted_per_sec;
            spd_cnt += 1;
        }

        let tag = if passed { "PASS" } else { "FAIL" };
        println!(
            "[{:02}/{:02}] {:20} | {} | {:5} ms | cache={:4} | gen={:4} | {:5.1} tok/s | {}",
            idx + 1,
            cases.len(),
            case.id,
            tag,
            elapsed_ms,
            stats.cache_n,
            stats.predicted_n,
            stats.predicted_per_sec,
            reason
        );

        results.push(EvalCaseResult {
            id: case.id.clone(),
            passed,
            elapsed_ms,
            cache_n: stats.cache_n,
            prompt_n: stats.prompt_n,
            predicted_n: stats.predicted_n,
            tok_per_sec: stats.predicted_per_sec,
            reason,
        });
    }

    let total = cases.len();
    let total_elapsed_ms = suite_start.elapsed().as_millis();
    let pass_rate_pct = 100.0 * (passed_count as f64) / (total as f64);
    let avg_tok_per_sec = if spd_cnt > 0 { spd_sum / (spd_cnt as f64) } else { 0.0 };

    println!(
        "Summary: {passed_count}/{total} passed ({pass_rate_pct:.1}%) | avg_speed={avg_tok_per_sec:.1} tok/s | total={:.2}s",
        (total_elapsed_ms as f64) / 1000.0
    );

    let report = EvalReport {
        suite: suite_path.display().to_string(),
        total,
        passed: passed_count,
        pass_rate_pct,
        total_elapsed_ms,
        avg_tok_per_sec,
        cases: results,
    };

    if let Some(out) = out_path {
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let file = File::create(out)
            .map_err(|e| format!("failed to write eval report {}: {e}", out.display()))?;
        let mut w = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut w, &report)
            .map_err(|e| format!("failed to serialize eval report: {e}"))?;
        w.flush().map_err(|e| format!("failed to flush report: {e}"))?;
        println!("Report written -> {}", out.display());
    }

    Ok(report)
}

fn evaluate_one(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    case: &EvalCase,
    proj_ref: Option<&Path>,
    caps: &[String],
    gear: ThinkingGear,
    cancel: &AtomicBool,
) -> CoreResult<(crate::abi::BrainStats, Option<String>)> {
    let mut bundle = SessionBundle::init(cfg, caps, proj_ref)?;
    if case.patch_mode {
        let two_phase = !matches!(gear, ThinkingGear::Fast)
            && matches!(cfg.api_compat, config::ApiCompat::Llama)
            && cfg.thinking_param.is_some();
        let (stats, dry_res) = pipeline::run_patch_dry(engine, bus, cfg, &mut bundle, two_phase, cancel, &case.prompt)?;
        match dry_res {
            Ok(out) => {
                let merged: String = out.staged.iter().map(|s| s.new_text.as_str()).collect::<Vec<_>>().join("\n");
                let check = check_text_expectations(case, &merged);
                return Ok((out.stats, check));
            }
            Err(why) => return Ok((stats, Some(why))),
        }
    }

    let prep = bundle.prepare_turn(&case.prompt, false)?;
    let eff_schema = case.schema.as_ref().or(bundle.output_schema.as_ref());
    let tctx = TurnContext {
        system_prefix: prep.system_override.as_deref(),
        context_tail: prep.context_tail.as_deref(),
        grammar: None,
        json_schema: eff_schema,
        pin_context_in_history: false,
    };
    let mut history: Vec<ChatMessage> = Vec::new();
    let (st, content) = cli::run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, &case.prompt, false)?;

    if let Some(s) = eff_schema {
        if let Err(e) = cli::verify_schema_output(Some(s), &content) {
            return Ok((st, Some(e)));
        }
    }
    let reason = check_text_expectations(case, &content);
    Ok((st, reason))
}

pub fn check_text_expectations(case: &EvalCase, content: &str) -> Option<String> {
    if let Some(exact) = &case.expect_exact {
        if content.trim() != exact.trim() {
            return Some(format!("expected exact '{}', got '{}'", exact.trim(), content.trim()));
        }
    }
    if let Some(exp_json) = &case.expect_json {
        let clean = capsule::extract_json_object(content);
        let parsed: serde_json::Value = match serde_json::from_str(clean) {
            Ok(v) => v,
            Err(e) => return Some(format!("invalid JSON output: {e}")),
        };
        if let Some(msg) = json_subset_match("$", exp_json, &parsed) {
            return Some(msg);
        }
    }
    for req in &case.expect_contains {
        if !content.contains(req.as_str()) {
            return Some(format!("missing substring '{req}'"));
        }
    }
    for forbid in &case.expect_not_contains {
        if content.contains(forbid.as_str()) {
            return Some(format!("forbidden substring '{forbid}' present"));
        }
    }
    None
}

fn json_subset_match(path: &str, expected: &serde_json::Value, actual: &serde_json::Value) -> Option<String> {
    match (expected, actual) {
        (serde_json::Value::Number(ea), serde_json::Value::Number(aa)) => {
            let ef = ea.as_f64()?;
            let af = aa.as_f64()?;
            if (ef - af).abs() > 1e-6 {
                return Some(format!("{path}: expected {ef}, got {af}"));
            }
            None
        }
        (serde_json::Value::Object(eo), serde_json::Value::Object(ao)) => {
            for (k, ev) in eo {
                let Some(av) = ao.get(k) else {
                    return Some(format!("{path}: missing key '{k}'"));
                };
                if let Some(err) = json_subset_match(&format!("{path}.{k}"), ev, av) {
                    return Some(err);
                }
            }
            None
        }
        (serde_json::Value::Array(ea), serde_json::Value::Array(aa)) => {
            if ea.len() != aa.len() {
                return Some(format!("{path}: expected len {}, got {}", ea.len(), aa.len()));
            }
            for (i, (ev, av)) in ea.iter().zip(aa.iter()).enumerate() {
                if let Some(err) = json_subset_match(&format!("{path}[{i}]"), ev, av) {
                    return Some(err);
                }
            }
            None
        }
        _ => {
            if expected != actual {
                Some(format!("{path}: expected {expected}, got {actual}"))
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_json_subset_exact_and_contains_checks() {
        let case = EvalCase {
            id: "t1".into(),
            prompt: "p".into(),
            schema: None,
            expect_exact: None,
            expect_json: Some(serde_json::json!({"time_s": 2, "ok": true})),
            expect_contains: vec!["2".into()],
            expect_not_contains: vec!["error".into()],
            project_dir: None,
            capsules: Vec::new(),
            patch_mode: false,
            gear: None,
        };
        assert!(check_text_expectations(&case, r#"{"time_s": 2.0, "ok": true, "extra": 1}"#).is_none());
        assert!(check_text_expectations(&case, r#"{"time_s": 3.0, "ok": true}"#).is_some());
        assert!(check_text_expectations(&case, r#"{"time_s": 2.0, "ok": true, "msg": "error"}"#).is_some());
    }
}

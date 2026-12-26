pub mod ab;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::types::{BrainStats, ChatMessage, CoreResult, ThinkingGear};
use crate::policy;
use crate::runtime::{self, RuntimeCtx, SessionBundle, TurnContext, repair};

use crate::config;

pub struct EvalRunOpts<'a> {
    pub suite_path: &'a Path,
    pub default_project: Option<&'a Path>,
    pub default_capsules: &'a [String],
    pub default_gear: ThinkingGear,
    pub out_path: Option<&'a Path>,
}


#[derive(Debug, Deserialize)]
pub struct EvalCase {
    pub id: String,
    #[serde(default)]
    pub category: String,
    pub prompt: String,
    #[serde(default)]
    pub schema: Option<serde_json::Value>,
    #[serde(default)]
    pub expect_exact: Option<String>,
    #[serde(default)]
    pub expect_json: Option<serde_json::Value>,
    #[serde(default)]
    pub expect_number: Option<f64>,
    #[serde(default)]
    pub expect_number_tol: Option<f64>,
    #[serde(default)]
    pub expect_contains: Vec<String>,
    #[serde(default)]
    pub expect_contains_any: Vec<String>,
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
    #[serde(default)]
    pub seed: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct EvalCaseResult {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub category: String,
    pub passed: bool,
    pub elapsed_ms: u128,
    pub cache_n: u32,
    pub prompt_n: u32,
    pub predicted_n: u32,
    pub tok_per_sec: f64,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bare: Option<ab::BareCaseResult>,
}

#[derive(Debug, Serialize)]
pub struct EvalReport {
    pub suite: String,
    pub total: usize,
    pub passed: usize,
    pub pass_rate_pct: f64,
    pub total_elapsed_ms: u128,
    pub avg_tok_per_sec: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ab_summary: Option<ab::AbSummary>,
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

pub fn case_gear(case: &EvalCase, default_gear: ThinkingGear) -> ThinkingGear {
    match case.gear.as_deref() {
        Some("deep") => ThinkingGear::Deep,
        Some("fast") => ThinkingGear::Fast,
        _ => default_gear,
    }
}

pub fn write_report(out_path: Option<&Path>, report: &EvalReport) -> CoreResult<()> {
    let Some(out) = out_path else {
        return Ok(());
    };
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    let file = File::create(out)
        .map_err(|e| format!("failed to write eval report {}: {e}", out.display()))?;
    let mut w = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut w, report)
        .map_err(|e| format!("failed to serialize eval report: {e}"))?;
    w.flush().map_err(|e| format!("failed to flush report: {e}"))?;
    println!("Report written -> {}", out.display());
    Ok(())
}

pub(crate) type BundleCache = HashMap<(Option<PathBuf>, Vec<String>), SessionBundle>;

pub fn run_suite(rt: &mut RuntimeCtx<'_>, opts: &EvalRunOpts<'_>) -> CoreResult<EvalReport> {
    let cases = load_suite(opts.suite_path)?;
    let suite_start = Instant::now();
    let mut results = Vec::with_capacity(cases.len());
    let mut passed_count = 0usize;
    let mut spd_sum = 0.0f64;
    let mut spd_cnt = 0usize;
    let mut cache = BundleCache::new();

    for (idx, case) in cases.iter().enumerate() {
        let t0 = Instant::now();
        let gear = case_gear(case, opts.default_gear);
        let proj_path_buf: Option<PathBuf> = case
            .project_dir
            .as_deref()
            .map(|p| config::resolve_path(&rt.cfg.root, p));
        let proj_ref = proj_path_buf.as_deref().or(opts.default_project);
        let caps = if case.capsules.is_empty() {
            opts.default_capsules
        } else {
            case.capsules.as_slice()
        };

        let eval_res = evaluate_one(rt, &mut cache, case, proj_ref, caps, gear);
        let elapsed_ms = t0.elapsed().as_millis();

        let (passed, stats, reason) = match eval_res {
            Ok((st, None)) => (true, st, String::new()),
            Ok((st, Some(why))) => (false, st, why),
            Err(e) => (false, BrainStats::default(), e),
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
            "[{:02}/{:02}] {:22} | {} | {:5} ms | cache={:4} | gen={:4} | {:5.1} tok/s | {}",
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
            category: case.category.clone(),
            passed,
            elapsed_ms,
            cache_n: stats.cache_n,
            prompt_n: stats.prompt_n,
            predicted_n: stats.predicted_n,
            tok_per_sec: stats.predicted_per_sec,
            reason,
            bare: None,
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
        suite: opts.suite_path.display().to_string(),
        total,
        passed: passed_count,
        pass_rate_pct,
        total_elapsed_ms,
        avg_tok_per_sec,
        ab_summary: None,
        cases: results,
    };

    write_report(opts.out_path, &report)?;
    Ok(report)
}

pub(crate) fn get_or_init_bundle<'a>(
    cache: &'a mut BundleCache,
    cfg: &config::Config,
    caps: &[String],
    proj_ref: Option<&Path>,
) -> CoreResult<&'a mut SessionBundle> {
    let key = (proj_ref.map(Path::to_path_buf), caps.to_vec());
    match cache.entry(key) {
        std::collections::hash_map::Entry::Occupied(e) => Ok(e.into_mut()),
        std::collections::hash_map::Entry::Vacant(e) => {
            let bundle = SessionBundle::init(cfg, caps, proj_ref)?;
            Ok(e.insert(bundle))
        }
    }
}

pub(crate) fn evaluate_one(
    rt: &mut RuntimeCtx<'_>,
    cache: &mut BundleCache,
    case: &EvalCase,
    proj_ref: Option<&Path>,
    caps: &[String],
    gear: ThinkingGear,
) -> CoreResult<(BrainStats, Option<String>)> {
    let bundle = get_or_init_bundle(cache, rt.cfg, caps, proj_ref)?;
    if case.patch_mode {
        let two_phase = !matches!(gear, ThinkingGear::Fast)
            && matches!(rt.cfg.api_compat, config::ApiCompat::Llama)
            && rt.cfg.thinking_param.is_some();
        let (stats, dry_res) = repair::run_patch_dry(rt, bundle, two_phase, case.seed, &case.prompt)?;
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
        seed: case.seed,
    };
    let mut history: Vec<ChatMessage> = Vec::new();
    let (st, content) = runtime::run_turn_dccd(rt, &mut history, gear, &tctx, &case.prompt, false)?;

    if let Some(s) = eff_schema
        && let Err(e) = runtime::verify_schema_output(Some(s), &content) {
            return Ok((st, Some(e)));
        }
    let reason = check_text_expectations(case, &content);
    Ok((st, reason))
}

pub fn check_text_expectations(case: &EvalCase, content: &str) -> Option<String> {
    if let Some(exact) = &case.expect_exact
        && content.trim() != exact.trim() {
            return Some(format!("expected exact '{}', got '{}'", exact.trim(), content.trim()));
        }
    if let Some(exp_json) = &case.expect_json {
        let clean = policy::extract_json_object(content);
        let parsed: serde_json::Value = match serde_json::from_str(clean) {
            Ok(v) => v,
            Err(e) => return Some(format!("invalid JSON output: {e}")),
        };
        if let Some(msg) = json_subset_match("$", exp_json, &parsed) {
            return Some(msg);
        }
    }
    if let Some(exp_num) = case.expect_number {
        let tol = case.expect_number_tol.unwrap_or(1e-4).abs();
        let Some(got) = extract_final_number(content) else {
            return Some(format!("expected numeric answer {exp_num}, found no number"));
        };
        if (got - exp_num).abs() > tol {
            return Some(format!("expected number {exp_num} (±{tol}), got {got}"));
        }
    }
    for req in &case.expect_contains {
        if !content.contains(req.as_str()) {
            return Some(format!("missing substring '{req}'"));
        }
    }
    if !case.expect_contains_any.is_empty()
        && !case.expect_contains_any.iter().any(|opt| content.contains(opt.as_str()))
    {
        return Some(format!(
            "missing any expected substring from [{}]",
            case.expect_contains_any.join(", ")
        ));
    }
    for forbid in &case.expect_not_contains {
        if content.contains(forbid.as_str()) {
            return Some(format!("forbidden substring '{forbid}' present"));
        }
    }
    None
}

pub fn extract_final_number(content: &str) -> Option<f64> {
    let stripped = strip_think_blocks(content);
    let last_line = stripped
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())?;

    if let Some(v) = parse_numeric_token(last_line) {
        return Some(v);
    }
    for tok in last_line.split(|c: char| c.is_whitespace() || c == '=' || c == ':').rev() {
        if let Some(v) = parse_numeric_token(tok) {
            return Some(v);
        }
    }
    None
}

fn strip_think_blocks(s: &str) -> String {
    let mut out = s.to_string();
    while let Some(start) = out.find("<think>") {
        if let Some(rel_end) = out[start..].find("</think>") {
            out.replace_range(start..(start + rel_end + "</think>".len()), "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

fn parse_numeric_token(raw: &str) -> Option<f64> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '*' | '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '$' | '%'))
        .trim_end_matches(['.', ',', ';', ':', '!', '?', '%'])
        .trim_start_matches('$');
    if trimmed.is_empty() || !trimmed.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let normalized = if trimmed.contains(',') && !trimmed.contains(' ') {
        let parts: Vec<&str> = trimmed.split(',').collect();
        let valid_grouping = parts.len() > 1
            && !parts[0].is_empty()
            && parts[0].trim_start_matches(['-', '+']).len() <= 3
            && parts[0].trim_start_matches(['-', '+']).bytes().all(|b| b.is_ascii_digit())
            && parts[1..].iter().enumerate().all(|(idx, p)| {
                if idx == parts.len() - 2 && p.contains('.') {
                    let (int_p, _) = p.split_once('.').unwrap_or((p, ""));
                    int_p.len() == 3 && int_p.bytes().all(|b| b.is_ascii_digit())
                } else {
                    p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit())
                }
            });
        if valid_grouping {
            trimmed.replace(',', "")
        } else {
            trimmed.to_string()
        }
    } else {
        trimmed.to_string()
    };
    let val = normalized.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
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
    fn validates_json_subset_exact_number_and_contains_checks() {
        let case = EvalCase {
            id: "t1".into(),
            category: "math".into(),
            prompt: "p".into(),
            schema: None,
            expect_exact: None,
            expect_json: Some(serde_json::json!({"time_s": 2, "ok": true})),
            expect_number: None,
            expect_number_tol: None,
            expect_contains: vec!["2".into()],
            expect_contains_any: vec!["ok".into(), "good".into()],
            expect_not_contains: vec!["error".into()],
            project_dir: None,
            capsules: Vec::new(),
            patch_mode: false,
            gear: None,
            seed: None,
        };
        assert!(check_text_expectations(&case, r#"{"time_s": 2.0, "ok": true, "extra": 1}"#).is_none());
        assert!(check_text_expectations(&case, r#"{"time_s": 3.0, "ok": true}"#).is_some());
        assert!(check_text_expectations(&case, r#"{"time_s": 2.0, "ok": true, "msg": "error"}"#).is_some());

        assert_eq!(extract_final_number("24"), Some(24.0));
        assert_eq!(extract_final_number("<think>25</think>\nFinal speed: 24.0 km/h."), Some(24.0));
        assert_eq!(extract_final_number("Total = $1,250.50."), Some(1250.5));
        assert_eq!(extract_final_number("date 2026-12-17"), None);
    }

    #[test]
    fn parses_legacy_eval_case_without_new_fields() {
        let line = r#"{"id":"legacy","prompt":"2+2","expect_exact":"4"}"#;
        let parsed: EvalCase = serde_json::from_str(line).unwrap();
        assert_eq!(parsed.id, "legacy");
        assert!(parsed.category.is_empty());
        assert!(parsed.seed.is_none());
        assert!(parsed.expect_number.is_none());
    }
}

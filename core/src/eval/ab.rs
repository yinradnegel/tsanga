use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use serde::Serialize;

use crate::abi::bus::EventBus;
use crate::abi::{BrainStats, ChatMessage, CoreResult, ThinkingGear};
use crate::brain::BrainEngine;
use crate::capsule::SessionBundle;
use crate::cli::{self, TurnContext};
use crate::config::{self, Config};
use crate::eval::{self, EvalCase, EvalCaseResult, EvalReport};
use crate::hands::pipeline;

#[derive(Debug, Clone, Serialize)]
pub struct BareCaseResult {
    pub passed: bool,
    pub elapsed_ms: u128,
    pub cache_n: u32,
    pub prompt_n: u32,
    pub predicted_n: u32,
    pub tok_per_sec: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CategorySummary {
    pub category: String,
    pub total: usize,
    pub bare_passed: usize,
    pub tsanga_passed: usize,
    pub bare_pct: f64,
    pub tsanga_pct: f64,
    pub delta_pp: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AbSummary {
    pub bare_passed: usize,
    pub tsanga_passed: usize,
    pub bare_pass_rate_pct: f64,
    pub tsanga_pass_rate_pct: f64,
    pub delta_pp: f64,
    pub bare_avg_ms: u128,
    pub tsanga_avg_ms: u128,
    pub bare_p50_ms: u128,
    pub bare_p95_ms: u128,
    pub tsanga_p50_ms: u128,
    pub tsanga_p95_ms: u128,
    pub bare_total_tokens: u64,
    pub tsanga_total_tokens: u64,
    pub tsanga_cache_hit_pct: f64,
    pub categories: Vec<CategorySummary>,
}

pub fn run_suite_ab(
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
    let cases = eval::load_suite(suite_path)?;
    let suite_start = Instant::now();
    let mut bare_results: Vec<BareCaseResult> = Vec::with_capacity(cases.len());

    println!("=== PASS A: BARE BASELINE ({} cases) ===", cases.len());
    for (idx, case) in cases.iter().enumerate() {
        let gear = eval::case_gear(case, default_gear);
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

        let t0 = Instant::now();
        let res = evaluate_bare(engine, bus, cfg, case, proj_ref, caps, gear, cancel);
        let elapsed_ms = t0.elapsed().as_millis();

        let (passed, stats, reason) = match res {
            Ok((st, None)) => (true, st, String::new()),
            Ok((st, Some(why))) => (false, st, why),
            Err(e) => (false, BrainStats::default(), e),
        };
        let tag = if passed { "PASS" } else { "FAIL" };
        println!(
            "[BARE   {:02}/{:02}] {:22} | {} | {:5} ms | gen={:4} | {}",
            idx + 1,
            cases.len(),
            case.id,
            tag,
            elapsed_ms,
            stats.predicted_n,
            reason
        );
        bare_results.push(BareCaseResult {
            passed,
            elapsed_ms,
            cache_n: stats.cache_n,
            prompt_n: stats.prompt_n,
            predicted_n: stats.predicted_n,
            tok_per_sec: stats.predicted_per_sec,
            reason,
        });
    }

    println!("=== PASS B: TSANGA ({} cases) ===", cases.len());
    let mut results: Vec<EvalCaseResult> = Vec::with_capacity(cases.len());
    for (idx, case) in cases.iter().enumerate() {
        let gear = eval::case_gear(case, default_gear);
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

        let t0 = Instant::now();
        let res = eval::evaluate_one(engine, bus, cfg, case, proj_ref, caps, gear, cancel);
        let elapsed_ms = t0.elapsed().as_millis();

        let (passed, stats, reason) = match res {
            Ok((st, None)) => (true, st, String::new()),
            Ok((st, Some(why))) => (false, st, why),
            Err(e) => (false, BrainStats::default(), e),
        };
        let tag = if passed { "PASS" } else { "FAIL" };
        println!(
            "[TSANGA {:02}/{:02}] {:22} | {} | {:5} ms | cache={:4} | gen={:4} | {}",
            idx + 1,
            cases.len(),
            case.id,
            tag,
            elapsed_ms,
            stats.cache_n,
            stats.predicted_n,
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
            bare: Some(bare_results[idx].clone()),
        });
    }

    let summary = build_ab_summary(&cases, &results);
    print_ab_table(&cases, &results, &summary);

    let total = cases.len();
    let total_elapsed_ms = suite_start.elapsed().as_millis();
    let spd_vals: Vec<f64> = results
        .iter()
        .filter_map(|r| (r.tok_per_sec > 0.0).then_some(r.tok_per_sec))
        .collect();
    let avg_tok_per_sec = if spd_vals.is_empty() {
        0.0
    } else {
        spd_vals.iter().sum::<f64>() / (spd_vals.len() as f64)
    };

    let report = EvalReport {
        suite: suite_path.display().to_string(),
        total,
        passed: summary.tsanga_passed,
        pass_rate_pct: summary.tsanga_pass_rate_pct,
        total_elapsed_ms,
        avg_tok_per_sec,
        ab_summary: Some(summary),
        cases: results,
    };

    eval::write_report(out_path, &report)?;
    Ok(report)
}

fn evaluate_bare(
    engine: &BrainEngine,
    bus: &mut EventBus,
    cfg: &Config,
    case: &EvalCase,
    proj_ref: Option<&Path>,
    caps: &[String],
    gear: ThinkingGear,
    cancel: &AtomicBool,
) -> CoreResult<(BrainStats, Option<String>)> {
    let budget = cfg.context_files_bytes + cfg.context_map_bytes;
    let raw_ctx = match proj_ref {
        Some(dir) => Some(build_bare_project_context(dir, budget, &cfg.ignore_dirs)?),
        None => None,
    };

    let mut history: Vec<ChatMessage> = Vec::new();
    if case.patch_mode {
        let patch_schema = serde_json::json!({
            "type": "object",
            "required": ["plan", "edits"],
            "properties": {
                "plan": { "type": "string" },
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["file", "start_line", "end_line", "replace"],
                        "properties": {
                            "file": { "type": "string" },
                            "start_line": { "type": "integer" },
                            "end_line": { "type": "integer" },
                            "replace": { "type": "string" }
                        }
                    }
                }
            }
        });
        let bare_prompt = format!(
            "{}\n\nOutput ONLY valid JSON with \"plan\" and \"edits\" (file, 1-based start_line, end_line, replace).",
            case.prompt
        );
        let tctx = TurnContext {
            system_prefix: None,
            context_tail: raw_ctx.as_deref(),
            grammar: None,
            json_schema: Some(&patch_schema),
            pin_context_in_history: false,
            seed: case.seed,
        };
        let (st, content) = cli::run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, &bare_prompt, false)?;
        let verify_bundle = SessionBundle::init(cfg, caps, proj_ref)?;
        match pipeline::verify_candidate(cfg, &verify_bundle, &content) {
            Ok((_prop, staged)) => {
                let merged: String = staged.iter().map(|s| s.new_text.as_str()).collect::<Vec<_>>().join("\n");
                return Ok((st, eval::check_text_expectations(case, &merged)));
            }
            Err(errs) => return Ok((st, Some(errs.join("; ")))),
        }
    }

    let eff_schema = case.schema.as_ref();
    let tctx = TurnContext {
        system_prefix: None,
        context_tail: raw_ctx.as_deref(),
        grammar: None,
        json_schema: eff_schema,
        pin_context_in_history: false,
        seed: case.seed,
    };
    let (st, content) = cli::run_turn(engine, bus, cfg, &mut history, gear, cancel, &tctx, &case.prompt, false)?;
    if let Some(s) = eff_schema {
        if let Err(e) = cli::verify_schema_output(Some(s), &content) {
            return Ok((st, Some(e)));
        }
    }
    Ok((st, eval::check_text_expectations(case, &content)))
}

pub fn build_bare_project_context(
    root: &Path,
    max_bytes: usize,
    ignore_dirs: &[String],
) -> CoreResult<String> {
    if !root.is_dir() {
        return Err(format!("project directory not found: {}", root.display()));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect_text_files(root, root, ignore_dirs, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::new();
    for (rel, abs) in files {
        if out.len() >= max_bytes {
            break;
        }
        let Ok(bytes) = fs::read(&abs) else {
            continue;
        };
        if bytes.iter().take(1024).any(|&b| b == 0) {
            continue;
        }
        let Ok(txt) = String::from_utf8(bytes) else {
            continue;
        };
        let header = format!("=== {rel} ===\n");
        if out.len() + header.len() >= max_bytes {
            break;
        }
        out.push_str(&header);
        let rem = max_bytes - out.len();
        if txt.len() <= rem {
            out.push_str(&txt);
            if !txt.ends_with('\n') && out.len() < max_bytes {
                out.push('\n');
            }
        } else {
            let mut cut = rem;
            while cut > 0 && !txt.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&txt[..cut]);
            break;
        }
    }
    Ok(out)
}

fn collect_text_files(
    root: &Path,
    dir: &Path,
    ignore_dirs: &[String],
    out: &mut Vec<(String, PathBuf)>,
) {
    if out.len() >= 1500 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 1500 {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if name_str.starts_with('.') || ignore_dirs.iter().any(|d| d == name_str.as_ref()) {
                continue;
            }
            collect_text_files(root, &path, ignore_dirs, out);
        } else if ft.is_file() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > 512 * 1024 {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn build_ab_summary(cases: &[EvalCase], results: &[EvalCaseResult]) -> AbSummary {
    let total = results.len().max(1);
    let mut bare_passed = 0usize;
    let mut tsanga_passed = 0usize;
    let mut bare_ms_sum = 0u128;
    let mut tsanga_ms_sum = 0u128;
    let mut bare_latencies: Vec<u128> = Vec::with_capacity(results.len());
    let mut tsanga_latencies: Vec<u128> = Vec::with_capacity(results.len());
    let mut bare_tokens = 0u64;
    let mut tsanga_tokens = 0u64;
    let mut tsanga_cache = 0u64;
    let mut tsanga_prompt_total = 0u64;
    let mut by_cat: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();

    for (case, res) in cases.iter().zip(results.iter()) {
        let cat = if case.category.is_empty() {
            "general".to_string()
        } else {
            case.category.clone()
        };
        let entry = by_cat.entry(cat).or_insert((0, 0, 0));
        entry.0 += 1;

        if res.passed {
            tsanga_passed += 1;
            entry.2 += 1;
        }
        tsanga_ms_sum += res.elapsed_ms;
        tsanga_latencies.push(res.elapsed_ms);
        tsanga_tokens += u64::from(res.prompt_n) + u64::from(res.predicted_n);
        tsanga_cache += u64::from(res.cache_n);
        tsanga_prompt_total += u64::from(res.cache_n) + u64::from(res.prompt_n);

        if let Some(b) = &res.bare {
            if b.passed {
                bare_passed += 1;
                entry.1 += 1;
            }
            bare_ms_sum += b.elapsed_ms;
            bare_latencies.push(b.elapsed_ms);
            bare_tokens += u64::from(b.prompt_n) + u64::from(b.predicted_n);
        }
    }

    let bare_pct = 100.0 * (bare_passed as f64) / (total as f64);
    let tsanga_pct = 100.0 * (tsanga_passed as f64) / (total as f64);
    let categories = by_cat
        .into_iter()
        .map(|(category, (cnt, bp, tp))| {
            let b_pct = 100.0 * (bp as f64) / (cnt.max(1) as f64);
            let t_pct = 100.0 * (tp as f64) / (cnt.max(1) as f64);
            CategorySummary {
                category,
                total: cnt,
                bare_passed: bp,
                tsanga_passed: tp,
                bare_pct: b_pct,
                tsanga_pct: t_pct,
                delta_pp: t_pct - b_pct,
            }
        })
        .collect();

    let tsanga_cache_hit_pct = if tsanga_prompt_total > 0 {
        100.0 * (tsanga_cache as f64) / (tsanga_prompt_total as f64)
    } else {
        0.0
    };

    AbSummary {
        bare_passed,
        tsanga_passed,
        bare_pass_rate_pct: bare_pct,
        tsanga_pass_rate_pct: tsanga_pct,
        delta_pp: tsanga_pct - bare_pct,
        bare_avg_ms: bare_ms_sum / (total as u128),
        tsanga_avg_ms: tsanga_ms_sum / (total as u128),
        bare_p50_ms: percentile(&mut bare_latencies, 50),
        bare_p95_ms: percentile(&mut bare_latencies, 95),
        tsanga_p50_ms: percentile(&mut tsanga_latencies, 50),
        tsanga_p95_ms: percentile(&mut tsanga_latencies, 95),
        bare_total_tokens: bare_tokens,
        tsanga_total_tokens: tsanga_tokens,
        tsanga_cache_hit_pct,
        categories,
    }
}

fn percentile(vals: &mut Vec<u128>, pct: usize) -> u128 {
    if vals.is_empty() {
        return 0;
    }
    vals.sort_unstable();
    let idx = ((vals.len() - 1) * pct) / 100;
    vals[idx]
}

fn print_ab_table(cases: &[EvalCase], results: &[EvalCaseResult], summary: &AbSummary) {
    println!("\n=== A/B COMPARISON BY CASE ===");
    for (case, res) in cases.iter().zip(results.iter()) {
        let cat = if case.category.is_empty() { "general" } else { case.category.as_str() };
        let b_tag = res.bare.as_ref().map_or("SKIP", |b| if b.passed { "PASS" } else { "FAIL" });
        let t_tag = if res.passed { "PASS" } else { "FAIL" };
        let b_ms = res.bare.as_ref().map_or(0, |b| b.elapsed_ms);
        println!(
            "  {:22} | {:12} | BARE: {} ({:5}ms) | TSANGA: {} ({:5}ms)",
            case.id, cat, b_tag, b_ms, t_tag, res.elapsed_ms
        );
    }

    println!("\n=== CATEGORY SUMMARY ===");
    for c in &summary.categories {
        println!(
            "  {:12} | {}/{} ({:5.1}%) -> {}/{} ({:5.1}%) | delta: {:+5.1} pp",
            c.category, c.bare_passed, c.total, c.bare_pct, c.tsanga_passed, c.total, c.tsanga_pct, c.delta_pp
        );
    }

    println!(
        "\nOVERALL: BARE {}/{} ({:.1}%) vs TSANGA {}/{} ({:.1}%) | DELTA: {:+.1} pp | avg_ms: {} -> {} | p50/p95: {}/{} -> {}/{} | tokens: {} -> {} | cache_hit: {:.1}%",
        summary.bare_passed,
        results.len(),
        summary.bare_pass_rate_pct,
        summary.tsanga_passed,
        results.len(),
        summary.tsanga_pass_rate_pct,
        summary.delta_pp,
        summary.bare_avg_ms,
        summary.tsanga_avg_ms,
        summary.bare_p50_ms,
        summary.bare_p95_ms,
        summary.tsanga_p50_ms,
        summary.tsanga_p95_ms,
        summary.bare_total_tokens,
        summary.tsanga_total_tokens,
        summary.tsanga_cache_hit_pct,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_alphabetical_truncated_bare_context() {
        let dir = std::env::temp_dir().join(format!("tsanga_ab_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a_dir")).unwrap();
        fs::create_dir_all(dir.join("z_dir")).unwrap();
        fs::write(dir.join("a_dir/big.txt"), "A".repeat(200)).unwrap();
        fs::write(dir.join("z_dir/small.txt"), "needle_here").unwrap();

        let ctx = build_bare_project_context(&dir, 120, &[]).unwrap();
        assert!(ctx.contains("a_dir/big.txt"));
        assert!(!ctx.contains("needle_here"));
        assert!(ctx.len() <= 120);
        let _ = fs::remove_dir_all(&dir);
    }
}

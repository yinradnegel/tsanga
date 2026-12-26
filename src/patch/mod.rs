pub mod invariants;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::types::CoreResult;
use serde::Deserialize;

use crate::index::ProjectFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs,
    Spaces(usize),
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchProposal {
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub edits: Vec<PatchEdit>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PatchEdit {
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub replace: String,
}

#[derive(Debug, Clone)]
pub struct StagedFile {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub old_text: String,
    pub new_text: String,
    pub normalized_indent: bool,
}

pub fn validate_rel_path(rel: &str) -> CoreResult<&Path> {
    if rel.is_empty() {
        return Err("empty file path".into());
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("absolute path rejected: {rel}"));
    }
    for comp in p.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(format!("unsafe path component in '{rel}'"));
        }
    }
    Ok(p)
}

pub fn detect_indent(text: &str) -> IndentStyle {
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    let mut min_spaces = usize::MAX;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tab_lines += 1;
        } else if line.starts_with(' ') {
            space_lines += 1;
            let count = line.bytes().take_while(|&b| b == b' ').count();
            if count > 0 {
                min_spaces = min_spaces.min(count);
            }
        }
    }
    if tab_lines >= space_lines && tab_lines > 0 {
        IndentStyle::Tabs
    } else if (2..usize::MAX).contains(&min_spaces) {
        IndentStyle::Spaces(min_spaces)
    } else {
        IndentStyle::Spaces(4)
    }
}

fn detect_space_step(block: &str) -> usize {
    let mut min_sp = usize::MAX;
    for line in block.lines() {
        let sp = line.bytes().take_while(|&b| b == b' ').count();
        if sp >= 2 {
            min_sp = min_sp.min(sp);
        }
    }
    if min_sp == 2 { 2 } else { 4 }
}

pub fn adapt_indent(block: &str, style: IndentStyle) -> (String, bool) {
    let space_step = detect_space_step(block);
    let mut changed = false;
    let lines: Vec<String> = block
        .lines()
        .map(|line| match style {
            IndentStyle::Tabs => {
                let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
                if leading_spaces >= space_step {
                    changed = true;
                    let tabs = leading_spaces / space_step;
                    let rem = leading_spaces % space_step;
                    format!("{}{}{}", "\t".repeat(tabs), " ".repeat(rem), &line[leading_spaces..])
                } else {
                    line.to_string()
                }
            }
            IndentStyle::Spaces(width) => {
                let leading_tabs = line.bytes().take_while(|&b| b == b'\t').count();
                if leading_tabs > 0 {
                    changed = true;
                    format!("{}{}", " ".repeat(leading_tabs * width), &line[leading_tabs..])
                } else {
                    line.to_string()
                }
            }
        })
        .collect();
    (lines.join("\n"), changed)
}

fn preserve_base_indent(orig_lines: &[String], start_line: usize, block: &str) -> (String, bool) {
    let Some(orig_line) = start_line.checked_sub(1).and_then(|i| orig_lines.get(i)) else {
        return (block.to_string(), false);
    };
    let base_len = orig_line
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    if base_len == 0 {
        return (block.to_string(), false);
    }
    let base_indent = &orig_line[..base_len];
    let Some(first_non_empty) = block.lines().find(|l| !l.trim().is_empty()) else {
        return (block.to_string(), false);
    };
    if first_non_empty.starts_with(' ') || first_non_empty.starts_with('\t') {
        return (block.to_string(), false);
    }
    let t = first_non_empty.trim_start();
    if t.starts_with(['}', ']', ')'])
        || [
            "def ", "class ", "fn ", "pub ", "func ", "struct ", "enum ",
            "impl ", "trait ", "mod ", "#![", "#[",
        ]
        .iter()
        .any(|kw| t.starts_with(kw))
    {
        return (block.to_string(), false);
    }
    let out: Vec<String> = block
        .lines()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                format!("{base_indent}{l}")
            }
        })
        .collect();
    (out.join("\n"), true)
}

pub fn stage_proposal(
    project_files: &[ProjectFile],
    proposal: &PatchProposal,
) -> CoreResult<Vec<StagedFile>> {
    if proposal.edits.is_empty() {
        return Ok(Vec::new());
    }
    let mut grouped: BTreeMap<&str, Vec<&PatchEdit>> = BTreeMap::new();
    for edit in &proposal.edits {
        grouped.entry(edit.file.as_str()).or_default().push(edit);
    }

    let mut staged = Vec::new();
    for (rel_path, mut edits) in grouped {
        let _ = validate_rel_path(rel_path)?;
        let pf = project_files
            .iter()
            .find(|f| f.rel_path == rel_path)
            .ok_or_else(|| format!("target file '{rel_path}' not found in project"))?;
        let old_text = fs::read_to_string(&pf.abs_path)
            .map_err(|e| format!("failed to read {}: {e}", pf.abs_path.display()))?;

        let line_ending = if old_text.contains("\r\n") { "\r\n" } else { "\n" };
        let had_trailing_nl = old_text.ends_with('\n');
        let style = detect_indent(&old_text);
        let mut lines: Vec<String> = old_text.lines().map(str::to_string).collect();
        let total = lines.len();

        edits.sort_by(|a, b| b.start_line.cmp(&a.start_line).then_with(|| b.end_line.cmp(&a.end_line)));
        let mut prev_start = usize::MAX;
        let mut any_norm = false;

        for e in edits {
            if e.start_line == 0 || e.start_line > e.end_line || e.end_line > total {
                return Err(format!(
                    "edit ({rel_path}): invalid line range {}..={} (file has {total} lines)",
                    e.start_line, e.end_line
                ));
            }
            if e.end_line >= prev_start {
                return Err(format!("edit ({rel_path}): overlapping line ranges"));
            }
            prev_start = e.start_line;

            let (adapted, norm) = adapt_indent(&e.replace, style);
            let (adapted, base_fixed) = preserve_base_indent(&lines, e.start_line, &adapted);
            if norm || base_fixed {
                any_norm = true;
            }
            let rep_lines: Vec<String> = if adapted.is_empty() {
                Vec::new()
            } else {
                adapted.lines().map(str::to_string).collect()
            };
            lines.splice((e.start_line - 1)..e.end_line, rep_lines);
        }

        let mut new_text = lines.join(line_ending);
        if had_trailing_nl && !new_text.is_empty() {
            new_text.push_str(line_ending);
        }
        if new_text == old_text {
            continue;
        }

        staged.push(StagedFile {
            rel_path: rel_path.to_string(),
            abs_path: pf.abs_path.clone(),
            old_text,
            new_text,
            normalized_indent: any_norm,
        });
    }
    Ok(staged)
}

pub fn format_diff(staged: &[StagedFile], use_ansi: bool) -> String {
    let mut out = String::new();
    for f in staged {
        let old_lines: Vec<&str> = f.old_text.lines().collect();
        let new_lines: Vec<&str> = f.new_text.lines().collect();
        let mut prefix = 0usize;
        while prefix < old_lines.len() && prefix < new_lines.len() && old_lines[prefix] == new_lines[prefix] {
            prefix += 1;
        }
        let mut suffix = 0usize;
        while suffix + prefix < old_lines.len()
            && suffix + prefix < new_lines.len()
            && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
        {
            suffix += 1;
        }

        if prefix == old_lines.len() && old_lines.len() == new_lines.len() {
            continue;
        }

        let header = format!("--- a/{}\n+++ b/{}\n", f.rel_path, f.rel_path);
        out.push_str(&header);

        let ctx_start = prefix.saturating_sub(2);
        let old_end = (old_lines.len() - suffix + 2).min(old_lines.len());
        let new_end = (new_lines.len() - suffix + 2).min(new_lines.len());

        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            ctx_start + 1,
            old_end - ctx_start,
            ctx_start + 1,
            new_end - ctx_start
        ));

        for line in &old_lines[ctx_start..prefix] {
            out.push_str(&format!("  {line}\n"));
        }
        for line in &old_lines[prefix..(old_lines.len() - suffix)] {
            if use_ansi {
                out.push_str(&format!("\x1b[31m- {line}\x1b[0m\n"));
            } else {
                out.push_str(&format!("- {line}\n"));
            }
        }
        for line in &new_lines[prefix..(new_lines.len() - suffix)] {
            if use_ansi {
                out.push_str(&format!("\x1b[32m+ {line}\x1b[0m\n"));
            } else {
                out.push_str(&format!("+ {line}\n"));
            }
        }
        for line in &old_lines[(old_lines.len() - suffix)..old_end] {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out
}

pub fn commit_with_backup(
    project_root: &Path,
    backups_dir: &Path,
    staged: &[StagedFile],
) -> CoreResult<PathBuf> {
    let canon_root = fs::canonicalize(project_root)
        .map_err(|e| format!("failed to canonicalize project root {}: {e}", project_root.display()))?;
    for f in staged {
        let _ = validate_rel_path(&f.rel_path)?;
        let meta = fs::symlink_metadata(&f.abs_path)
            .map_err(|e| format!("failed to inspect {}: {e}", f.abs_path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to overwrite symlink: {}", f.abs_path.display()));
        }
        let canon_target = fs::canonicalize(&f.abs_path)
            .map_err(|e| format!("failed to canonicalize {}: {e}", f.abs_path.display()))?;
        if !canon_target.starts_with(&canon_root) {
            return Err(format!("target escapes project root: {}", f.abs_path.display()));
        }
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let backup_root = backups_dir.join(format!("backup_{nanos}_{}", std::process::id()));
    fs::create_dir_all(&backup_root)
        .map_err(|e| format!("failed to create backup dir {}: {e}", backup_root.display()))?;

    for f in staged {
        let rel = validate_rel_path(&f.rel_path)?;
        let bak_path = backup_root.join(rel);
        if let Some(parent) = bak_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create backup subdir {}: {e}", parent.display()))?;
        }
        fs::write(&bak_path, &f.old_text)
            .map_err(|e| format!("failed to write backup {}: {e}", bak_path.display()))?;
    }

    let mut written: Vec<&StagedFile> = Vec::new();
    for f in staged {
        let parent = f.abs_path.parent().unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".ai_core_tmp_{}_{nanos}", std::process::id()));
        if let Err(e) = fs::write(&tmp, &f.new_text).and_then(|()| fs::rename(&tmp, &f.abs_path)) {
            let _ = fs::remove_file(&tmp);
            for prev in written {
                let _ = fs::write(&prev.abs_path, &prev.old_text);
            }
            return Err(format!("atomic commit failed on {}: {e} (rolled back)", f.abs_path.display()));
        }
        written.push(f);
    }

    Ok(backup_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapts_spaces_to_tabs_and_stages_multiple_edits_safely() {
        let dir = std::env::temp_dir().join(format!("ai_hands_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("player.gd");
        let orig = "extends CharacterBody3D\n\nfunc a():\n\tpass\n\nfunc b():\n\tpass\n";
        fs::write(&file, orig).unwrap();

        let pfs = vec![ProjectFile {
            rel_path: "player.gd".into(),
            abs_path: file.clone(),
            symbols: Vec::new(),
            class_refs: Vec::new(),
            raw_len: orig.len(),
            mtime: None,
        }];
        let prop = PatchProposal {
            plan: "update both".into(),
            edits: vec![
                PatchEdit {
                    file: "player.gd".into(),
                    start_line: 3,
                    end_line: 4,
                    replace: "func a():\n    return 1".into(),
                },
                PatchEdit {
                    file: "player.gd".into(),
                    start_line: 6,
                    end_line: 7,
                    replace: "func b():\n    return 2".into(),
                },
            ],
        };
        let staged = stage_proposal(&pfs, &prop).unwrap();
        assert_eq!(staged.len(), 1);
        assert!(staged[0].normalized_indent);
        assert!(staged[0].new_text.contains("\treturn 1"));
        assert!(staged[0].new_text.contains("\treturn 2"));

        let bak_dir = dir.join("backups");
        let bak = commit_with_backup(&dir, &bak_dir, &staged).unwrap();
        assert_eq!(fs::read_to_string(bak.join("player.gd")).unwrap(), orig);
        assert_eq!(fs::read_to_string(&file).unwrap(), staged[0].new_text);

        let diff = format_diff(&staged, false);
        assert!(diff.contains("- \tpass"));
        assert!(diff.contains("+ \treturn 1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adapts_two_space_indent_and_blocks_traversal() {
        assert!(validate_rel_path("../etc/passwd").is_err());
        assert!(validate_rel_path("/etc/passwd").is_err());
        assert!(validate_rel_path("scripts/player.gd").is_ok());

        let (adapted, changed) = adapt_indent("func f():\n  if x:\n    pass", IndentStyle::Tabs);
        assert!(changed);
        assert_eq!(adapted, "func f():\n\tif x:\n\t\tpass");

        let orig = vec!["def f(x):".to_string(), "    return x + 1".to_string()];
        let (indented, fixed) = preserve_base_indent(&orig, 2, "total = x - 1\nreturn max(0, total)");
        assert!(fixed);
        assert_eq!(indented, "    total = x - 1\n    return max(0, total)");

        let (top_kept, top_fixed) = preserve_base_indent(&orig, 2, "def g():\n    pass");
        assert!(!top_fixed);
        assert_eq!(top_kept, "def g():\n    pass");
    }
}

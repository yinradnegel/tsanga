pub mod ast;
pub mod bm25;
pub mod outline;

pub use outline::MetaFileSpec;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::types::CoreResult;
use bm25::{Bm25Index, ChunkSource};
use ast::LangKind;

const MAX_SCAN_FILES: usize = 4000;
const MAX_SCAN_FILE_BYTES: u64 = 8 * 1024 * 1024;

pub fn supported_languages() -> Vec<&'static str> {
    ast::supported_languages()
}

#[derive(Debug, Clone)]
pub struct ScanRules {
    pub code_exts: BTreeSet<String>,
    pub scan_all_text: bool,
    pub header_rules: BTreeMap<String, Vec<String>>,
    pub meta_specs: Vec<MetaFileSpec>,
    pub func_prefixes: Vec<String>,
    pub inherit_prefixes: Vec<String>,
    pub ignore_dirs: Vec<String>,
}

impl Default for ScanRules {
    fn default() -> Self {
        let mut code_exts = BTreeSet::new();
        for e in ["gd", "py", "rs"] {
            code_exts.insert(e.to_string());
        }
        Self {
            code_exts,
            scan_all_text: true,
            header_rules: BTreeMap::new(),
            meta_specs: Vec::new(),
            func_prefixes: vec!["func ".into(), "fn ".into(), "def ".into()],
            inherit_prefixes: vec!["extends ".into()],
            ignore_dirs: ["target", "build", "dist", "node_modules", "__pycache__"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProjectFile {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub symbols: Vec<String>,
    pub class_refs: Vec<String>,
    pub raw_len: usize,
    pub mtime: Option<SystemTime>,
}

#[derive(Debug, Clone)]
pub struct ProjectContext {
    pub root: PathBuf,
    pub files: Vec<ProjectFile>,
    pub project_meta: String,
    pub rules: ScanRules,
    bm25: Bm25Index,
}

impl ProjectContext {
    pub fn scan(root: &Path) -> CoreResult<Self> {
        Self::scan_with_rules(root, ScanRules::default())
    }

    pub fn scan_with_rules(root: &Path, rules: ScanRules) -> CoreResult<Self> {
        if !root.is_dir() {
            return Err(format!("project directory not found: {}", root.display()));
        }
        let prev = HashMap::new();
        let mut files = Vec::new();
        let mut fresh_texts = HashMap::new();
        walk_dir(root, root, &rules, &prev, &mut files, &mut fresh_texts)?;
        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        let bm25 = build_bm25_index(&files, &rules, &fresh_texts);
        let project_meta = outline::read_meta_files(root, &rules.meta_specs);
        Ok(Self {
            root: root.to_path_buf(),
            files,
            project_meta,
            rules,
            bm25,
        })
    }

    pub fn refresh(&mut self) -> CoreResult<usize> {
        let prev_len = self.files.len();
        let mut prev: HashMap<PathBuf, ProjectFile> = HashMap::with_capacity(prev_len);
        for f in self.files.drain(..) {
            prev.insert(f.abs_path.clone(), f);
        }
        let mut next = Vec::new();
        let mut fresh_texts = HashMap::new();
        walk_dir(&self.root, &self.root, &self.rules, &prev, &mut next, &mut fresh_texts)?;
        next.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        let changed = next
            .iter()
            .filter(|f| match prev.get(&f.abs_path) {
                Some(old) => old.mtime != f.mtime || old.raw_len != f.raw_len,
                None => true,
            })
            .count();
        self.files = next;
        self.project_meta = outline::read_meta_files(&self.root, &self.rules.meta_specs);
        if changed > 0 || self.files.len() != prev_len {
            let ordered: Vec<(PathBuf, String, bool)> = self
                .files
                .iter()
                .filter(|f| !is_header_only_file(&f.rel_path, &self.rules))
                .map(|f| (f.abs_path.clone(), f.rel_path.clone(), is_code_file(&f.rel_path, &self.rules)))
                .collect();
            self.bm25.update_incremental(&ordered, &fresh_texts);
        }
        Ok(changed)
    }

    pub fn ranked_paths(&self, query: &str) -> Vec<String> {
        let all_files: Vec<(String, bool)> = self
            .files
            .iter()
            .map(|f| (f.rel_path.clone(), is_code_file(&f.rel_path, &self.rules)))
            .collect();
        self.bm25.ranked_paths(query, &all_files)
    }

    pub fn repo_map_excluding(&self, exclude: &BTreeSet<String>, max_bytes: usize) -> String {
        let label = self.root.file_name().and_then(|n| n.to_str()).unwrap_or("project");
        let mut out = format!("Project: {label}\n");
        if !self.project_meta.is_empty() && out.len() + self.project_meta.len() <= max_bytes {
            out.push_str(&self.project_meta);
        }
        for f in &self.files {
            if exclude.contains(&f.rel_path) || f.symbols.is_empty() {
                continue;
            }
            let mut block = format!("=== {} ===\n", f.rel_path);
            for sym in &f.symbols {
                block.push_str("  ");
                block.push_str(sym);
                block.push('\n');
            }
            if out.len() + block.len() > max_bytes {
                out.push_str("...[repo_map truncated]\n");
                break;
            }
            out.push_str(&block);
        }
        out
    }

    pub fn select_focused_files(&self, query: &str, max_total_bytes: usize) -> (String, BTreeSet<String>) {
        self.bm25.select_focused(query, max_total_bytes)
    }

    pub fn collect_class_refs(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for f in &self.files {
            for r in &f.class_refs {
                set.insert(r.clone());
            }
        }
        set.into_iter().collect()
    }

    pub fn collect_self_classes(&self, rel_path: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(f) = self.files.iter().find(|f| f.rel_path == rel_path) {
            for sym in &f.symbols {
                let t = sym.trim();
                for pref in &self.rules.inherit_prefixes {
                    if let Some(rest) = t.strip_prefix(pref.as_str()) {
                        let cls = rest.split_whitespace().next().unwrap_or("");
                        if !cls.is_empty() {
                            out.push(cls.to_string());
                        }
                    }
                }
            }
        }
        out
    }

    pub fn collect_local_funcs(&self, rel_path: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(f) = self.files.iter().find(|f| f.rel_path == rel_path) {
            for sym in &f.symbols {
                let t = sym.trim();
                for pref in &self.rules.func_prefixes {
                    if let Some(rest) = t.strip_prefix(pref.as_str()) {
                        let name = rest.split('(').next().unwrap_or("").trim();
                        if !name.is_empty() {
                            out.push(name.to_string());
                        }
                    }
                }
            }
        }
        out
    }
}

fn build_bm25_index(
    files: &[ProjectFile],
    rules: &ScanRules,
    fresh_texts: &HashMap<PathBuf, String>,
) -> Bm25Index {
    let mut loaded: Vec<(usize, &ProjectFile, String)> = Vec::new();
    for (idx, f) in files.iter().enumerate() {
        if is_header_only_file(&f.rel_path, rules) {
            continue;
        }
        let text = if let Some(raw) = fresh_texts.get(&f.abs_path) {
            raw.clone()
        } else if let Ok(raw) = fs::read_to_string(&f.abs_path) {
            raw
        } else {
            continue;
        };
        loaded.push((idx, f, text));
    }
    let sources: Vec<ChunkSource<'_>> = loaded
        .iter()
        .map(|(idx, f, raw)| ChunkSource {
            file_idx: *idx,
            rel_path: &f.rel_path,
            abs_path: &f.abs_path,
            is_code: is_code_file(&f.rel_path, rules),
            raw,
        })
        .collect();
    Bm25Index::build(&sources)
}

fn is_code_file(rel_path: &str, rules: &ScanRules) -> bool {
    let ext = Path::new(rel_path).extension().and_then(|e| e.to_str()).unwrap_or("");
    rules.code_exts.contains(ext)
}

fn is_header_only_file(rel_path: &str, rules: &ScanRules) -> bool {
    let ext = Path::new(rel_path).extension().and_then(|e| e.to_str()).unwrap_or("");
    rules.header_rules.contains_key(ext)
}

fn extract_refs(symbols: &[String], inherit_prefixes: &[String], raw: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for sym in symbols {
        let t = sym.trim();
        for pref in inherit_prefixes {
            if let Some(rest) = t.strip_prefix(pref.as_str()) {
                let cls = rest.split_whitespace().next().unwrap_or("");
                if !cls.is_empty() {
                    set.insert(cls.to_string());
                }
            }
        }
    }
    for word in raw.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if word.len() >= 4
            && word.starts_with(|c: char| c.is_ascii_uppercase())
            && word.chars().any(|c| c.is_ascii_lowercase())
        {
            set.insert(word.to_string());
        }
    }
    set.into_iter().collect()
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    rules: &ScanRules,
    prev: &HashMap<PathBuf, ProjectFile>,
    out: &mut Vec<ProjectFile>,
    fresh_texts: &mut HashMap<PathBuf, String>,
) -> CoreResult<()> {
    if out.len() >= MAX_SCAN_FILES {
        return Ok(());
    }
    let Ok(entries_iter) = fs::read_dir(dir) else {
        return Ok(());
    };
    let mut entries: Vec<_> = entries_iter.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if out.len() >= MAX_SCAN_FILES {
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
            if is_ignored_dir(&name_str, &rules.ignore_dirs) {
                continue;
            }
            walk_dir(root, &path, rules, prev, out, fresh_texts)?;
        } else if ft.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let is_header = rules.header_rules.contains_key(ext);
            let is_code = rules.code_exts.contains(ext);
            if !is_header && !is_code && !rules.scan_all_text {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > MAX_SCAN_FILE_BYTES {
                continue;
            }
            let mtime = meta.modified().ok();
            let size_usize = meta.len() as usize;
            if let Some(cached) = prev.get(&path)
                && cached.mtime == mtime && cached.raw_len == size_usize {
                    out.push(cached.clone());
                    continue;
                }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if bytes.iter().take(1024).any(|&b| b == 0) {
                continue;
            }
            let Ok(raw) = String::from_utf8(bytes) else {
                continue;
            };
            let symbols = if let Some(prefixes) = rules.header_rules.get(ext) {
                outline::extract_header_lines(&raw, prefixes)
            } else if let Some(kind) = LangKind::from_ext(ext) {
                let ast_syms = ast::extract_symbols(kind, &raw);
                if ast_syms.is_empty() {
                    outline::extract_generic_outline(ext, &raw)
                } else {
                    ast_syms
                }
            } else {
                outline::extract_generic_outline(ext, &raw)
            };
            let class_refs = extract_refs(&symbols, &rules.inherit_prefixes, &raw);
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let raw_len = raw.len();
            fresh_texts.insert(path.clone(), raw);
            out.push(ProjectFile {
                rel_path: rel,
                abs_path: path,
                symbols,
                class_refs,
                raw_len,
                mtime,
            });
        }
    }
    Ok(())
}

fn is_ignored_dir(name: &str, configured: &[String]) -> bool {
    name.starts_with('.') || configured.iter().any(|d| d == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_mixed_text_csv_markdown_skips_binary_and_ranks_by_content() {
        let dir = std::env::temp_dir().join(format!("tsanga_univ_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("docs/notes_04.md"), "# Protocol\nRefund deadline is 14 days.\n").unwrap();
        fs::write(dir.join("data.csv"), "id,price,qty\n1,10.5,3\n").unwrap();
        fs::write(dir.join("image.bin"), [0u8, 159, 0, 255]).unwrap();
        fs::write(dir.join("main.c"), "int compute_tax(int x) {\n  return x;\n}\n").unwrap();

        let ctx = ProjectContext::scan(&dir).unwrap();
        assert_eq!(ctx.files.len(), 3);
        assert!(ctx.files.iter().all(|f| !f.rel_path.ends_with(".bin")));

        let ranked = ctx.ranked_paths("what is the refund deadline");
        assert_eq!(ranked.first().map(String::as_str), Some("docs/notes_04.md"));

        let (focused, _) = ctx.select_focused_files("refund deadline", 4096);
        assert!(focused.contains("L1: # Protocol"));
        assert!(focused.contains("Refund deadline is 14 days."));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_with_declarative_rules_and_refreshes() {
        let dir = std::env::temp_dir().join(format!("tsanga_ctx_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("project.cfg"), "[input]\njump={\n\"dz\":0.2\n}\n").unwrap();
        fs::write(dir.join("a_first.gd"), "extends Node\nfunc a():\n\tpass\n").unwrap();
        fs::write(dir.join("scripts/player.gd"), "extends CharacterBody3D\nfunc jump():\n\tpass\n").unwrap();

        let mut rules = ScanRules::default();
        rules.meta_specs.push(MetaFileSpec {
            file_name: "project.cfg".into(),
            sections: vec!["input".into()],
        });

        let mut ctx = ProjectContext::scan_with_rules(&dir, rules).unwrap();
        assert!(ctx.project_meta.contains("[project.cfg:input] jump"));
        assert_eq!(ctx.collect_self_classes("scripts/player.gd"), vec!["CharacterBody3D"]);
        assert_eq!(ctx.collect_local_funcs("scripts/player.gd"), vec!["jump"]);

        let (focused, included) = ctx.select_focused_files("edit jump in scripts/player.gd", 170);
        assert!(focused.contains("scripts/player.gd"));
        assert!(included.contains("scripts/player.gd"));

        let map = ctx.repo_map_excluding(&included, 4096);
        assert!(!map.contains("=== scripts/player.gd ==="));
        assert!(map.contains("=== a_first.gd ==="));

        fs::write(dir.join("scripts/enemy.gd"), "extends Node3D\n").unwrap();
        assert!(ctx.refresh().unwrap() >= 1);
        assert_eq!(ctx.files.len(), 4);

        fs::write(dir.join("main.go"), "package main\nfunc runServer() {}\n").unwrap();
        let mut go_rules = ScanRules::default();
        go_rules.code_exts.clear();
        go_rules.code_exts.insert("go".into());
        go_rules.scan_all_text = false;
        let go_ctx = ProjectContext::scan_with_rules(&dir, go_rules).unwrap();
        assert_eq!(go_ctx.files.len(), 1);
        assert_eq!(go_ctx.files[0].rel_path, "main.go");

        let mut mod_ctx = ProjectContext::scan(&dir).unwrap();
        fs::write(dir.join("scripts/player.gd"), "extends CharacterBody3D\nfunc dash():\n\tpass\n").unwrap();
        assert!(mod_ctx.refresh().unwrap() >= 1);
        let (focused_dash, _) = mod_ctx.select_focused_files("dash", 4096);
        assert!(focused_dash.contains("func dash():"));
        let ranked_a = mod_ctx.ranked_paths("func a");
        assert_eq!(ranked_a.first().map(String::as_str), Some("a_first.gd"));

        let _ = fs::remove_dir_all(&dir);
    }
}

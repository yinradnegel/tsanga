pub mod treesitter;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::abi::CoreResult;
use treesitter::LangKind;

pub fn supported_languages() -> Vec<&'static str> {
    treesitter::supported_languages()
}

#[derive(Debug, Clone)]
pub struct MetaFileSpec {
    pub file_name: String,
    pub sections: Vec<String>,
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
    pub search_blob: String,
    pub raw_len: usize,
    pub mtime: Option<SystemTime>,
}

#[derive(Debug, Clone)]
pub struct ProjectContext {
    pub root: PathBuf,
    pub files: Vec<ProjectFile>,
    pub project_meta: String,
    pub rules: ScanRules,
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
        walk_dir(root, root, &rules, &prev, &mut files)?;
        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        let project_meta = read_meta_files(root, &rules.meta_specs);
        Ok(Self {
            root: root.to_path_buf(),
            files,
            project_meta,
            rules,
        })
    }

    pub fn refresh(&mut self) -> CoreResult<usize> {
        let mut prev: HashMap<PathBuf, ProjectFile> = HashMap::with_capacity(self.files.len());
        for f in self.files.drain(..) {
            prev.insert(f.abs_path.clone(), f);
        }
        let mut next = Vec::new();
        walk_dir(&self.root, &self.root, &self.rules, &prev, &mut next)?;
        next.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        let changed = next
            .iter()
            .filter(|f| match prev.get(&f.abs_path) {
                Some(old) => old.mtime != f.mtime || old.raw_len != f.raw_len,
                None => true,
            })
            .count();
        self.files = next;
        self.project_meta = read_meta_files(&self.root, &self.rules.meta_specs);
        Ok(changed)
    }

    pub fn ranked_paths(&self, query: &str) -> Vec<String> {
        let mut scored: Vec<(usize, &ProjectFile)> = self
            .files
            .iter()
            .map(|f| (score_file(f, query, &self.rules), f))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.rel_path.cmp(&b.1.rel_path)));
        scored.into_iter().map(|(_, f)| f.rel_path.clone()).collect()
    }

    pub fn repo_map_excluding(&self, exclude: &BTreeSet<String>, max_bytes: usize) -> String {
        let mut out = format!("Project root: {}\n", self.root.display());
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
        let mut scored: Vec<(usize, &ProjectFile)> = self
            .files
            .iter()
            .filter(|f| !is_header_only_file(&f.rel_path, &self.rules) && f.raw_len <= 24_576)
            .map(|f| (score_file(f, query, &self.rules), f))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.rel_path.cmp(&b.1.rel_path)));

        let mut out = String::new();
        let mut included = BTreeSet::new();
        for (_, f) in scored {
            let Ok(txt) = fs::read_to_string(&f.abs_path) else {
                continue;
            };
            let lines: Vec<&str> = txt.lines().collect();
            let line_count = lines.len();
            let numbered = lines
                .into_iter()
                .enumerate()
                .map(|(i, l)| format!("L{}: {l}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            let block = format!(
                "--- BEGIN FILE: {} ---\n{numbered}\n--- END FILE ({line_count} lines) ---\n",
                f.rel_path
            );
            if out.len() + block.len() > max_total_bytes {
                continue;
            }
            out.push_str(&block);
            included.insert(f.rel_path.clone());
        }
        (out, included)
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

#[cfg(test)]
pub fn line_hash2(line: &str) -> u8 {
    let mut h: u32 = 0x811c_9dc5;
    for b in line.trim().as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    ((h ^ (h >> 8) ^ (h >> 16) ^ (h >> 24)) & 0xff) as u8
}

fn is_header_only_file(rel_path: &str, rules: &ScanRules) -> bool {
    let ext = Path::new(rel_path).extension().and_then(|e| e.to_str()).unwrap_or("");
    rules.header_rules.contains_key(ext)
}

fn score_file(f: &ProjectFile, query: &str, rules: &ScanRules) -> usize {
    let ext = Path::new(&f.rel_path).extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut score = if rules.code_exts.contains(ext) { 10 } else { 0 };
    if query.is_empty() {
        return score;
    }
    let q_lower = query.to_ascii_lowercase();
    let path_lower = f.rel_path.to_ascii_lowercase();
    if q_lower.contains(&path_lower) {
        score += 500;
    }
    if let Some(fname) = Path::new(&path_lower).file_name().and_then(|n| n.to_str()) {
        if q_lower.contains(fname) {
            score += 200;
        }
        if let Some(stem) = Path::new(fname).file_stem().and_then(|s| s.to_str()) {
            if stem.len() >= 3 && q_lower.contains(stem) {
                score += 80;
            }
        }
    }
    let mut seen_words = BTreeSet::new();
    for word in q_lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if word.len() >= 3 && seen_words.insert(word) {
            if f.symbols.iter().any(|s| s.to_ascii_lowercase().contains(word)) {
                score += 18;
            } else if f.search_blob.contains(word) {
                score += 12;
            }
        }
    }
    score
}

fn read_meta_files(root: &Path, specs: &[MetaFileSpec]) -> String {
    let mut out = String::new();
    for spec in specs {
        let p = root.join(&spec.file_name);
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let mut section = "";
        let mut by_section: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') && t.len() > 2 {
                section = &t[1..t.len() - 1];
                continue;
            }
            if t.is_empty() || t.starts_with(';') || t.starts_with('#') {
                continue;
            }
            if spec.sections.iter().any(|s| s == section) {
                if let Some((k, v)) = t.split_once('=') {
                    let key = k.trim();
                    let val = v.trim();
                    if !val.is_empty() && val.len() <= 80 {
                        by_section
                            .entry(section.to_string())
                            .or_default()
                            .push(format!("{key}={val}"));
                    } else if val.starts_with('{') {
                        by_section
                            .entry(section.to_string())
                            .or_default()
                            .push(key.to_string());
                    }
                }
            }
        }
        for (sec, items) in by_section {
            if !items.is_empty() {
                out.push_str(&format!("[{}:{}] {}\n", spec.file_name, sec, items.join(", ")));
            }
        }
    }
    out
}

fn extract_header_lines(src: &str, prefixes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if prefixes.iter().any(|p| t.starts_with(p.as_str())) {
            out.push(t.to_string());
        }
    }
    out
}

fn extract_generic_outline(ext: &str, raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    match ext {
        "md" => {
            for (idx, line) in raw.lines().enumerate() {
                let t = line.trim();
                if t.starts_with('#') {
                    out.push(format!("{t} [L{}]", idx + 1));
                    if out.len() >= 16 {
                        break;
                    }
                }
            }
        }
        "csv" | "tsv" => {
            let mut lines = raw.lines();
            if let Some(hdr) = lines.next() {
                let rows = lines.count();
                let preview: String = hdr.chars().take(120).collect();
                out.push(format!("columns: {preview} ({rows} rows)"));
            }
        }
        "json" => {
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw) {
                let keys: Vec<&str> = map.keys().take(16).map(String::as_str).collect();
                if !keys.is_empty() {
                    out.push(format!("keys: {}", keys.join(", ")));
                }
            }
        }
        "toml" | "ini" | "cfg" | "conf" => {
            for (idx, line) in raw.lines().enumerate() {
                let t = line.trim();
                if (t.starts_with('[') && t.ends_with(']'))
                    || (!t.starts_with('#') && !t.starts_with(';') && t.contains('='))
                {
                    let short: String = t.chars().take(90).collect();
                    out.push(format!("{short} [L{}]", idx + 1));
                    if out.len() >= 16 {
                        break;
                    }
                }
            }
        }
        _ => {
            for (idx, line) in raw.lines().enumerate() {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let is_decl = t.starts_with("fn ")
                    || t.starts_with("pub ")
                    || t.starts_with("func ")
                    || t.starts_with("function ")
                    || t.starts_with("export ")
                    || t.starts_with("class ")
                    || t.starts_with("struct ")
                    || t.starts_with("enum ")
                    || t.starts_with("CREATE ")
                    || t.starts_with("SELECT ");
                if is_decl || out.len() < 3 {
                    let short: String = t.chars().take(100).collect();
                    out.push(format!("{short} [L{}]", idx + 1));
                    if out.len() >= 14 {
                        break;
                    }
                }
            }
        }
    }
    if out.is_empty() {
        let count = raw.lines().count();
        if count > 0 {
            out.push(format!("text ({count} lines)"));
        }
    }
    out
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

fn build_search_blob(raw: &str) -> String {
    let mut end = raw.len().min(8192);
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_ascii_lowercase()
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    rules: &ScanRules,
    prev: &HashMap<PathBuf, ProjectFile>,
    out: &mut Vec<ProjectFile>,
) -> CoreResult<()> {
    if out.len() >= 1500 {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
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
            if is_ignored_dir(&name_str, &rules.ignore_dirs) {
                continue;
            }
            walk_dir(root, &path, rules, prev, out)?;
        } else if ft.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let is_header = rules.header_rules.contains_key(ext);
            let is_code = rules.code_exts.contains(ext) && LangKind::from_ext(ext).is_some();
            if !is_header && !is_code && !rules.scan_all_text {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > 512 * 1024 {
                continue;
            }
            let mtime = meta.modified().ok();
            let size_usize = meta.len() as usize;
            if let Some(cached) = prev.get(&path) {
                if cached.mtime == mtime && cached.raw_len == size_usize {
                    out.push(cached.clone());
                    continue;
                }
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
                extract_header_lines(&raw, prefixes)
            } else if let Some(kind) = LangKind::from_ext(ext) {
                treesitter::extract_symbols(kind, &raw)
            } else {
                extract_generic_outline(ext, &raw)
            };
            let class_refs = extract_refs(&symbols, &rules.inherit_prefixes, &raw);
            let search_blob = build_search_blob(&raw);
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(ProjectFile {
                rel_path: rel,
                abs_path: path,
                symbols,
                class_refs,
                search_blob,
                raw_len: raw.len(),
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
        assert_ne!(line_hash2("a"), line_hash2("b"));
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
        let _ = fs::remove_dir_all(&dir);
    }
}

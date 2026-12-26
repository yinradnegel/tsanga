use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct MetaFileSpec {
    pub file_name: String,
    pub sections: Vec<String>,
}

pub fn read_meta_files(root: &Path, specs: &[MetaFileSpec]) -> String {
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
            if spec.sections.iter().any(|s| s == section)
                && let Some((k, v)) = t.split_once('=') {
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
        for (sec, items) in by_section {
            if !items.is_empty() {
                out.push_str(&format!("[{}:{}] {}\n", spec.file_name, sec, items.join(", ")));
            }
        }
    }
    out
}

pub fn extract_header_lines(src: &str, prefixes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if prefixes.iter().any(|p| t.starts_with(p.as_str())) {
            out.push(t.to_string());
        }
    }
    out
}

pub fn extract_generic_outline(ext: &str, raw: &str) -> Vec<String> {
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
                    || t.starts_with("def ")
                    || t.starts_with("extends ")
                    || t.starts_with("signal ")
                    || t.starts_with("impl ")
                    || t.starts_with("trait ")
                    || t.starts_with("mod ")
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

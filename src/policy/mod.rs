pub mod grammar;
pub mod json_schema;

use std::fs;
use std::path::Path;

use crate::types::CoreResult;

pub use grammar::build_patch_grammar;
pub use json_schema::validate_json_against_schema;

#[derive(Debug, Clone)]
pub struct LangCapsule {
    pub name: String,
    pub system_rules: String,
    pub extensions: Vec<String>,
    pub sandbox_exts: Vec<String>,
    pub sandbox_files: Vec<String>,
    pub meta_file: Option<String>,
    pub meta_sections: Vec<String>,
    pub header_ext: Option<String>,
    pub header_prefixes: Vec<String>,
    pub func_prefix: Option<String>,
    pub inherit_prefix: Option<String>,
    pub comment_prefix: Option<String>,
    pub self_keyword: Option<String>,
    pub annotation_prefix: Option<char>,
    pub decl_keywords: Vec<String>,
    pub builtin_calls: Vec<String>,
    pub oracle_cmd: Option<String>,
    pub oracle_per_file_ext: Option<String>,
    pub oracle_trigger_ext: Option<String>,
    pub oracle_errors: Vec<String>,
    pub output_schema: Option<String>,
}

impl LangCapsule {
    pub fn load(path: &Path, fallback_name: &str) -> CoreResult<Self> {
        let meta = fs::metadata(path)
            .map_err(|e| format!("failed to inspect capsule {}: {e}", path.display()))?;
        if meta.len() > 1024 * 1024 {
            return Err(format!("capsule {} exceeds 1 MiB limit", path.display()));
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read capsule {}: {e}", path.display()))?;
        let mut cap = Self {
            name: fallback_name.to_string(),
            system_rules: String::new(),
            extensions: Vec::new(),
            sandbox_exts: Vec::new(),
            sandbox_files: Vec::new(),
            meta_file: None,
            meta_sections: Vec::new(),
            header_ext: None,
            header_prefixes: Vec::new(),
            func_prefix: None,
            inherit_prefix: None,
            comment_prefix: None,
            self_keyword: None,
            annotation_prefix: None,
            decl_keywords: Vec::new(),
            builtin_calls: Vec::new(),
            oracle_cmd: None,
            oracle_per_file_ext: None,
            oracle_trigger_ext: None,
            oracle_errors: Vec::new(),
            output_schema: None,
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                match key {
                    "name" => cap.name = val.to_string(),
                    "role" => {}
                    "system_rules" => cap.system_rules = val.to_string(),
                    "extensions" => cap.extensions = split_csv(val),
                    "sandbox_exts" => cap.sandbox_exts = split_csv(val),
                    "sandbox_files" => cap.sandbox_files = split_csv(val),
                    "meta_file" => cap.meta_file = (!val.is_empty()).then(|| val.to_string()),
                    "meta_sections" => cap.meta_sections = split_csv(val),
                    "header_ext" => cap.header_ext = (!val.is_empty()).then(|| val.to_string()),
                    "header_prefixes" => cap.header_prefixes = split_csv(val),
                    "func_prefix" => cap.func_prefix = (!val.is_empty()).then(|| format!("{val} ")),
                    "inherit_prefix" => cap.inherit_prefix = (!val.is_empty()).then(|| format!("{val} ")),
                    "comment_prefix" => cap.comment_prefix = (!val.is_empty()).then(|| val.to_string()),
                    "self_keyword" => cap.self_keyword = (!val.is_empty()).then(|| val.to_string()),
                    "annotation_prefix" => {
                        cap.annotation_prefix = match val {
                            "none" | "" => None,
                            other => other.chars().next(),
                        };
                    }
                    "decl_keywords" => cap.decl_keywords = split_csv(val),
                    "builtin_calls" => cap.builtin_calls = split_csv(val),
                    "oracle_cmd" => cap.oracle_cmd = (!val.is_empty()).then(|| val.to_string()),
                    "oracle_per_file_ext" => cap.oracle_per_file_ext = (!val.is_empty()).then(|| val.to_string()),
                    "oracle_trigger_ext" => cap.oracle_trigger_ext = (!val.is_empty()).then(|| val.to_string()),
                    "oracle_errors" => cap.oracle_errors = split_csv(val),
                    "output_schema" => cap.output_schema = (!val.is_empty()).then(|| val.to_string()),
                    other => return Err(format!("capsule {}: unknown key '{other}'", path.display())),
                }
            }
        }
        Ok(cap)
    }
}

fn split_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn extract_json_object(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return trimmed;
    }
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
            && end > start {
                return &trimmed[start..=end];
            }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_json_validates_schema_and_rejects_unknown_cap_key() {
        let extracted = extract_json_object("```json\n{\"plan\":\"p\",\"edits\":[]}\n```");
        assert_eq!(extracted, "{\"plan\":\"p\",\"edits\":[]}");

        let sch = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["time_s"],
            "properties": { "time_s": { "type": "number", "minimum": 0.0 } }
        });
        assert!(validate_json_against_schema(&serde_json::json!({"time_s": 2.0}), &sch).is_empty());
        assert!(!validate_json_against_schema(&serde_json::json!({"time_s": "bad"}), &sch).is_empty());
        assert!(!validate_json_against_schema(&serde_json::json!({"time_s": -1.0}), &sch).is_empty());
        assert!(!validate_json_against_schema(&serde_json::json!({"time_s": 2.0, "extra": 1}), &sch).is_empty());

        let dir = std::env::temp_dir().join(format!("tsanga_pol_bad_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bad_cap = dir.join("bad.cap");
        fs::write(&bad_cap, "name = test\noracl_cmd = typo\n").unwrap();
        assert!(LangCapsule::load(&bad_cap, "bad").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}

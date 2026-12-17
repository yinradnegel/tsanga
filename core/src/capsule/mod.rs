pub mod api_schema;
pub mod importers;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::abi::CoreResult;
use crate::config::Config;
use crate::context::{MetaFileSpec, ProjectContext, ScanRules};
use crate::hands::oracle::OracleSpec;
use api_schema::{ApiSchema, SyntaxRules};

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

pub struct TurnPreparation {
    pub system_override: Option<String>,
    pub context_tail: Option<String>,
    pub grammar: Option<String>,
}

pub struct SessionBundle {
    base_system: String,
    api_bytes: usize,
    files_bytes: usize,
    map_bytes: usize,
    lang_rules: Vec<String>,
    syntax: SyntaxRules,
    func_prefixes: Vec<String>,
    pub loaded_names: Vec<String>,
    pub apis: Vec<ApiSchema>,
    pub output_schema: Option<serde_json::Value>,
    pub oracles: Vec<OracleSpec>,
    pub sandbox_exts: BTreeSet<String>,
    pub sandbox_files: BTreeSet<String>,
    pub project: Option<ProjectContext>,
}

impl SessionBundle {
    pub fn init(cfg: &Config, capsule_names: &[String], project_dir: Option<&Path>) -> CoreResult<Self> {
        let mut lang_rules = Vec::new();
        let mut apis = Vec::new();
        let mut loaded_names = Vec::new();
        let mut oracles = Vec::new();
        let mut sandbox_exts = BTreeSet::new();
        let mut sandbox_files = BTreeSet::new();
        let mut scan_rules = ScanRules {
            ignore_dirs: cfg.ignore_dirs.clone(),
            ..ScanRules::default()
        };
        let mut custom_code_exts = BTreeSet::new();
        let mut custom_func_prefixes = Vec::new();
        let mut custom_inherit_prefixes = Vec::new();
        let mut syntax = SyntaxRules::default();
        let mut output_schema: Option<serde_json::Value> = None;

        for cap_name in capsule_names {
            let _ = crate::hands::validate_rel_path(cap_name)?;
            let fname = if cap_name.ends_with(".cap") {
                cap_name.clone()
            } else {
                format!("{cap_name}.cap")
            };
            let path = cfg.capsules_dir.join(&fname);
            if api_schema::is_binary_capsule(&path) {
                let api = ApiSchema::load(&path)?;
                loaded_names.push(api.version.clone());
                apis.push(api);
            } else {
                let lc = LangCapsule::load(&path, cap_name)?;
                loaded_names.push(lc.name.clone());
                if !lc.system_rules.is_empty() {
                    lang_rules.push(lc.system_rules.clone());
                }
                for ext in &lc.extensions {
                    custom_code_exts.insert(ext.clone());
                    sandbox_exts.insert(ext.clone());
                }
                for ext in &lc.sandbox_exts {
                    sandbox_exts.insert(ext.clone());
                }
                for f in &lc.sandbox_files {
                    sandbox_files.insert(f.clone());
                }
                if let Some(mf) = &lc.meta_file {
                    scan_rules.meta_specs.push(MetaFileSpec {
                        file_name: mf.clone(),
                        sections: lc.meta_sections.clone(),
                    });
                    sandbox_files.insert(mf.clone());
                }
                if let Some(he) = &lc.header_ext {
                    scan_rules.header_rules.insert(he.clone(), lc.header_prefixes.clone());
                    sandbox_exts.insert(he.clone());
                }
                if let Some(fp) = &lc.func_prefix {
                    custom_func_prefixes.push(fp.clone());
                }
                if let Some(ip) = &lc.inherit_prefix {
                    custom_inherit_prefixes.push(ip.clone());
                }
                if let Some(cp) = &lc.comment_prefix {
                    syntax.comment_prefix = cp.clone();
                }
                if let Some(sk) = &lc.self_keyword {
                    syntax.self_keyword = sk.clone();
                }
                if let Some(ap) = lc.annotation_prefix {
                    syntax.annotation_prefix = Some(ap);
                }
                if !lc.decl_keywords.is_empty() {
                    syntax.decl_keywords.extend(lc.decl_keywords.clone());
                }
                if !lc.builtin_calls.is_empty() {
                    syntax.builtin_calls.extend(lc.builtin_calls.clone());
                }
                if let Some(schema_ref) = &lc.output_schema {
                    let sp = crate::config::resolve_path(&cfg.capsules_dir, schema_ref);
                    let raw_s = fs::read_to_string(&sp)
                        .map_err(|e| format!("failed to read output_schema {}: {e}", sp.display()))?;
                    let val: serde_json::Value = serde_json::from_str(&raw_s)
                        .map_err(|e| format!("invalid JSON in output_schema {}: {e}", sp.display()))?;
                    output_schema = Some(val);
                }
                if let Some(cmd) = &lc.oracle_cmd {
                    oracles.push(OracleSpec {
                        name: lc.name.clone(),
                        cmd_template: cmd.clone(),
                        per_file_ext: lc.oracle_per_file_ext.clone(),
                        trigger_ext: lc.oracle_trigger_ext.clone(),
                        error_markers: lc.oracle_errors.clone(),
                    });
                }
            }
        }

        if !custom_code_exts.is_empty() {
            scan_rules.code_exts = custom_code_exts;
            scan_rules.scan_all_text = false;
        }
        if !custom_func_prefixes.is_empty() {
            scan_rules.func_prefixes = custom_func_prefixes.clone();
        }
        if !custom_inherit_prefixes.is_empty() {
            scan_rules.inherit_prefixes = custom_inherit_prefixes;
        }
        let func_prefixes = if custom_func_prefixes.is_empty() {
            scan_rules.func_prefixes.clone()
        } else {
            custom_func_prefixes
        };

        let project = match project_dir {
            Some(dir) => Some(ProjectContext::scan_with_rules(dir, scan_rules)?),
            None => None,
        };

        Ok(Self {
            base_system: cfg.system_prompt.clone(),
            api_bytes: cfg.context_api_bytes,
            files_bytes: cfg.context_files_bytes,
            map_bytes: cfg.context_map_bytes,
            lang_rules,
            syntax,
            func_prefixes,
            loaded_names,
            apis,
            output_schema,
            oracles,
            sandbox_exts,
            sandbox_files,
            project,
        })
    }

    pub fn prepare_turn(&mut self, query: &str, patch_mode: bool) -> CoreResult<TurnPreparation> {
        if let Some(ctx) = self.project.as_mut() {
            let _ = ctx.refresh();
        }

        let mut tail = String::new();
        let mut primary_refs = Vec::new();
        let mut secondary_refs = Vec::new();

        if let Some(ctx) = &self.project {
            for f in &ctx.files {
                for s in &f.symbols {
                    let t = s.trim();
                    for pref in &ctx.rules.inherit_prefixes {
                        if let Some(rest) = t.strip_prefix(pref.as_str()) {
                            let cls = rest.split_whitespace().next().unwrap_or("");
                            if !cls.is_empty() {
                                primary_refs.push(cls.to_string());
                            }
                        }
                    }
                }
            }
            secondary_refs = ctx.collect_class_refs();
        }

        for api in &self.apis {
            tail.push_str(&api.format_brief_for_query(
                &primary_refs,
                &secondary_refs,
                query,
                self.api_bytes,
            ));
            tail.push('\n');
        }

        if let Some(ctx) = &self.project {
            let (focused, included) = ctx.select_focused_files(query, self.files_bytes);
            let map = ctx.repo_map_excluding(&included, self.map_bytes);
            if !map.trim().is_empty() {
                tail.push_str(&map);
                tail.push('\n');
            }
            if !focused.is_empty() {
                tail.push_str(&focused);
            }
        }

        let mut sys_parts = Vec::new();
        if !self.loaded_names.is_empty() {
            sys_parts.push(format!("Active capsules: {}.", self.loaded_names.join(", ")));
        }
        sys_parts.extend(self.lang_rules.iter().cloned());

        let grammar = if patch_mode {
            let ranked = self
                .project
                .as_ref()
                .map(|c| c.ranked_paths(query))
                .unwrap_or_default();
            Some(build_patch_grammar(&ranked))
        } else {
            None
        };

        let system_override = if sys_parts.is_empty() {
            None
        } else {
            Some(format!("{} {}", self.base_system, sys_parts.join(" ")))
        };

        Ok(TurnPreparation {
            system_override,
            context_tail: (!tail.is_empty()).then_some(tail),
            grammar,
        })
    }

    pub fn error_hints(&self, errs: &[String]) -> Vec<String> {
        let joined = errs.join(" ");
        let mut out = Vec::new();
        for api in &self.apis {
            out.extend(api.hints_for_error(&joined));
        }
        out
    }

    pub fn oracle_tag(&self) -> String {
        if self.oracles.is_empty() {
            "static".to_string()
        } else {
            let names: Vec<&str> = self.oracles.iter().map(|o| o.name.as_str()).collect();
            format!("static+{}", names.join("+"))
        }
    }

    pub fn parse_proposal(&self, raw_json: &str) -> CoreResult<PatchProposal> {
        let cleaned = extract_json_object(raw_json);
        serde_json::from_str(cleaned).map_err(|e| format!("invalid patch JSON: {e}"))
    }

    pub fn verify_proposal_static(&self, proposal: &PatchProposal) -> Vec<String> {
        let mut errors = Vec::new();
        for (idx, edit) in proposal.edits.iter().enumerate() {
            let n = idx + 1;
            if let Err(e) = crate::hands::validate_rel_path(&edit.file) {
                errors.push(format!("edit #{n}: {e}"));
                continue;
            }
            if has_line_number_prefix(&edit.replace) {
                errors.push(format!("edit #{n}: remove L-line number prefixes (like L6:) from replace"));
            }
            let mut self_classes = Vec::new();
            let mut local_funcs = Vec::new();
            let mut remaining_text = String::new();

            if let Some(ctx) = &self.project {
                self_classes = ctx.collect_self_classes(&edit.file);
                local_funcs = ctx.collect_local_funcs(&edit.file);
                let target = ctx.files.iter().find(|f| f.rel_path == edit.file);
                match target.and_then(|f| fs::read_to_string(&f.abs_path).ok()) {
                    Some(content) => {
                        let lines: Vec<&str> = content.lines().collect();
                        let total = lines.len();
                        if edit.start_line == 0 || edit.start_line > edit.end_line || edit.end_line > total {
                            errors.push(format!(
                                "edit #{n} ({}): invalid line range {}..={} (file has {total} lines)",
                                edit.file, edit.start_line, edit.end_line
                            ));
                        } else {
                            let mut rem = Vec::new();
                            for (i, line) in lines.iter().enumerate() {
                                let ln = i + 1;
                                if ln < edit.start_line || ln > edit.end_line {
                                    rem.push(*line);
                                }
                            }
                            remaining_text = rem.join("\n");
                        }
                    }
                    None => errors.push(format!("edit #{n}: file '{}' not in project", edit.file)),
                }
            }

            if !remaining_text.is_empty() {
                for dup in find_duplicate_defs(&remaining_text, &edit.replace, &self.func_prefixes) {
                    errors.push(format!("edit #{n}: replacement duplicates existing '{dup}'"));
                }
            }

            for api in &self.apis {
                for w in api.check_code_calls(&self.syntax, &self_classes, &local_funcs, &edit.replace) {
                    errors.push(format!("edit #{n} API: {w}"));
                }
            }
        }
        errors
    }
}

pub fn extract_json_object(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return trimmed;
    }
    if let Some(start) = trimmed.find('{') {
        if let Some(end) = trimmed.rfind('}') {
            if end > start {
                return &trimmed[start..=end];
            }
        }
    }
    trimmed
}

pub fn lookup_api_detail(capsules_dir: &Path, class_name: &str) -> CoreResult<String> {
    let entries = fs::read_dir(capsules_dir)
        .map_err(|e| format!("failed to read {}: {e}", capsules_dir.display()))?;
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    let mut loaded_any = false;
    for path in paths {
        if path.is_file() && api_schema::is_binary_capsule(&path) {
            loaded_any = true;
            let api = ApiSchema::load(&path)?;
            if let Some(detail) = api.format_class_detail(class_name) {
                return Ok(detail);
            }
        }
    }
    if !loaded_any {
        Err(format!("no binary API capsules found in {}", capsules_dir.display()))
    } else {
        Err(format!("class '{class_name}' not found in any capsule"))
    }
}

fn has_line_number_prefix(block: &str) -> bool {
    block.lines().any(|line| {
        let Some(rest) = line.trim_start().strip_prefix('L') else {
            return false;
        };
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        let tail = &rest[digits..];
        if tail == ":" || tail.starts_with(": ") {
            return true;
        }
        if let Some(after_hash) = tail.strip_prefix('#') {
            let hex = after_hash.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
            if hex > 0 {
                let end = &after_hash[hex..];
                return end == ":" || end.starts_with(": ");
            }
        }
        false
    })
}

pub fn validate_json_against_schema(val: &serde_json::Value, schema: &serde_json::Value) -> Vec<String> {
    let mut errs = Vec::new();
    check_schema_node("$", val, schema, &mut errs);
    errs
}

fn check_schema_node(path: &str, val: &serde_json::Value, schema: &serde_json::Value, errs: &mut Vec<String>) {
    if let Some(expected_ty) = schema.get("type").and_then(|v| v.as_str()) {
        let ok = match expected_ty {
            "object" => val.is_object(),
            "array" => val.is_array(),
            "string" => val.is_string(),
            "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
            "number" => val.is_number(),
            "boolean" => val.is_boolean(),
            "null" => val.is_null(),
            _ => true,
        };
        if !ok {
            errs.push(format!("{path}: expected type '{expected_ty}'"));
            return;
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(|v| v.as_array()) {
        if !allowed.iter().any(|a| a == val) {
            errs.push(format!("{path}: value not in schema enum"));
        }
    }
    if let (Some(obj), Some(req)) = (val.as_object(), schema.get("required").and_then(|v| v.as_array())) {
        for r in req {
            if let Some(k) = r.as_str() {
                if !obj.contains_key(k) {
                    errs.push(format!("{path}: missing required field '{k}'"));
                }
            }
        }
    }
    if let (Some(obj), Some(props)) = (val.as_object(), schema.get("properties").and_then(|v| v.as_object())) {
        for (k, sub_val) in obj {
            if let Some(sub_schema) = props.get(k) {
                check_schema_node(&format!("{path}.{k}"), sub_val, sub_schema, errs);
            }
        }
    }
    if let (Some(arr), Some(item_schema)) = (val.as_array(), schema.get("items")) {
        for (i, item) in arr.iter().enumerate() {
            check_schema_node(&format!("{path}[{i}]"), item, item_schema, errs);
        }
    }
}

fn leading_indent_width(line: &str) -> usize {
    line.bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .map(|b| if b == b'\t' { 4 } else { 1 })
        .sum()
}

fn find_duplicate_defs(remaining_file: &str, replace_block: &str, func_prefixes: &[String]) -> Vec<String> {
    let mut existing = BTreeSet::new();
    for line in remaining_file.lines() {
        let indent = leading_indent_width(line);
        let t = line.trim_start();
        for pref in func_prefixes {
            if let Some(rest) = t.strip_prefix(pref.as_str()) {
                let name = rest.split('(').next().unwrap_or("").trim();
                if !name.is_empty() {
                    existing.insert((indent, format!("{pref}{name}")));
                }
            }
        }
    }
    let mut dups = Vec::new();
    for line in replace_block.lines() {
        let indent = leading_indent_width(line);
        let t = line.trim_start();
        for pref in func_prefixes {
            if let Some(rest) = t.strip_prefix(pref.as_str()) {
                let name = rest.split('(').next().unwrap_or("").trim();
                let key = (indent, format!("{pref}{name}"));
                if existing.contains(&key) {
                    dups.push(key.1);
                }
            }
        }
    }
    dups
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

pub fn build_patch_grammar(files: &[String]) -> String {
    let (file_rule, edits_rule) = if files.is_empty() {
        ("json_str".to_string(), "| edit (\",\" edit)*")
    } else {
        let rule = files
            .iter()
            .take(128)
            .map(|f| lark_json_string_literal(f))
            .collect::<Vec<_>>()
            .join(" | ");
        (rule, "edit (\",\" edit)*")
    };
    format!(
        "%llguidance {{}}\n\
         start: \"{{\\\"plan\\\":\" json_str \",\\\"edits\\\":[\" {edits_rule} \"]}}\"\n\
         edit: \"{{\\\"file\\\":\" file_path \",\\\"start_line\\\":\" int_num \",\\\"end_line\\\":\" int_num \",\\\"replace\\\":\" json_str \"}}\"\n\
         file_path: {file_rule}\n\
         int_num: /[1-9][0-9]{{0,4}}/\n\
         json_str: /\"([^\\x00-\\x1f\"\\\\]|\\\\[\"\\\\bfnrt]|\\\\u[0-9a-fA-F]{{4}})*\"/\n"
    )
}

fn lark_json_string_literal(s: &str) -> String {
    let json_lit = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    let mut out = String::with_capacity(json_lit.len() + 4);
    out.push('"');
    for ch in json_lit.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_strict_non_empty_grammar_and_validates_caps() {
        let g = build_patch_grammar(&["src/main.rs".into()]);
        assert!(g.starts_with("%llguidance {}"));
        assert!(g.contains("\"\\\"src/main.rs\\\"\""));
        assert!(g.contains("edit (\",\" edit)*"));
        assert!(!g.contains("| edit"));

        let extracted = extract_json_object("```json\n{\"plan\":\"p\",\"edits\":[]}\n```");
        assert_eq!(extracted, "{\"plan\":\"p\",\"edits\":[]}");

        let prefixes = vec!["fn ".to_string(), "func ".to_string()];
        let rem = "fn step() {}\n";
        let rep = "fn step() { 1 }\n";
        assert_eq!(find_duplicate_defs(rem, rep, &prefixes), vec!["fn step"]);

        let nested = "class Inner:\n\tfunc init():\n\t\tpass\n";
        assert!(find_duplicate_defs(nested, "func init():\n\tpass\n", &prefixes).is_empty());
        assert!(has_line_number_prefix("L6: fn step()"));
        assert!(has_line_number_prefix("L6#a3: fn step()"));

        let sch = serde_json::json!({
            "type": "object",
            "required": ["time_s"],
            "properties": { "time_s": { "type": "number" } }
        });
        assert!(validate_json_against_schema(&serde_json::json!({"time_s": 2.0}), &sch).is_empty());
        assert!(!validate_json_against_schema(&serde_json::json!({"time_s": "bad"}), &sch).is_empty());

        let dir = std::env::temp_dir().join(format!("tsanga_cap_bad_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bad_cap = dir.join("bad.cap");
        fs::write(&bad_cap, "name = test\noracl_cmd = typo\n").unwrap();
        assert!(LangCapsule::load(&bad_cap, "bad").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}

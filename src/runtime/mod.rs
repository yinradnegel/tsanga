pub mod repair;
pub mod turn;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::config::Config;
use crate::index::{MetaFileSpec, ProjectContext, ScanRules};
use crate::patch::{self, PatchProposal};
use crate::policy::{self, LangCapsule};
use crate::sandbox::bwrap::OracleSpec;
use crate::sdk::{self, ApiSchema, SyntaxRules};
use crate::types::CoreResult;

pub use turn::{RuntimeCtx, TurnContext, accumulate_stats, run_turn, run_turn_dccd, verify_schema_output};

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
            let _ = patch::validate_rel_path(cap_name)?;
            let fname = if cap_name.ends_with(".cap") {
                cap_name.clone()
            } else {
                format!("{cap_name}.cap")
            };
            let path = if fname.contains('/') || fname.contains('\\') {
                cfg.root.join(&fname)
            } else {
                cfg.capsules_dir.join(&fname)
            };
            if sdk::is_binary_capsule(&path) {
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
            Some(policy::build_patch_grammar(&ranked))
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
        let cleaned = policy::extract_json_object(raw_json);
        serde_json::from_str(cleaned).map_err(|e| format!("invalid patch JSON: {e}"))
    }

    pub fn verify_proposal_static(&self, proposal: &PatchProposal) -> Vec<String> {
        let mut errors = Vec::new();
        for (idx, edit) in proposal.edits.iter().enumerate() {
            let n = idx + 1;
            if let Err(e) = patch::validate_rel_path(&edit.file) {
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
                    errors.push(format!(
                        "edit #{n}: replacement duplicates existing '{dup}' outside lines {}..={} (omit '{dup}' from replace or expand end_line)",
                        edit.start_line, edit.end_line
                    ));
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

pub fn lookup_api_detail(capsules_dir: &Path, class_name: &str) -> CoreResult<String> {
    let entries = fs::read_dir(capsules_dir)
        .map_err(|e| format!("failed to read {}: {e}", capsules_dir.display()))?;
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    let mut loaded_any = false;
    for path in paths {
        if path.is_file() && sdk::is_binary_capsule(&path) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_duplicate_defs_line_prefixes_and_relative_capsule_paths() {
        let prefixes = vec!["fn ".to_string(), "func ".to_string()];
        let rem = "fn step() {}\n";
        let rep = "fn step() { 1 }\n";
        assert_eq!(find_duplicate_defs(rem, rep, &prefixes), vec!["fn step"]);

        let nested = "class Inner:\n\tfunc init():\n\t\tpass\n";
        assert!(find_duplicate_defs(nested, "func init():\n\tpass\n", &prefixes).is_empty());
        assert!(has_line_number_prefix("L6: fn step()"));
        assert!(has_line_number_prefix("L6#a3: fn step()"));

        let dir = std::env::temp_dir().join(format!("tsanga_rt_sess_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("examples/capsules")).unwrap();
        fs::write(dir.join("examples/capsules/py.cap"), "name = py\nextensions = py\n").unwrap();
        let cfg = Config::defaults(&dir);
        let bundle = SessionBundle::init(&cfg, &["examples/capsules/py.cap".into()], None).unwrap();
        assert_eq!(bundle.loaded_names, vec!["py".to_string()]);
        assert!(SessionBundle::init(&cfg, &["../evil.cap".into()], None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}

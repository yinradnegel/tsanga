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
         start: \"{{\\\"plan\\\":\" plan_str \",\\\"edits\\\":[\" {edits_rule} \"]}}\"\n\
         edit: \"{{\\\"file\\\":\" file_path \",\\\"start_line\\\":\" int_num \",\\\"end_line\\\":\" int_num \",\\\"replace\\\":\" json_str \"}}\"\n\
         file_path: {file_rule}\n\
         int_num: /[1-9][0-9]{{0,4}}/\n\
         plan_str: /\"([^\\x00-\\x1f\"\\\\]|\\\\[\"\\\\bfnrt]|\\\\u[0-9a-fA-F]{{4}}){{0,200}}\"/\n\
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
    fn generates_strict_non_empty_patch_grammar() {
        let g = build_patch_grammar(&["src/main.rs".into()]);
        assert!(g.starts_with("%llguidance {}"));
        assert!(g.contains("plan_str:"));
        assert!(g.contains("{0,200}"));
        assert!(g.contains("\"\\\"src/main.rs\\\"\""));
        assert!(g.contains("edit (\",\" edit)*"));
        assert!(!g.contains("| edit"));
    }
}

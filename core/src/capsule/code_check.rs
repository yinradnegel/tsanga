use crate::capsule::api_schema::ApiSchema;

#[derive(Debug, Clone)]
pub struct SyntaxRules {
    pub comment_prefix: String,
    pub annotation_prefix: Option<char>,
    pub decl_keywords: Vec<String>,
    pub builtin_calls: Vec<String>,
    pub self_keyword: String,
}

impl Default for SyntaxRules {
    fn default() -> Self {
        Self {
            comment_prefix: "#".to_string(),
            annotation_prefix: Some('@'),
            decl_keywords: vec!["func".into(), "signal".into(), "fn".into(), "def".into()],
            builtin_calls: [
                "if", "elif", "while", "for", "match", "return", "not", "and", "or",
                "assert", "await", "super", "range", "preload", "load", "len",
                "int", "float", "bool", "str",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            self_keyword: "self".to_string(),
        }
    }
}

impl ApiSchema {
    pub fn check_code_calls(
        &self,
        syntax: &SyntaxRules,
        self_classes: &[String],
        local_funcs: &[String],
        code: &str,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        let bytes = code.as_bytes();
        let comment_bytes = syntax.comment_prefix.as_bytes();
        let mut i = 0;

        while i < bytes.len() {
            if !comment_bytes.is_empty() && bytes[i..].starts_with(comment_bytes) {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = &code[start..i];
                let is_self = !syntax.self_keyword.is_empty() && ident == syntax.self_keyword;
                if i < bytes.len() && bytes[i] == b'.' && (is_self || self.has_class_or_singleton(ident)) {
                    i += 1;
                    let m_start = i;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                        i += 1;
                    }
                    let member = &code[m_start..i];
                    if !member.is_empty() {
                        let arg_count = if i < bytes.len() && bytes[i] == b'(' {
                            count_call_args(&code[i..])
                        } else {
                            None
                        };
                        if is_self {
                            if !local_funcs.iter().any(|f| f == member) && !self_classes.is_empty() {
                                let found = self_classes.iter().find_map(|c| self.find_method(c, member));
                                match found {
                                    Some(m) => {
                                        if let Some(n) = arg_count {
                                            if !args_in_range(n, m.min_args, m.max_args) {
                                                warnings.push(format!(
                                                    "{}.{member} expects {}-{} args, got {n}",
                                                    syntax.self_keyword, m.min_args, m.max_args
                                                ));
                                            }
                                        }
                                    }
                                    None if !self_classes.iter().any(|c| self.has_member(c, member)) => {
                                        warnings.push(format!(
                                            "{}.{member} does not exist on [{}]",
                                            syntax.self_keyword,
                                            self_classes.join(", ")
                                        ));
                                    }
                                    None => {}
                                }
                            }
                        } else if let Some(m) = self.find_method(ident, member) {
                            if let Some(n) = arg_count {
                                if !args_in_range(n, m.min_args, m.max_args) {
                                    warnings.push(format!(
                                        "{ident}.{member} expects {}-{} args, got {n}",
                                        m.min_args, m.max_args
                                    ));
                                }
                            }
                        } else if !self.has_member(ident, member) {
                            let hint = self.member_hints(ident);
                            warnings.push(format!("{ident}.{member} does not exist in {}{hint}", self.version));
                        }
                    }
                    continue;
                }
                if i < bytes.len() && bytes[i] == b'(' {
                    let prev_char = start.checked_sub(1).and_then(|idx| bytes.get(idx)).copied();
                    let prev_word = code[..start]
                        .trim_end()
                        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .next()
                        .unwrap_or("");
                    let is_annot = syntax
                        .annotation_prefix
                        .is_some_and(|ch| prev_char == Some(ch as u8));
                    if prev_char != Some(b'.')
                        && !is_annot
                        && !syntax.decl_keywords.iter().any(|k| k == prev_word)
                        && !syntax.builtin_calls.iter().any(|b| b == ident)
                        && !local_funcs.iter().any(|f| f == ident)
                        && !self.has_class_or_singleton(ident)
                    {
                        let arg_count = count_call_args(&code[i..]);
                        if let Some((_, min_a, max_a)) = self.utility_functions.iter().find(|(u, _, _)| u == ident) {
                            if let Some(n) = arg_count {
                                if !args_in_range(n, *min_a, *max_a) {
                                    warnings.push(format!("{ident}() expects {min_a}-{max_a} args, got {n}"));
                                }
                            }
                        } else if !self_classes.is_empty() {
                            if let Some(m) = self_classes.iter().find_map(|c| self.find_method(c, ident)) {
                                if let Some(n) = arg_count {
                                    if !args_in_range(n, m.min_args, m.max_args) {
                                        warnings.push(format!(
                                            "{ident}() expects {}-{} args, got {n}",
                                            m.min_args, m.max_args
                                        ));
                                    }
                                }
                            } else if !self_classes.iter().any(|c| self.has_member(c, ident)) {
                                warnings.push(format!(
                                    "{ident}() does not exist on [{}] or utility functions",
                                    self_classes.join(", ")
                                ));
                            }
                        }
                    }
                }
                continue;
            }
            i += 1;
        }
        warnings
    }
}

fn args_in_range(got: usize, min_a: u8, max_a: u8) -> bool {
    if max_a == 255 {
        got >= min_a as usize
    } else {
        got >= min_a as usize && got <= max_a as usize
    }
}

fn count_call_args(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    if bytes.first().copied() != Some(b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut commas = 0usize;
    let mut has_token = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let q = b;
            has_token = true;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => {
                if depth >= 1 {
                    has_token = true;
                }
                depth += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(if !has_token { 0 } else { commas + 1 });
                }
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
            }
            b',' if depth == 1 => {
                commas += 1;
            }
            c if depth >= 1 && !c.is_ascii_whitespace() => {
                has_token = true;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

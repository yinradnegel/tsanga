#[cfg(feature = "ast")]
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LangKind {
    GdScript,
    Python,
    Rust,
}

impl LangKind {
    pub fn from_ext(ext: &str) -> Option<Self> {
        match ext {
            "gd" => Some(Self::GdScript),
            "py" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            _ => None,
        }
    }
}

pub fn supported_languages() -> Vec<&'static str> {
    #[cfg(feature = "ast")]
    {
        let mut langs = Vec::new();
        let checks: [(&str, tree_sitter::Language); 3] = [
            ("gdscript", tree_sitter_gdscript::LANGUAGE.into()),
            ("python", tree_sitter_python::LANGUAGE.into()),
            ("rust", tree_sitter_rust::LANGUAGE.into()),
        ];
        for (name, lang) in checks {
            let mut parser = Parser::new();
            if parser.set_language(&lang).is_ok() {
                langs.push(name);
            }
        }
        langs
    }
    #[cfg(not(feature = "ast"))]
    {
        Vec::new()
    }
}

pub fn extract_symbols(kind: LangKind, source: &str) -> Vec<String> {
    #[cfg(feature = "ast")]
    {
        let lang: tree_sitter::Language = match kind {
            LangKind::GdScript => tree_sitter_gdscript::LANGUAGE.into(),
            LangKind::Python => tree_sitter_python::LANGUAGE.into(),
            LangKind::Rust => tree_sitter_rust::LANGUAGE.into(),
        };
        let mut parser = Parser::new();
        if parser.set_language(&lang).is_err() {
            return Vec::new();
        }
        let Some(tree) = parser.parse(source, None) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        collect_node(kind, tree.root_node(), source, 0, &mut out);
        out
    }
    #[cfg(not(feature = "ast"))]
    {
        let _ = (kind, source);
        Vec::new()
    }
}

#[cfg(feature = "ast")]
fn collect_node(kind: LangKind, node: Node<'_>, src: &str, depth: usize, out: &mut Vec<String>) {
    let indent = "  ".repeat(depth.min(4));
    let k = node.kind();
    let start_line = node.start_position().row + 1;
    let end_line = node.end_position().row + 1;

    match kind {
        LangKind::GdScript => match k {
            "extends_statement" | "class_name_statement" | "signal_statement" | "const_statement" => {
                out.push(format!("{indent}{}", first_line(node_slice(node, src))));
                return;
            }
            "variable_statement" | "export_variable_statement" => {
                if depth == 0 {
                    out.push(format!("{indent}{}", first_line(node_slice(node, src))));
                }
                return;
            }
            "enum_definition" => {
                out.push(format!("{indent}{} [L{start_line}-L{end_line}]", first_line(node_slice(node, src))));
                return;
            }
            "function_definition" | "constructor_definition" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                return;
            }
            "class_definition" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                if let Some(body) = node.child_by_field_name("body") {
                    recurse_children(kind, body, src, depth + 1, out);
                }
                return;
            }
            _ => {}
        },
        LangKind::Rust => match k {
            "struct_item" | "enum_item" | "trait_item" | "type_item" => {
                out.push(format!("{indent}{} [L{start_line}-L{end_line}]", first_line(node_slice(node, src))));
                return;
            }
            "const_item" | "static_item" if depth == 0 => {
                out.push(format!("{indent}{}", first_line(node_slice(node, src))));
                return;
            }
            "mod_item" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                if let Some(body) = node.child_by_field_name("body") {
                    recurse_children(kind, body, src, depth + 1, out);
                }
                return;
            }
            "impl_item" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                if let Some(body) = node.child_by_field_name("body") {
                    recurse_children(kind, body, src, depth + 1, out);
                }
                return;
            }
            "function_item" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                return;
            }
            _ => {}
        },
        LangKind::Python => match k {
            "class_definition" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                if let Some(body) = node.child_by_field_name("body") {
                    recurse_children(kind, body, src, depth + 1, out);
                }
                return;
            }
            "function_definition" => {
                let sig = header_before_body(node, src);
                out.push(format!("{indent}{sig} [L{start_line}-L{end_line}]"));
                return;
            }
            _ => {}
        },
    }

    recurse_children(kind, node, src, depth, out);
}

#[cfg(feature = "ast")]
fn recurse_children(kind: LangKind, node: Node<'_>, src: &str, depth: usize, out: &mut Vec<String>) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_node(kind, child, src, depth, out);
    }
}

#[cfg(feature = "ast")]
fn node_slice<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    src.get(node.start_byte()..node.end_byte()).unwrap_or("")
}

#[cfg(feature = "ast")]
fn header_before_body(node: Node<'_>, src: &str) -> String {
    if let Some(body) = node.child_by_field_name("body")
        && let Some(slice) = src.get(node.start_byte()..body.start_byte()) {
            let single = slice.split_whitespace().collect::<Vec<_>>().join(" ");
            if !single.is_empty() {
                return single;
            }
        }
    first_line(node_slice(node, src)).to_string()
}

#[cfg(feature = "ast")]
fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim()
}

#[cfg(all(test, feature = "ast"))]
mod tests {
    use super::*;

    #[test]
    fn extracts_gdscript_signatures() {
        let code = "extends CharacterBody3D\nclass_name Player\nsignal jumped\n@export var speed: float = 5.0\nfunc _physics_process(delta: float) -> void:\n\tmove_and_slide()\n";
        let syms = extract_symbols(LangKind::GdScript, code);
        assert!(syms.iter().any(|s| s.contains("extends CharacterBody3D")));
        assert!(syms.iter().any(|s| s.contains("signal jumped")));
        assert!(syms.iter().any(|s| s.contains("func _physics_process(delta: float) -> void:")));
    }

    #[test]
    fn extracts_rust_and_python_signatures() {
        let rs = "pub const VER: u32 = 1;\npub struct Engine { x: i32 }\nimpl Engine {\n    pub fn step(&mut self) -> bool { true }\n}\nmod tests {\n    fn check() {}\n}\n";
        let rs_syms = extract_symbols(LangKind::Rust, rs);
        assert!(rs_syms.iter().any(|s| s.contains("pub struct Engine")));
        assert!(rs_syms.iter().any(|s| s.contains("pub const VER")));
        assert!(rs_syms.iter().any(|s| s.contains("pub fn step(&mut self) -> bool")));
        assert!(rs_syms.iter().any(|s| s.contains("mod tests")));

        let py = "class Rig:\n    def apply(self, name: str) -> None:\n        pass\n";
        let py_syms = extract_symbols(LangKind::Python, py);
        assert!(py_syms.iter().any(|s| s.contains("class Rig:")));
        assert!(py_syms.iter().any(|s| s.contains("def apply(self, name: str) -> None:")));
    }
}

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::context;

#[derive(Debug, Clone)]
pub struct Capabilities {
    pub root: PathBuf,
    pub has_server_bin: bool,
    pub has_model: bool,
    pub capsules: Vec<String>,
    pub ast_languages: Vec<&'static str>,
    pub tools: BTreeMap<String, (PathBuf, bool)>,
}

impl Capabilities {
    pub fn discover(cfg: &Config) -> Self {
        let mut tools = BTreeMap::new();
        for (k, p) in &cfg.tools {
            tools.insert(k.clone(), (p.clone(), p.is_file()));
        }
        Self {
            root: cfg.root.clone(),
            has_server_bin: cfg.server_bin.is_file(),
            has_model: cfg.model_path.is_file(),
            capsules: scan_capsules(&cfg.capsules_dir),
            ast_languages: context::supported_languages(),
            tools,
        }
    }

    pub fn mode_label(&self) -> &'static str {
        if self.capsules.is_empty() && self.tools.is_empty() {
            "free-chat"
        } else {
            "modular"
        }
    }

    pub fn print_report(&self) {
        println!("root:     {}", self.root.display());
        println!("mode:     {}", self.mode_label());
        println!("server:   {}", if self.has_server_bin { "ready" } else { "missing" });
        println!("weights:  {}", if self.has_model { "ready" } else { "missing" });
        println!(
            "ast:      {}",
            if self.ast_languages.is_empty() {
                "disabled".to_string()
            } else {
                self.ast_languages.join(", ")
            }
        );
        if self.capsules.is_empty() {
            println!("capsules: none");
        } else {
            println!("capsules: {}", self.capsules.join(", "));
        }
        if self.tools.is_empty() {
            println!("tools:    none");
        } else {
            for (name, (path, ok)) in &self.tools {
                let status = if *ok { "ready" } else { "missing" };
                println!("tool.{name}: {status} ({})", path.display());
            }
        }
    }
}

fn scan_capsules(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("cap") {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                out.push(name.to_string());
            }
        }
    }
    out.sort();
    out
}

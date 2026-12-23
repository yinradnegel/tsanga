use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::abi::{CoreResult, ThinkingGear};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiCompat {
    Llama,
    OpenAi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    Auto,
    Bwrap,
    Off,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub root: PathBuf,
    pub server_bin: PathBuf,
    pub model_path: PathBuf,
    pub model_name: Option<String>,
    pub api_key: Option<String>,
    pub endpoint: String,
    pub server_args: Vec<String>,
    pub server_log: PathBuf,
    pub traces_dir: PathBuf,
    pub verified_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub capsules_dir: PathBuf,
    pub ignore_dirs: Vec<String>,
    pub api_compat: ApiCompat,
    pub sandbox_mode: SandboxMode,
    pub sandbox_ro_binds: Vec<PathBuf>,
    pub max_traces: usize,
    pub max_repair_attempts: usize,
    pub startup_timeout_secs: u64,
    pub read_timeout_secs: u64,
    pub oracle_timeout_secs: u64,
    pub gpu_layers: u32,
    pub ctx_size: u32,
    pub context_api_bytes: usize,
    pub context_files_bytes: usize,
    pub context_map_bytes: usize,
    pub default_gear: ThinkingGear,
    pub max_tokens_fast: u32,
    pub max_tokens_deep: u32,
    pub temperature_fast: f32,
    pub temperature_deep: f32,
    pub top_p: f32,
    pub min_p: f32,
    pub thinking_param: Option<String>,
    pub system_prompt: String,
    pub tools: BTreeMap<String, PathBuf>,
}

impl Config {
    pub fn load(root: &Path) -> CoreResult<Self> {
        let mut cfg = Self::defaults(root);
        for fname in ["config.conf", "config.local.conf"] {
            let p = root.join(fname);
            if p.is_file() {
                let raw = fs::read_to_string(&p)
                    .map_err(|e| format!("failed to read {}: {e}", p.display()))?;
                cfg.apply_str(&raw)?;
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn defaults(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            server_bin: root.join("plugins/llama-vulkan/llama-server"),
            model_path: root.join("weights/model.gguf"),
            model_name: None,
            api_key: None,
            endpoint: "unix://run/llm.sock".to_string(),
            server_args: vec![
                "--jinja".into(),
                "--no-webui".into(),
                "-fa".into(),
                "on".into(),
            ],
            server_log: root.join("run/llama_server.log"),
            traces_dir: root.join("data/traces"),
            verified_dir: root.join("data/verified"),
            backups_dir: root.join("data/backups"),
            capsules_dir: root.join("capsules"),
            ignore_dirs: ["target", "build", "dist", "node_modules", "__pycache__"].into_iter().map(str::to_string).collect(),
            api_compat: ApiCompat::Llama,
            sandbox_mode: SandboxMode::Auto,
            sandbox_ro_binds: Vec::new(),
            max_traces: 20,
            max_repair_attempts: 3,
            startup_timeout_secs: 60,
            read_timeout_secs: 180,
            oracle_timeout_secs: 15,
            gpu_layers: 99,
            ctx_size: 4096,
            context_api_bytes: 3600,
            context_files_bytes: 4096,
            context_map_bytes: 2400,
            default_gear: ThinkingGear::Fast,
            max_tokens_fast: 1024,
            max_tokens_deep: 2560,
            temperature_fast: 0.7,
            temperature_deep: 0.9,
            top_p: 0.95,
            min_p: 0.0,
            thinking_param: Some("enable_thinking".to_string()),
            system_prompt: "You are a concise, accurate engineering assistant.".to_string(),
            tools: BTreeMap::new(),
        }
    }

    pub fn max_tokens_for(&self, gear: ThinkingGear) -> u32 {
        match gear {
            ThinkingGear::Fast => self.max_tokens_fast,
            ThinkingGear::Deep => self.max_tokens_deep,
        }
    }

    pub fn temperature_for(&self, gear: ThinkingGear) -> f32 {
        match gear {
            ThinkingGear::Fast => self.temperature_fast,
            ThinkingGear::Deep => self.temperature_deep,
        }
    }

    pub fn apply_str(&mut self, text: &str) -> CoreResult<()> {
        let backup = self.clone();
        let res = self.apply_str_inner(text);
        if res.is_err() {
            *self = backup;
        }
        res
    }

    fn apply_str_inner(&mut self, text: &str) -> CoreResult<()> {
        for (idx, line) in text.lines().enumerate() {
            let clean = strip_comment(line).trim();
            if clean.is_empty() {
                continue;
            }
            let Some((k, v)) = clean.split_once('=') else {
                return Err(format!("config line {}: expected key = value", idx + 1));
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "server_bin" => self.server_bin = resolve_executable(&self.root, val),
                "model_path" => self.model_path = resolve_path(&self.root, val),
                "model_name" => {
                    self.model_name = match val {
                        "" | "none" | "off" => None,
                        other => Some(other.to_string()),
                    };
                }
                "api_key" => {
                    self.api_key = match val {
                        "" | "none" | "off" => None,
                        other => Some(other.to_string()),
                    };
                }
                "endpoint" => self.endpoint = val.to_string(),
                "server_args" => {
                    self.server_args = val.split_whitespace().map(str::to_string).collect();
                }
                "server_log" => self.server_log = resolve_path(&self.root, val),
                "traces_dir" => self.traces_dir = resolve_path(&self.root, val),
                "verified_dir" => self.verified_dir = resolve_path(&self.root, val),
                "backups_dir" => self.backups_dir = resolve_path(&self.root, val),
                "capsules_dir" => self.capsules_dir = resolve_path(&self.root, val),
                "ignore_dirs" => {
                    self.ignore_dirs = val.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                }
                "api_compat" => {
                    self.api_compat = match val {
                        "llama" => ApiCompat::Llama,
                        "openai" => ApiCompat::OpenAi,
                        _ => return Err(format!("config line {}: api_compat must be llama or openai", idx + 1)),
                    };
                }
                "sandbox_mode" => {
                    self.sandbox_mode = match val {
                        "auto" => SandboxMode::Auto,
                        "bwrap" => SandboxMode::Bwrap,
                        "off" => SandboxMode::Off,
                        _ => return Err(format!("config line {}: sandbox_mode must be auto, bwrap, or off", idx + 1)),
                    };
                }
                "sandbox_ro_binds" => {
                    self.sandbox_ro_binds = val
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| resolve_path(&self.root, s))
                        .collect();
                }
                "max_traces" => self.max_traces = parse_num(val, key, idx + 1)?,
                "max_repair_attempts" => self.max_repair_attempts = parse_num(val, key, idx + 1)?,
                "startup_timeout_secs" => self.startup_timeout_secs = parse_num(val, key, idx + 1)?,
                "read_timeout_secs" => self.read_timeout_secs = parse_num(val, key, idx + 1)?,
                "oracle_timeout_secs" => self.oracle_timeout_secs = parse_num(val, key, idx + 1)?,
                "gpu_layers" => self.gpu_layers = parse_num(val, key, idx + 1)?,
                "ctx_size" => self.ctx_size = parse_num(val, key, idx + 1)?,
                "context_api_bytes" => self.context_api_bytes = parse_num(val, key, idx + 1)?,
                "context_files_bytes" => self.context_files_bytes = parse_num(val, key, idx + 1)?,
                "context_map_bytes" => self.context_map_bytes = parse_num(val, key, idx + 1)?,
                "max_tokens_fast" => self.max_tokens_fast = parse_num(val, key, idx + 1)?,
                "max_tokens_deep" => self.max_tokens_deep = parse_num(val, key, idx + 1)?,
                "temperature_fast" => self.temperature_fast = parse_num(val, key, idx + 1)?,
                "temperature_deep" => self.temperature_deep = parse_num(val, key, idx + 1)?,
                "top_p" => self.top_p = parse_num(val, key, idx + 1)?,
                "min_p" => self.min_p = parse_num(val, key, idx + 1)?,
                "thinking_param" => {
                    self.thinking_param = match val {
                        "" | "none" | "off" => None,
                        other => Some(other.to_string()),
                    };
                }
                "system_prompt" => self.system_prompt = val.to_string(),
                "default_gear" => {
                    self.default_gear = match val {
                        "fast" => ThinkingGear::Fast,
                        "deep" => ThinkingGear::Deep,
                        _ => return Err(format!("config line {}: default_gear must be fast or deep", idx + 1)),
                    };
                }
                _ if key.starts_with("tool.") => {
                    let tname = key.trim_start_matches("tool.").trim();
                    if tname.is_empty()
                        || !tname
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                    {
                        return Err(format!("config line {}: invalid tool key '{key}'", idx + 1));
                    }
                    if val.is_empty() {
                        self.tools.remove(tname);
                    } else {
                        self.tools.insert(tname.to_string(), resolve_executable(&self.root, val));
                    }
                }
                _ => return Err(format!("config line {}: unknown key '{key}'", idx + 1)),
            }
        }
        self.validate()?;
        Ok(())
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.ctx_size < 256 {
            return Err("config error: ctx_size must be >= 256".into());
        }
        if self.max_tokens_fast == 0 || self.max_tokens_fast >= self.ctx_size {
            return Err("config error: max_tokens_fast must be in 1..ctx_size".into());
        }
        if self.max_tokens_deep == 0 || self.max_tokens_deep >= self.ctx_size {
            return Err("config error: max_tokens_deep must be in 1..ctx_size".into());
        }
        if !(0.0..=2.0).contains(&self.temperature_fast) || !(0.0..=2.0).contains(&self.temperature_deep) {
            return Err("config error: temperature must be in 0.0..=2.0".into());
        }
        if !(0.0..=1.0).contains(&self.top_p) || self.top_p == 0.0 {
            return Err("config error: top_p must be in (0.0..=1.0]".into());
        }
        if !(0.0..=1.0).contains(&self.min_p) {
            return Err("config error: min_p must be in 0.0..=1.0".into());
        }
        if self.context_api_bytes < 256 || self.context_files_bytes < 256 || self.context_map_bytes < 256 {
            return Err("config error: context_*_bytes must be >= 256".into());
        }
        if self.max_repair_attempts == 0 {
            return Err("config error: max_repair_attempts must be >= 1".into());
        }
        if self.startup_timeout_secs == 0 || self.read_timeout_secs == 0 || self.oracle_timeout_secs == 0 {
            return Err("config error: timeouts must be >= 1 second".into());
        }
        Ok(())
    }
}

fn parse_num<T: std::str::FromStr>(val: &str, key: &str, line: usize) -> CoreResult<T> {
    val.parse()
        .map_err(|_| format!("config line {line}: invalid numeric value for {key}"))
}

fn strip_comment(line: &str) -> &str {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return "";
    }
    let bytes = line.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && bytes[i - 1].is_ascii_whitespace() {
            return &line[..i];
        }
    }
    line
}

pub fn resolve_path(root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

pub fn resolve_executable(root: &Path, raw: &str) -> PathBuf {
    if !raw.contains('/') && !raw.contains('\\') {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(raw);
                if candidate.is_file() {
                    return candidate;
                }
                #[cfg(windows)]
                {
                    let exe = dir.join(format!("{raw}.exe"));
                    if exe.is_file() {
                        return exe;
                    }
                }
            }
        }
    }
    resolve_path(root, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_generic_tools_and_local_override() {
        let dir = std::env::temp_dir().join(format!("tsanga_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.conf"), "ctx_size = 4096\ntool.shell = sh\n").unwrap();
        fs::write(dir.join("config.local.conf"), "max_tokens_fast = 768\n").unwrap();
        let cfg = Config::load(&dir).unwrap();
        assert_eq!(cfg.ctx_size, 4096);
        assert_eq!(cfg.max_tokens_fast, 768);
        assert!(cfg.tools.get("shell").is_some_and(|p| p.is_file()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_bounds_and_tool_keys() {
        let mut cfg = Config::defaults(Path::new("/tmp/t"));
        assert!(cfg.apply_str("ctx_size = 0").is_err());
        assert!(cfg.apply_str("tool.bad/name = sh").is_err());
        assert!(cfg.apply_str("sandbox_mode = invalid").is_err());
        cfg.apply_str("sandbox_mode = bwrap").unwrap();
        assert_eq!(cfg.sandbox_mode, SandboxMode::Bwrap);
        cfg.apply_str("model_name = qwen3:4b\napi_key = tok123").unwrap();
        assert_eq!(cfg.model_name.as_deref(), Some("qwen3:4b"));
        assert_eq!(cfg.api_key.as_deref(), Some("tok123"));
        cfg.apply_str("model_name = none\napi_key = off").unwrap();
        assert!(cfg.model_name.is_none());
        assert!(cfg.api_key.is_none());
        cfg.apply_str("sandbox_ro_binds = /opt/sdk, vendor/lib").unwrap();
        assert_eq!(cfg.sandbox_ro_binds.len(), 2);
    }
}

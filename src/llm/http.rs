use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{ApiCompat, Config};
use crate::llm::{LlmClient, sse};
use crate::sandbox::{self, LocalEndpoint, LocalStream, WorkerGuard};
use crate::types::{BrainRequest, BrainResponse, CoreResult, ThinkingGear};

pub struct LlamaHttpBackend {
    backend_name: String,
    endpoint: LocalEndpoint,
    read_timeout_secs: u64,
    api_compat: ApiCompat,
    model_name: Option<String>,
    api_key: Option<String>,
    pooled: Mutex<Option<LocalStream>>,
    _guard: Option<WorkerGuard>,
}

impl LlamaHttpBackend {
    pub fn connect_or_start(cfg: &Config, cancel: &AtomicBool) -> CoreResult<Self> {
        let backend_name = cfg
            .server_bin
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("llama-http")
            .to_string();
        let endpoint = LocalEndpoint::resolve(&cfg.root, &cfg.endpoint)?;
        if check_health(&endpoint, cfg.api_compat, cfg.api_key.as_deref()) {
            return Ok(Self {
                backend_name,
                endpoint,
                read_timeout_secs: cfg.read_timeout_secs,
                api_compat: cfg.api_compat,
                model_name: cfg.model_name.clone(),
                api_key: cfg.api_key.clone(),
                pooled: Mutex::new(None),
                _guard: None,
            });
        }

        if !cfg.server_bin.is_file() {
            return Err(format!("server binary not found: {}", cfg.server_bin.display()));
        }
        if !cfg.model_path.is_file() {
            return Err(format!("model file not found: {}", cfg.model_path.display()));
        }

        sandbox::remove_stale_endpoint(&endpoint);
        let mut args = vec![
            "-m".into(),
            cfg.model_path.display().to_string(),
            "-ngl".into(),
            cfg.gpu_layers.to_string(),
            "-c".into(),
            cfg.ctx_size.to_string(),
        ];
        args.extend(endpoint.server_args());
        args.extend(cfg.server_args.iter().cloned());

        let mut guard = WorkerGuard::spawn(&cfg.server_bin, &args, &cfg.server_log, endpoint.clone())?;
        let max_polls = (cfg.startup_timeout_secs * 1000) / 50;
        for _ in 0..max_polls.max(1) {
            if cancel.load(Ordering::Relaxed) {
                return Err("startup cancelled".into());
            }
            if let Some(code) = guard.try_exited() {
                let tail = read_log_tail(&cfg.server_log);
                return Err(format!("server exited during startup (code {code}):\n{tail}"));
            }
            if check_health(&endpoint, cfg.api_compat, cfg.api_key.as_deref()) {
                return Ok(Self {
                    backend_name,
                    endpoint,
                    read_timeout_secs: cfg.read_timeout_secs,
                    api_compat: cfg.api_compat,
                    model_name: cfg.model_name.clone(),
                    api_key: cfg.api_key.clone(),
                    pooled: Mutex::new(None),
                    _guard: Some(guard),
                });
            }
            thread::sleep(Duration::from_millis(50));
        }

        let tail = read_log_tail(&cfg.server_log);
        Err(format!("timed out waiting for server at {}\n{tail}", endpoint.display_label()))
    }

    fn send_and_decode(
        &self,
        stream: &mut LocalStream,
        payload: &str,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str, bool),
    ) -> CoreResult<(BrainResponse, bool)> {
        let auth_hdr = match &self.api_key {
            Some(k) => format!("Authorization: Bearer {k}\r\n"),
            None => String::new(),
        };
        let headers = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth_hdr}Connection: keep-alive\r\n\r\n",
            self.endpoint.host_header(),
            payload.len()
        );
        stream
            .write_all(headers.as_bytes())
            .map_err(|e| format!("socket write error: {e}"))?;
        stream
            .write_all(payload.as_bytes())
            .map_err(|e| format!("socket write error: {e}"))?;
        stream.flush().map_err(|e| format!("socket flush error: {e}"))?;

        sse::decode_http_sse_keepalive(
            stream,
            cancel,
            Duration::from_secs(self.read_timeout_secs),
            on_chunk,
        )
    }
}

impl LlmClient for LlamaHttpBackend {
    fn name(&self) -> &str {
        &self.backend_name
    }

    fn is_healthy(&self) -> bool {
        check_health(&self.endpoint, self.api_compat, self.api_key.as_deref())
    }

    fn complete(
        &self,
        req: &BrainRequest,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str, bool),
    ) -> CoreResult<BrainResponse> {
        let body = build_request_json(req, self.api_compat, self.model_name.as_deref());
        let payload = serde_json::to_string(&body)
            .map_err(|e| format!("request serialization failed: {e}"))?;

        let pooled = self.pooled.lock().ok().and_then(|mut g| g.take());
        let was_pooled = pooled.is_some();
        let mut stream = match pooled {
            Some(s) => s,
            None => sandbox::connect_local(&self.endpoint, 250)?,
        };

        let t0 = Instant::now();
        let (mut resp, can_reuse) = match self.send_and_decode(&mut stream, &payload, cancel, on_chunk) {
            Ok(pair) => pair,
            Err(err) if was_pooled && is_retryable_keepalive_err(&err) => {
                stream = sandbox::connect_local(&self.endpoint, 250)?;
                self.send_and_decode(&mut stream, &payload, cancel, on_chunk)?
            }
            Err(err) => return Err(err),
        };
        if can_reuse
            && let Ok(mut g) = self.pooled.lock() {
                *g = Some(stream);
            }
        if resp.stats.predicted_per_sec == 0.0 && resp.stats.predicted_n > 0 {
            let secs = t0.elapsed().as_secs_f64();
            if secs >= 0.001 {
                resp.stats.predicted_per_sec = (resp.stats.predicted_n as f64) / secs;
            }
        }
        Ok(resp)
    }
}

fn is_retryable_keepalive_err(err: &str) -> bool {
    err.starts_with("socket write error:")
        || err.starts_with("socket flush error:")
        || err == "unexpected EOF while reading HTTP headers"
}

fn build_request_json(req: &BrainRequest, compat: ApiCompat, model_name: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({
        "messages": req.messages.iter().map(|m| {
            serde_json::json!({
                "role": m.role.as_str(),
                "content": m.content,
            })
        }).collect::<Vec<_>>(),
        "max_tokens": req.max_tokens,
        "temperature": req.temperature,
        "top_p": req.top_p,
        "stream": true
    });

    if let Some(obj) = body.as_object_mut() {
        if let Some(m) = model_name {
            obj.insert("model".to_string(), serde_json::Value::String(m.to_string()));
        }
        if let Some(seed) = req.seed {
            obj.insert("seed".to_string(), serde_json::json!(seed));
        }
        if matches!(compat, ApiCompat::Llama) {
            obj.insert("min_p".to_string(), serde_json::json!(req.min_p));
            obj.insert("stream_options".to_string(), serde_json::json!({ "include_usage": true }));
            let allow_thinking = matches!(req.gear, ThinkingGear::Deep) && req.grammar.is_none() && req.json_schema.is_none();
            if let Some(param) = &req.thinking_param {
                obj.insert(
                    "chat_template_kwargs".to_string(),
                    serde_json::json!({ param: allow_thinking }),
                );
            }
        }
        if let Some(grammar) = &req.grammar {
            if matches!(compat, ApiCompat::Llama) {
                obj.insert("grammar".to_string(), serde_json::Value::String(grammar.clone()));
            } else {
                obj.insert("response_format".to_string(), serde_json::json!({ "type": "json_object" }));
            }
        } else if let Some(schema) = &req.json_schema {
            obj.insert(
                "response_format".to_string(),
                serde_json::json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": "tsanga_output",
                        "strict": true,
                        "schema": schema
                    }
                }),
            );
        }
    }
    body
}

fn check_health(endpoint: &LocalEndpoint, compat: ApiCompat, api_key: Option<&str>) -> bool {
    if probe_http_200(endpoint, "/health", api_key) {
        return true;
    }
    if matches!(compat, ApiCompat::OpenAi) {
        return probe_http_200(endpoint, "/v1/models", api_key) || probe_http_200(endpoint, "/", api_key);
    }
    false
}

fn probe_http_200(endpoint: &LocalEndpoint, path: &str, api_key: Option<&str>) -> bool {
    let Ok(mut stream) = sandbox::connect_local(endpoint, 250) else {
        return false;
    };
    let auth_hdr = match api_key {
        Some(k) => format!("Authorization: Bearer {k}\r\n"),
        None => String::new(),
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\n{auth_hdr}Connection: close\r\n\r\n",
        endpoint.host_header()
    );
    if stream.write_all(req.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut acc = Vec::with_capacity(256);
    let mut buf = [0u8; 256];
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        if Instant::now() >= deadline {
            return false;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                acc.extend_from_slice(&buf[..n]);
                if acc.contains(&b'\n') || acc.len() >= 1024 {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return false,
        }
    }
    let first_line = acc.split(|&b| b == b'\n').next().unwrap_or(&[]);
    String::from_utf8_lossy(first_line).split_whitespace().nth(1) == Some("200")
}

fn read_log_tail(path: &std::path::Path) -> String {
    let Ok(txt) = fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = txt.lines().collect();
    let start = lines.len().saturating_sub(15);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_compat_omits_llama_specific_fields() {
        let req = BrainRequest {
            messages: Vec::new(),
            gear: ThinkingGear::Fast,
            max_tokens: 64,
            temperature: 0.7,
            top_p: 0.95,
            min_p: 0.0,
            thinking_param: Some("enable_thinking".into()),
            grammar: None,
            json_schema: None,
            seed: None,
        };
        let v = build_request_json(&req, ApiCompat::OpenAi, None);
        assert!(v.get("min_p").is_none());
        assert!(v.get("stream_options").is_none());
        assert!(v.get("chat_template_kwargs").is_none());
        assert!(v.get("model").is_none());
        assert!(v.get("seed").is_none());

        let mut req_g = req;
        req_g.grammar = Some("start: json_str".into());
        req_g.seed = Some(42);
        let vg = build_request_json(&req_g, ApiCompat::OpenAi, Some("qwen3:4b"));
        assert!(vg.get("grammar").is_none());
        assert_eq!(vg["response_format"]["type"], "json_object");
        assert_eq!(vg["model"], "qwen3:4b");
        assert_eq!(vg["seed"], 42);

        let mut req_s = req_g;
        req_s.grammar = None;
        req_s.json_schema = Some(serde_json::json!({"type": "object", "properties": {"ok": {"type": "boolean"}}}));
        let vs = build_request_json(&req_s, ApiCompat::Llama, None);
        assert_eq!(vs["response_format"]["type"], "json_schema");
        assert_eq!(vs["response_format"]["json_schema"]["strict"], true);
    }
}

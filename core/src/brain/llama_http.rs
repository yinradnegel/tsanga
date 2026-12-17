use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::abi::{BrainRequest, BrainResponse, CoreResult, ThinkingGear};
use crate::config::{ApiCompat, Config};
use crate::platform::{self, LocalEndpoint, WorkerGuard};

const MAX_ACC_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
struct JsonChatResponse {
    #[serde(default)]
    choices: Vec<JsonChoice>,
    timings: Option<SseTimings>,
    error: Option<SseError>,
}

#[derive(Deserialize)]
struct JsonChoice {
    message: Option<SseDelta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct SseChunk {
    #[serde(default)]
    choices: Vec<SseChoice>,
    timings: Option<SseTimings>,
    error: Option<SseError>,
}

#[derive(Deserialize)]
struct SseError {
    message: Option<String>,
}

#[derive(Deserialize)]
struct SseChoice {
    delta: Option<SseDelta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct SseDelta {
    content: Option<String>,
    reasoning_content: Option<String>,
}

#[derive(Deserialize)]
struct SseTimings {
    cache_n: Option<u32>,
    prompt_n: Option<u32>,
    prompt_ms: Option<f64>,
    predicted_n: Option<u32>,
    predicted_per_second: Option<f64>,
}

pub struct LlamaHttpBackend {
    backend_name: String,
    endpoint: LocalEndpoint,
    read_timeout_secs: u64,
    api_compat: ApiCompat,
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
        if check_health(&endpoint) {
            return Ok(Self {
                backend_name,
                endpoint,
                read_timeout_secs: cfg.read_timeout_secs,
                api_compat: cfg.api_compat,
                _guard: None,
            });
        }

        if !cfg.server_bin.is_file() {
            return Err(format!("server binary not found: {}", cfg.server_bin.display()));
        }
        if !cfg.model_path.is_file() {
            return Err(format!("model file not found: {}", cfg.model_path.display()));
        }

        platform::remove_stale_endpoint(&endpoint);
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
        let max_polls = (cfg.startup_timeout_secs * 1000) / 250;
        for _ in 0..max_polls.max(1) {
            if cancel.load(Ordering::Relaxed) {
                return Err("startup cancelled".into());
            }
            if let Some(code) = guard.try_exited() {
                let tail = read_log_tail(&cfg.server_log);
                return Err(format!("server exited during startup (code {code}):\n{tail}"));
            }
            if check_health(&endpoint) {
                return Ok(Self {
                    backend_name,
                    endpoint,
                    read_timeout_secs: cfg.read_timeout_secs,
                    api_compat: cfg.api_compat,
                    _guard: Some(guard),
                });
            }
            thread::sleep(Duration::from_millis(250));
        }

        let tail = read_log_tail(&cfg.server_log);
        Err(format!("timed out waiting for server at {}\n{tail}", endpoint.display_label()))
    }

    pub fn name(&self) -> &str {
        &self.backend_name
    }

    pub fn is_healthy(&self) -> bool {
        check_health(&self.endpoint)
    }

    pub fn complete(
        &self,
        req: &BrainRequest,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str, bool),
    ) -> CoreResult<BrainResponse> {
        let body = build_request_json(req, self.api_compat);

        let payload = serde_json::to_string(&body)
            .map_err(|e| format!("request serialization failed: {e}"))?;
        let mut stream = platform::connect_local(&self.endpoint, 250)?;
        let headers = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        stream
            .write_all(headers.as_bytes())
            .map_err(|e| format!("socket write error: {e}"))?;
        stream
            .write_all(payload.as_bytes())
            .map_err(|e| format!("socket write error: {e}"))?;
        stream.flush().map_err(|e| format!("socket flush error: {e}"))?;

        decode_http_sse(
            &mut stream,
            cancel,
            Duration::from_secs(self.read_timeout_secs),
            on_chunk,
        )
    }
}

fn build_request_json(req: &BrainRequest, compat: ApiCompat) -> serde_json::Value {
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

fn check_health(endpoint: &LocalEndpoint) -> bool {
    let Ok(mut stream) = platform::connect_local(endpoint, 250) else {
        return false;
    };
    let req = b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    if stream.write_all(req).is_err() || stream.flush().is_err() {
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

fn fill_acc<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> CoreResult<usize> {
    if acc.len() >= MAX_ACC_BYTES {
        return Err("HTTP response exceeded 16 MiB limit".into());
    }
    let mut tmp = [0u8; 4096];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("generation cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("read timeout".into());
        }
        match reader.read(&mut tmp) {
            Ok(n) => {
                if n > 0 {
                    acc.extend_from_slice(&tmp[..n]);
                }
                return Ok(n);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(format!("stream read error: {e}")),
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len() {
        if buf[i..].starts_with(b"\r\n\r\n") {
            return Some((i, i + 4));
        }
        if buf[i..].starts_with(b"\n\n") {
            return Some((i, i + 2));
        }
    }
    None
}

pub fn decode_http_sse<R: Read>(
    reader: &mut R,
    cancel: &AtomicBool,
    timeout: Duration,
    on_chunk: &mut dyn FnMut(&str, bool),
) -> CoreResult<BrainResponse> {
    let deadline = Instant::now() + timeout;
    let mut acc: Vec<u8> = Vec::with_capacity(8192);

    let (hdr_end, body_start) = loop {
        if let Some(pos) = find_header_end(&acc) {
            break pos;
        }
        if fill_acc(reader, &mut acc, cancel, deadline)? == 0 {
            return Err("unexpected EOF while reading HTTP headers".into());
        }
    };

    let header_str = String::from_utf8_lossy(&acc[..hdr_end]);
    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or("").trim().to_string();
    let mut is_chunked = false;
    let mut is_json = false;
    let mut content_len: Option<usize> = None;
    for l in lines {
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            is_chunked = true;
        } else if lower.starts_with("content-type:") && lower.contains("application/json") {
            is_json = true;
        } else if let Some(val) = lower.strip_prefix("content-length:") {
            content_len = val.trim().parse().ok();
        }
    }
    acc.drain(..body_start);

    if status_line.split_whitespace().nth(1) != Some("200") {
        loop {
            if let Some(expected) = content_len {
                if acc.len() >= expected {
                    break;
                }
            }
            if fill_acc(reader, &mut acc, cancel, deadline)? == 0 {
                break;
            }
        }
        let err_body = String::from_utf8_lossy(&acc);
        return Err(format!("server HTTP error ({status_line}): {}", err_body.trim()));
    }

    let mut resp = BrainResponse::default();
    if is_json && !is_chunked {
        loop {
            if let Some(expected) = content_len {
                if acc.len() >= expected {
                    break;
                }
            }
            if fill_acc(reader, &mut acc, cancel, deadline)? == 0 {
                break;
            }
        }
        return parse_json_body(&acc, on_chunk);
    }

    let mut sse_acc: Vec<u8> = Vec::with_capacity(4096);

    if is_chunked {
        loop {
            let nl = loop {
                if let Some(pos) = acc.iter().position(|&b| b == b'\n') {
                    break pos;
                }
                if fill_acc(reader, &mut acc, cancel, deadline)? == 0 {
                    break acc.len();
                }
            };
            if nl == 0 && acc.is_empty() {
                break;
            }
            let size_line = String::from_utf8_lossy(&acc[..nl]).trim().to_string();
            let drain_to = if nl < acc.len() { nl + 1 } else { acc.len() };
            acc.drain(..drain_to);

            let hex = size_line.split(';').next().unwrap_or("").trim();
            if hex.is_empty() {
                continue;
            }
            let chunk_len = usize::from_str_radix(hex, 16)
                .map_err(|e| format!("invalid chunk size '{hex}': {e}"))?;
            if chunk_len == 0 {
                break;
            }

            while acc.len() < chunk_len {
                if fill_acc(reader, &mut acc, cancel, deadline)? == 0 {
                    return Err("incomplete HTTP chunk".into());
                }
            }
            sse_acc.extend_from_slice(&acc[..chunk_len]);
            acc.drain(..chunk_len);
            if !is_json {
                drain_sse_lines(&mut sse_acc, &mut resp, on_chunk)?;
            }

            if acc.is_empty() {
                let _ = fill_acc(reader, &mut acc, cancel, deadline)?;
            }
            if acc.starts_with(b"\r\n") {
                acc.drain(..2);
            } else if acc.starts_with(b"\n") {
                acc.drain(..1);
            }
        }
    } else {
        let mut total_body_bytes = 0usize;
        loop {
            if !acc.is_empty() {
                total_body_bytes += acc.len();
                sse_acc.extend_from_slice(&acc);
                acc.clear();
                drain_sse_lines(&mut sse_acc, &mut resp, on_chunk)?;
            }
            if let Some(expected) = content_len {
                if total_body_bytes >= expected {
                    break;
                }
            }
            if fill_acc(reader, &mut acc, cancel, deadline)? == 0 {
                break;
            }
        }
    }

    if is_json {
        return parse_json_body(&sse_acc, on_chunk);
    }
    if !sse_acc.is_empty() {
        sse_acc.push(b'\n');
        drain_sse_lines(&mut sse_acc, &mut resp, on_chunk)?;
    }

    Ok(resp)
}

fn parse_json_body(raw: &[u8], on_chunk: &mut dyn FnMut(&str, bool)) -> CoreResult<BrainResponse> {
    let mut resp = BrainResponse::default();
    let body_str = String::from_utf8_lossy(raw);
    let parsed: JsonChatResponse = serde_json::from_str(&body_str)
        .map_err(|e| format!("malformed JSON response: {e}"))?;
    if let Some(err) = parsed.error {
        return Err(format!("server error: {}", err.message.unwrap_or_else(|| "unknown".into())));
    }
    if let Some(choice) = parsed.choices.into_iter().next() {
        resp.finish_reason = choice.finish_reason;
        if let Some(msg) = choice.message {
            if let Some(r) = msg.reasoning_content {
                if !r.is_empty() {
                    resp.reasoning = r.clone();
                    on_chunk(&r, true);
                }
            }
            if let Some(c) = msg.content {
                if !c.is_empty() {
                    resp.content = c.clone();
                    on_chunk(&c, false);
                }
            }
        }
    }
    if let Some(t) = parsed.timings {
        resp.stats.cache_n = t.cache_n.unwrap_or(0);
        resp.stats.prompt_n = t.prompt_n.unwrap_or(0);
        resp.stats.prompt_ms = t.prompt_ms.unwrap_or(0.0);
        resp.stats.predicted_n = t.predicted_n.unwrap_or(0);
        resp.stats.predicted_per_sec = t.predicted_per_second.unwrap_or(0.0);
    }
    Ok(resp)
}

fn drain_sse_lines(
    acc: &mut Vec<u8>,
    resp: &mut BrainResponse,
    on_chunk: &mut dyn FnMut(&str, bool),
) -> CoreResult<()> {
    let mut cursor = 0;
    while let Some(rel_pos) = acc[cursor..].iter().position(|&b| b == b'\n') {
        let end = cursor + rel_pos;
        let line = String::from_utf8_lossy(&acc[cursor..end]);
        cursor = end + 1;

        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let data = rest.trim_start();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }

        let chunk: SseChunk = serde_json::from_str(data)
            .map_err(|e| format!("malformed SSE JSON '{data}': {e}"))?;

        if let Some(err) = chunk.error {
            let msg = err.message.unwrap_or_else(|| "unknown server error".into());
            return Err(format!("server error: {msg}"));
        }

        if let Some(choice) = chunk.choices.into_iter().next() {
            if let Some(fr) = choice.finish_reason {
                resp.finish_reason = Some(fr);
            }
            if let Some(delta) = choice.delta {
                if let Some(r) = delta.reasoning_content {
                    if !r.is_empty() {
                        resp.reasoning.push_str(&r);
                        on_chunk(&r, true);
                    }
                }
                if let Some(c) = delta.content {
                    if !c.is_empty() {
                        resp.content.push_str(&c);
                        on_chunk(&c, false);
                    }
                }
            }
        }

        if let Some(t) = chunk.timings {
            resp.stats.cache_n = t.cache_n.unwrap_or(0);
            resp.stats.prompt_n = t.prompt_n.unwrap_or(0);
            resp.stats.prompt_ms = t.prompt_ms.unwrap_or(0.0);
            resp.stats.predicted_n = t.predicted_n.unwrap_or(0);
            resp.stats.predicted_per_sec = t.predicted_per_second.unwrap_or(0.0);
        }
    }
    if cursor > 0 {
        acc.drain(..cursor);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OneByteReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl<'a> Read for OneByteReader<'a> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.data[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }

    fn make_chunk(s: &str) -> Vec<u8> {
        format!("{:x}\r\n{s}\r\n", s.len()).into_bytes()
    }

    #[test]
    fn decodes_one_byte_at_a_time_chunked_sse() {
        let mut wire = Vec::new();
        wire.extend_from_slice(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        wire.extend_from_slice(&make_chunk(
            "data:{\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
        ));
        let part1 = "data: {\"choices\":[{\"delta\":{\"conte";
        let part2 = "nt\":\"OK\"}}],\"timings\":{\"cache_n\":80,\"prompt_n\":12,\"prompt_ms\":45.5,\"predicted_n\":3,\"predicted_per_second\":75.2}}\n\n";
        wire.extend_from_slice(&make_chunk(part1));
        wire.extend_from_slice(&make_chunk(part2));
        wire.extend_from_slice(&make_chunk("data: [DONE]\n\n"));
        wire.extend_from_slice(b"0\r\n\r\n");

        let mut reader = OneByteReader { data: &wire, pos: 0 };
        let cancel = AtomicBool::new(false);
        let mut streamed = Vec::new();
        let resp = decode_http_sse(&mut reader, &cancel, Duration::from_secs(5), &mut |txt, is_reason| {
            streamed.push((txt.to_string(), is_reason));
        })
        .unwrap();

        assert_eq!(resp.reasoning, "plan");
        assert_eq!(resp.content, "OK");
        assert_eq!(resp.stats.cache_n, 80);
        assert_eq!(resp.stats.prompt_n, 12);
        assert_eq!(resp.stats.predicted_n, 3);
        assert!((resp.stats.predicted_per_sec - 75.2).abs() < 0.01);
        assert_eq!(
            streamed,
            vec![("plan".to_string(), true), ("OK".to_string(), false)]
        );
    }

    #[test]
    fn aborts_immediately_when_cancelled() {
        let mut reader = OneByteReader {
            data: b"HTTP/1.1 200 OK\r\n\r\n",
            pos: 0,
        };
        let cancel = AtomicBool::new(true);
        let err = decode_http_sse(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {})
            .unwrap_err();
        assert_eq!(err, "generation cancelled");
    }

    #[test]
    fn surfaces_in_stream_server_error() {
        let wire = b"HTTP/1.1 200 OK\r\nContent-Length: 43\r\n\r\ndata: {\"error\":{\"message\":\"ctx overflow\"}}\n\n";
        let mut reader = OneByteReader { data: wire, pos: 0 };
        let cancel = AtomicBool::new(false);
        let err = decode_http_sse(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {})
            .unwrap_err();
        assert_eq!(err, "server error: ctx overflow");
    }

    #[test]
    fn captures_finish_reason_length_with_content_length() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"cut\"},\"finish_reason\":\"length\"}]}\n\n";
        let wire = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let mut reader = OneByteReader { data: wire.as_bytes(), pos: 0 };
        let cancel = AtomicBool::new(false);
        let resp = decode_http_sse(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {}).unwrap();
        assert_eq!(resp.content, "cut");
        assert_eq!(resp.finish_reason.as_deref(), Some("length"));
    }

    #[test]
    fn decodes_non_streaming_json_with_strict_status_200() {
        let body = r#"{"choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]}"#;
        let wire = format!("HTTP/1.1 200\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let mut reader = OneByteReader { data: wire.as_bytes(), pos: 0 };
        let cancel = AtomicBool::new(false);
        let resp = decode_http_sse(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {}).unwrap();
        assert_eq!(resp.content, "OK");
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
    }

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
        };
        let v = build_request_json(&req, ApiCompat::OpenAi);
        assert!(v.get("min_p").is_none());
        assert!(v.get("stream_options").is_none());
        assert!(v.get("chat_template_kwargs").is_none());

        let mut req_g = req;
        req_g.grammar = Some("start: json_str".into());
        let vg = build_request_json(&req_g, ApiCompat::OpenAi);
        assert!(vg.get("grammar").is_none());
        assert_eq!(vg["response_format"]["type"], "json_object");

        let mut req_s = req_g;
        req_s.grammar = None;
        req_s.json_schema = Some(serde_json::json!({"type": "object", "properties": {"ok": {"type": "boolean"}}}));
        let vs = build_request_json(&req_s, ApiCompat::Llama);
        assert_eq!(vs["response_format"]["type"], "json_schema");
        assert_eq!(vs["response_format"]["json_schema"]["strict"], true);
    }
}

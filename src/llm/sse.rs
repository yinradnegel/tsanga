use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::types::{BrainResponse, BrainStats, CoreResult};

const MAX_ACC_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
struct JsonChatResponse {
    #[serde(default)]
    choices: Vec<JsonChoice>,
    timings: Option<SseTimings>,
    usage: Option<OpenAiUsage>,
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
    usage: Option<OpenAiUsage>,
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
    #[serde(alias = "reasoning")]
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

#[derive(Deserialize)]
struct OpenAiUsage {
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    prompt_tokens_details: Option<OpenAiPromptDetails>,
}

#[derive(Deserialize)]
struct OpenAiPromptDetails {
    cached_tokens: Option<u32>,
}

struct HeaderMeta {
    status_line: String,
    is_chunked: bool,
    is_json: bool,
    content_len: Option<usize>,
    conn_close: bool,
}

struct DecodeSink<'a> {
    sse_acc: &'a mut Vec<u8>,
    resp: &'a mut BrainResponse,
    deadline: Instant,
    cancel: &'a AtomicBool,
    on_chunk: &'a mut dyn FnMut(&str, bool),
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

fn read_headers<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> CoreResult<HeaderMeta> {
    let (hdr_end, body_start) = loop {
        if let Some(pos) = find_header_end(acc) {
            break pos;
        }
        if fill_acc(reader, acc, cancel, deadline)? == 0 {
            return Err("unexpected EOF while reading HTTP headers".into());
        }
    };
    let header_str = String::from_utf8_lossy(&acc[..hdr_end]);
    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or("").trim().to_string();
    let mut is_chunked = false;
    let mut is_json = false;
    let mut content_len = None;
    let mut conn_close = !status_line.starts_with("HTTP/1.1");
    for l in lines {
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            is_chunked = true;
        } else if lower.starts_with("content-type:") && lower.contains("application/json") {
            is_json = true;
        } else if let Some(val) = lower.strip_prefix("content-length:") {
            content_len = val.trim().parse().ok();
        } else if lower.starts_with("connection:") {
            if lower.contains("close") {
                conn_close = true;
            } else if lower.contains("keep-alive") {
                conn_close = false;
            }
        }
    }
    acc.drain(..body_start);
    Ok(HeaderMeta {
        status_line,
        is_chunked,
        is_json,
        content_len,
        conn_close,
    })
}

fn read_line_acc<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> CoreResult<Option<String>> {
    loop {
        if let Some(pos) = acc.iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&acc[..pos]).trim().to_string();
            acc.drain(..=pos);
            return Ok(Some(line));
        }
        if fill_acc(reader, acc, cancel, deadline)? == 0 {
            if acc.is_empty() {
                return Ok(None);
            }
            let line = String::from_utf8_lossy(acc).trim().to_string();
            acc.clear();
            return Ok(Some(line));
        }
    }
}

pub fn decode_http_sse<R: Read>(
    reader: &mut R,
    cancel: &AtomicBool,
    timeout: Duration,
    on_chunk: &mut dyn FnMut(&str, bool),
) -> CoreResult<BrainResponse> {
    let (resp, _) = decode_http_sse_keepalive(reader, cancel, timeout, on_chunk)?;
    Ok(resp)
}

pub fn decode_http_sse_keepalive<R: Read>(
    reader: &mut R,
    cancel: &AtomicBool,
    timeout: Duration,
    on_chunk: &mut dyn FnMut(&str, bool),
) -> CoreResult<(BrainResponse, bool)> {
    let deadline = Instant::now() + timeout;
    let mut acc: Vec<u8> = Vec::with_capacity(8192);
    let meta = read_headers(reader, &mut acc, cancel, deadline)?;

    if meta.status_line.split_whitespace().nth(1) != Some("200") {
        read_error_body(reader, &mut acc, meta.content_len, cancel, deadline)?;
        let err_body = String::from_utf8_lossy(&acc);
        return Err(format!("server HTTP error ({}): {}", meta.status_line, err_body.trim()));
    }

    if meta.is_json && !meta.is_chunked {
        return decode_json_response(reader, &mut acc, &meta, cancel, deadline, on_chunk);
    }

    let mut resp = BrainResponse::default();
    let mut sse_acc: Vec<u8> = Vec::with_capacity(4096);
    let can_reuse = {
        let mut sink = DecodeSink {
            sse_acc: &mut sse_acc,
            resp: &mut resp,
            deadline,
            cancel,
            on_chunk,
        };
        if meta.is_chunked {
            decode_chunked_body(reader, &mut acc, &meta, &mut sink)?
        } else {
            decode_len_or_eof_sse(reader, &mut acc, &meta, &mut sink)?
        }
    };

    if meta.is_json {
        let parsed = parse_json_body(&sse_acc, on_chunk)?;
        return Ok((parsed, can_reuse));
    }
    if !sse_acc.is_empty() {
        sse_acc.push(b'\n');
        drain_sse_lines(&mut sse_acc, &mut resp, on_chunk)?;
    }
    Ok((resp, can_reuse))
}

fn read_error_body<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    content_len: Option<usize>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> CoreResult<()> {
    loop {
        if let Some(expected) = content_len
            && acc.len() >= expected {
                break;
            }
        if fill_acc(reader, acc, cancel, deadline)? == 0 {
            break;
        }
    }
    Ok(())
}

fn decode_json_response<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    meta: &HeaderMeta,
    cancel: &AtomicBool,
    deadline: Instant,
    on_chunk: &mut dyn FnMut(&str, bool),
) -> CoreResult<(BrainResponse, bool)> {
    if let Some(expected) = meta.content_len {
        while acc.len() < expected {
            if fill_acc(reader, acc, cancel, deadline)? == 0 {
                return Err("incomplete HTTP JSON body".into());
            }
        }
        let resp = parse_json_body(&acc[..expected], on_chunk)?;
        acc.drain(..expected);
        return Ok((resp, !meta.conn_close && acc.is_empty()));
    }
    while fill_acc(reader, acc, cancel, deadline)? > 0 {}
    let resp = parse_json_body(acc, on_chunk)?;
    Ok((resp, false))
}

fn decode_chunked_body<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    meta: &HeaderMeta,
    sink: &mut DecodeSink<'_>,
) -> CoreResult<bool> {
    let mut saw_end_trailer = false;
    while let Some(size_line) = read_line_acc(reader, acc, sink.cancel, sink.deadline)? {
        let hex = size_line.split(';').next().unwrap_or("").trim();
        if hex.is_empty() {
            continue;
        }
        let chunk_len = usize::from_str_radix(hex, 16)
            .map_err(|e| format!("invalid chunk size '{hex}': {e}"))?;
        if chunk_len == 0 {
            while let Some(trailer) = read_line_acc(reader, acc, sink.cancel, sink.deadline)? {
                if trailer.is_empty() {
                    saw_end_trailer = true;
                    break;
                }
            }
            break;
        }
        while acc.len() < chunk_len {
            if fill_acc(reader, acc, sink.cancel, sink.deadline)? == 0 {
                return Err("incomplete HTTP chunk".into());
            }
        }
        sink.sse_acc.extend_from_slice(&acc[..chunk_len]);
        acc.drain(..chunk_len);
        if !meta.is_json {
            drain_sse_lines(sink.sse_acc, sink.resp, sink.on_chunk)?;
        }
        while !acc.contains(&b'\n') {
            if fill_acc(reader, acc, sink.cancel, sink.deadline)? == 0 {
                break;
            }
        }
        if acc.starts_with(b"\r\n") {
            acc.drain(..2);
        } else if acc.starts_with(b"\n") {
            acc.drain(..1);
        }
    }
    Ok(!meta.conn_close && saw_end_trailer && acc.is_empty())
}

fn decode_len_or_eof_sse<R: Read>(
    reader: &mut R,
    acc: &mut Vec<u8>,
    meta: &HeaderMeta,
    sink: &mut DecodeSink<'_>,
) -> CoreResult<bool> {
    if let Some(expected) = meta.content_len {
        let mut total = 0usize;
        while total < expected {
            if !acc.is_empty() {
                let take = acc.len().min(expected - total);
                sink.sse_acc.extend_from_slice(&acc[..take]);
                acc.drain(..take);
                total += take;
                drain_sse_lines(sink.sse_acc, sink.resp, sink.on_chunk)?;
            }
            if total >= expected {
                break;
            }
            if fill_acc(reader, acc, sink.cancel, sink.deadline)? == 0 {
                return Err("incomplete HTTP SSE body".into());
            }
        }
        return Ok(!meta.conn_close && acc.is_empty());
    }
    loop {
        if !acc.is_empty() {
            sink.sse_acc.extend_from_slice(acc);
            acc.clear();
            drain_sse_lines(sink.sse_acc, sink.resp, sink.on_chunk)?;
        }
        if fill_acc(reader, acc, sink.cancel, sink.deadline)? == 0 {
            break;
        }
    }
    Ok(false)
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
            if let Some(r) = msg.reasoning_content
                && !r.is_empty() {
                    resp.reasoning = r.clone();
                    on_chunk(&r, true);
                }
            if let Some(c) = msg.content
                && !c.is_empty() {
                    resp.content = c.clone();
                    on_chunk(&c, false);
                }
        }
    }
    if let Some(u) = parsed.usage {
        apply_usage(&mut resp.stats, &u);
    }
    if let Some(t) = parsed.timings {
        apply_timings(&mut resp.stats, &t);
    }
    Ok(resp)
}

fn apply_usage(stats: &mut BrainStats, u: &OpenAiUsage) {
    if let Some(p) = u.prompt_tokens {
        stats.prompt_n = p;
    }
    if let Some(c) = u.completion_tokens {
        stats.predicted_n = c;
    }
    if let Some(c) = u.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens) {
        stats.cache_n = c;
    }
}

fn apply_timings(stats: &mut BrainStats, t: &SseTimings) {
    stats.cache_n = t.cache_n.unwrap_or(stats.cache_n);
    stats.prompt_n = t.prompt_n.unwrap_or(stats.prompt_n);
    stats.prompt_ms = t.prompt_ms.unwrap_or(stats.prompt_ms);
    stats.predicted_n = t.predicted_n.unwrap_or(stats.predicted_n);
    stats.predicted_per_sec = t.predicted_per_second.unwrap_or(stats.predicted_per_sec);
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
                if let Some(r) = delta.reasoning_content
                    && !r.is_empty() {
                        resp.reasoning.push_str(&r);
                        on_chunk(&r, true);
                    }
                if let Some(c) = delta.content
                    && !c.is_empty() {
                        resp.content.push_str(&c);
                        on_chunk(&c, false);
                    }
            }
        }

        if let Some(u) = chunk.usage {
            apply_usage(&mut resp.stats, &u);
        }
        if let Some(t) = chunk.timings {
            apply_timings(&mut resp.stats, &t);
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
        let (resp, can_reuse) = decode_http_sse_keepalive(&mut reader, &cancel, Duration::from_secs(5), &mut |txt, is_reason| {
            streamed.push((txt.to_string(), is_reason));
        })
        .unwrap();

        assert!(can_reuse);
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
    fn decodes_back_to_back_keepalive_responses_on_single_stream() {
        let mut wire = Vec::new();
        wire.extend_from_slice(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        wire.extend_from_slice(&make_chunk("data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\n"));
        wire.extend_from_slice(b"0\r\n\r\n");
        let body2 = r#"{"choices":[{"message":{"content":"two"},"finish_reason":"stop"}]}"#;
        wire.extend_from_slice(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body2}", body2.len()).as_bytes(),
        );

        let mut reader = OneByteReader { data: &wire, pos: 0 };
        let cancel = AtomicBool::new(false);
        let (r1, reuse1) = decode_http_sse_keepalive(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {}).unwrap();
        assert!(reuse1);
        assert_eq!(r1.content, "one");

        let (r2, reuse2) = decode_http_sse_keepalive(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {}).unwrap();
        assert!(reuse2);
        assert_eq!(r2.content, "two");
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
    fn parses_openai_usage_and_reasoning_alias() {
        let body = r#"{"choices":[{"message":{"content":"42","reasoning":"step1"},"finish_reason":"stop"}],"usage":{"prompt_tokens":120,"completion_tokens":15,"prompt_tokens_details":{"cached_tokens":80}}}"#;
        let wire = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut reader = OneByteReader { data: wire.as_bytes(), pos: 0 };
        let cancel = AtomicBool::new(false);
        let resp = decode_http_sse(&mut reader, &cancel, Duration::from_secs(5), &mut |_, _| {}).unwrap();
        assert_eq!(resp.content, "42");
        assert_eq!(resp.reasoning, "step1");
        assert_eq!(resp.stats.prompt_n, 120);
        assert_eq!(resp.stats.predicted_n, 15);
        assert_eq!(resp.stats.cache_n, 80);
    }
}

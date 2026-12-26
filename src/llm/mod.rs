pub mod http;
pub mod sse;

use std::sync::atomic::AtomicBool;

use crate::types::{BrainRequest, BrainResponse, ChatMessage, ChatRole, CoreResult, ThinkingGear};
use crate::config::Config;
use http::LlamaHttpBackend;

pub trait LlmClient {
    fn name(&self) -> &str;
    fn is_healthy(&self) -> bool;
    fn complete(
        &self,
        req: &BrainRequest,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str, bool),
    ) -> CoreResult<BrainResponse>;
}

pub enum BrainEngine {
    LlamaHttp(LlamaHttpBackend),
}

impl BrainEngine {
    pub fn connect_or_start(cfg: &Config, cancel: &AtomicBool) -> CoreResult<Self> {
        Ok(Self::LlamaHttp(LlamaHttpBackend::connect_or_start(cfg, cancel)?))
    }
}

impl LlmClient for BrainEngine {
    fn name(&self) -> &str {
        match self {
            Self::LlamaHttp(b) => b.name(),
        }
    }

    fn is_healthy(&self) -> bool {
        match self {
            Self::LlamaHttp(b) => b.is_healthy(),
        }
    }

    fn complete(
        &self,
        req: &BrainRequest,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(&str, bool),
    ) -> CoreResult<BrainResponse> {
        match self {
            Self::LlamaHttp(b) => b.complete(req, cancel, on_chunk),
        }
    }
}

fn estimate_tokens(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut non_ascii = 0usize;
    for b in text.bytes() {
        if b < 0x80 {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    (ascii / 3) + (non_ascii / 2) + 8
}

pub fn trim_history(
    history: &mut Vec<ChatMessage>,
    system_prompt: &str,
    ctx_size: u32,
    max_tokens: u32,
    preserve_first: bool,
) -> usize {
    let budget_tokens = (ctx_size.saturating_sub(max_tokens).max(256)) as usize;
    let sys_tokens = estimate_tokens(system_prompt);
    let allowed = budget_tokens.saturating_sub(sys_tokens);

    let mut total: usize = history.iter().map(|m| estimate_tokens(&m.content)).sum();
    let mut dropped = 0;

    if preserve_first {
        while total > allowed && history.len() > 3 {
            let removed = history.remove(1);
            total = total.saturating_sub(estimate_tokens(&removed.content));
            dropped += 1;
        }
        while history.len() > 3 && !matches!(history[1].role, ChatRole::Assistant) {
            let removed = history.remove(1);
            total = total.saturating_sub(estimate_tokens(&removed.content));
            dropped += 1;
        }
        return dropped;
    }

    while total > allowed && history.len() > 2 {
        let removed = history.remove(0);
        total = total.saturating_sub(estimate_tokens(&removed.content));
        dropped += 1;
    }
    while let Some(first) = history.first() {
        if matches!(first.role, ChatRole::User) {
            break;
        }
        history.remove(0);
        dropped += 1;
    }
    dropped
}

pub fn build_request(
    cfg: &Config,
    system_override: Option<&str>,
    history: &[ChatMessage],
    gear: ThinkingGear,
    grammar: Option<String>,
    json_schema: Option<serde_json::Value>,
    seed: Option<i64>,
) -> BrainRequest {
    let mut messages = Vec::with_capacity(history.len() + 1);
    messages.push(ChatMessage {
        role: ChatRole::System,
        content: system_override.unwrap_or(&cfg.system_prompt).to_string(),
    });
    messages.extend(history.iter().cloned());

    BrainRequest {
        messages,
        gear,
        max_tokens: cfg.max_tokens_for(gear),
        temperature: cfg.temperature_for(gear),
        top_p: cfg.top_p,
        min_p: cfg.min_p,
        thinking_param: cfg.thinking_param.clone(),
        grammar,
        json_schema,
        seed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_oldest_turns_preserving_user_alignment() {
        let mut hist = vec![
            ChatMessage { role: ChatRole::User, content: "a".repeat(200) },
            ChatMessage { role: ChatRole::Assistant, content: "b".repeat(200) },
            ChatMessage { role: ChatRole::User, content: "c".repeat(200) },
            ChatMessage { role: ChatRole::Assistant, content: "d".repeat(200) },
            ChatMessage { role: ChatRole::User, content: "latest".into() },
        ];
        let dropped = trim_history(&mut hist, "sys", 512, 256, false);
        assert!(dropped >= 2);
        assert!(matches!(hist.first().map(|m| m.role), Some(ChatRole::User)));
        assert_eq!(hist.last().unwrap().content, "latest");

        let mut pinned = vec![
            ChatMessage { role: ChatRole::User, content: "pinned_ctx".into() },
            ChatMessage { role: ChatRole::Assistant, content: "d".repeat(600) },
            ChatMessage { role: ChatRole::User, content: "pack".into() },
        ];
        let d2 = trim_history(&mut pinned, "sys", 512, 256, true);
        assert_eq!(d2, 0);
        assert_eq!(pinned[0].content, "pinned_ctx");

        let mut pinned_long = vec![
            ChatMessage { role: ChatRole::User, content: "pinned_ctx".into() },
            ChatMessage { role: ChatRole::Assistant, content: "old_a".repeat(200) },
            ChatMessage { role: ChatRole::User, content: "old_u".repeat(200) },
            ChatMessage { role: ChatRole::Assistant, content: "new_a".into() },
            ChatMessage { role: ChatRole::User, content: "pack".into() },
        ];
        let d3 = trim_history(&mut pinned_long, "sys", 512, 256, true);
        assert!(d3 >= 2);
        assert_eq!(pinned_long[0].content, "pinned_ctx");
        assert!(matches!(pinned_long[1].role, ChatRole::Assistant));
        assert_eq!(pinned_long.last().unwrap().content, "pack");
    }
}

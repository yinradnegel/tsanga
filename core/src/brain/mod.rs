pub mod llama_http;

use std::sync::atomic::AtomicBool;

use crate::abi::{BrainRequest, BrainResponse, ChatMessage, ChatRole, CoreResult, ThinkingGear};
use crate::config::Config;
use llama_http::LlamaHttpBackend;

pub enum BrainEngine {
    LlamaHttp(LlamaHttpBackend),
}

impl BrainEngine {
    pub fn connect_or_start(cfg: &Config, cancel: &AtomicBool) -> CoreResult<Self> {
        Ok(Self::LlamaHttp(LlamaHttpBackend::connect_or_start(cfg, cancel)?))
    }

    pub fn name(&self) -> &str {
        match self {
            Self::LlamaHttp(b) => b.name(),
        }
    }

    pub fn is_healthy(&self) -> bool {
        match self {
            Self::LlamaHttp(b) => b.is_healthy(),
        }
    }

    pub fn complete(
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

pub fn trim_history(
    history: &mut Vec<ChatMessage>,
    system_prompt: &str,
    ctx_size: u32,
    max_tokens: u32,
) -> usize {
    let budget_tokens = ctx_size.saturating_sub(max_tokens).max(256);
    let max_bytes = (budget_tokens as usize) * 2;
    let sys_bytes = system_prompt.len() + 32;
    let allowed = max_bytes.saturating_sub(sys_bytes);

    let mut total: usize = history.iter().map(|m| m.content.len() + 24).sum();
    let mut dropped = 0;
    while total > allowed && history.len() > 2 {
        let removed = history.remove(0);
        total = total.saturating_sub(removed.content.len() + 24);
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
        let dropped = trim_history(&mut hist, "sys", 512, 256);
        assert!(dropped >= 2);
        assert!(matches!(hist.first().map(|m| m.role), Some(ChatRole::User)));
        assert_eq!(hist.last().unwrap().content, "latest");
    }
}

pub mod bus;
pub mod capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingGear {
    Fast,
    Deep,
}

impl ThinkingGear {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Deep => "deep",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

impl ChatRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct BrainRequest {
    pub messages: Vec<ChatMessage>,
    pub gear: ThinkingGear,
    pub max_tokens: u32,
    pub temperature: f32,
    pub top_p: f32,
    pub min_p: f32,
    pub thinking_param: Option<String>,
    pub grammar: Option<String>,
    pub json_schema: Option<serde_json::Value>,
    pub seed: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct BrainStats {
    pub cache_n: u32,
    pub prompt_n: u32,
    pub prompt_ms: f64,
    pub predicted_n: u32,
    pub predicted_per_sec: f64,
}

#[derive(Debug, Clone, Default)]
pub struct BrainResponse {
    pub content: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub stats: BrainStats,
}

pub type CoreResult<T> = Result<T, String>;

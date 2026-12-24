use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderId(String);

impl ProviderId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether a provider can be made to call a tool. A property of each adapter and dialect,
/// measured against the real API, not assumed from another API family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForcedToolChoice {
    Always,
    /// Only with reasoning off (`ReasoningEffort::Off`), and once a conversation has a turn
    /// made without reasoning, later turns must stay without it. DeepSeek (checked 2026-10-05 on
    /// deepseek-flash and deepseek-v4-pro, and again 2026-10-21 on deepseek-flash as
    /// DeepSeek-V4.1-Flash-1017, Responses and Chat Completions, every effort): a forced
    /// `tool_choice` with thinking on is refused ("Thinking mode does not support this
    /// tool_choice"), and a thinking turn after a non-thinking one is refused ("The
    /// `reasoning_text` in the thinking mode must be passed back to the API").
    WithoutReasoning,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub id: ProviderId,
    pub model: String,
    /// When `ToolChoice::Required` is honored; `Auto` always is.
    pub forced_tool_choice: ForcedToolChoice,
}

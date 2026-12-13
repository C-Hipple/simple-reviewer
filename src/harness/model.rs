//! What the agent loop needs from a model provider, in provider-neutral terms.

use std::time::Instant;

use anyhow::Result;
use serde_json::Value;

/// A tool as the model sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the tool's input.
    pub input_schema: Value,
}

/// A tool call the model made.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The arguments, or their raw text when they were not valid JSON.
    pub input: Result<Value, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    User(Vec<UserPart>),
    /// An assistant turn exactly as the provider returned it (thinking, text and tool calls,
    /// in the provider's own format), sent back unchanged on later turns.
    Assistant(Value),
}

/// Part of a user turn. Tool results come first, then any text.
#[derive(Debug, Clone, PartialEq)]
pub enum UserPart {
    Text(String),
    ToolResult { id: String, content: String, is_error: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub enum StopReason {
    /// The model is waiting for the results of its tool calls.
    ToolUse,
    /// The model finished its turn.
    EndTurn,
    /// The reply was cut off at the output token limit.
    MaxTokens,
    /// The model or a safety filter declined to continue; the text says why.
    Refusal(String),
}

/// One model turn.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The turn in the provider's format, for `Message::Assistant`.
    pub message: Value,
    /// The visible text of the turn.
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub stop: StopReason,
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Input tokens that were neither read from nor written to the prompt cache.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// None when the provider doesn't report it and the model's price isn't known.
    pub cost_usd: Option<f64>,
}

impl Usage {
    /// Usage with a known cost of zero, to add turns to.
    pub fn zero() -> Self {
        Usage { cost_usd: Some(0.0), ..Usage::default() }
    }

    /// Add a turn's usage. The total cost stays known only while every turn's is.
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.cost_usd = self.cost_usd.zip(other.cost_usd).map(|(a, b)| a + b);
    }
}

pub struct Request<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    /// When the whole run must be over; requests and their retries stop there.
    pub deadline: Option<Instant>,
}

/// A model behind some provider's API.
pub trait Model {
    /// How the model is named in logs and errors.
    fn name(&self) -> &str;

    /// One turn: the reply to the conversation so far. Retries transient failures itself.
    fn complete(&self, request: &Request) -> Result<Reply>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_usage_and_loses_the_cost_once_a_turn_has_none() {
        let mut total = Usage::zero();
        total.add(&Usage { input_tokens: 10, output_tokens: 2, cost_usd: Some(0.5), ..Usage::default() });
        total.add(&Usage { cache_read_tokens: 7, cost_usd: Some(0.25), ..Usage::default() });
        assert_eq!((total.input_tokens, total.cache_read_tokens, total.cost_usd), (10, 7, Some(0.75)));
        total.add(&Usage::default());
        assert_eq!(total.cost_usd, None);
    }
}

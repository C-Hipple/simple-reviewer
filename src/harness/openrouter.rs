//! Any model on OpenRouter (https://openrouter.ai), through its OpenAI-compatible chat
//! completions API. The model has to support tool calling.

use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use super::http::{self, Failure, is_retryable_status};
use super::model::{Message, Model, Reply, Request, StopReason, ToolCall, ToolSpec, Usage, UserPart};
use crate::text::head;

pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
const MAX_RESPONSE_BYTES: u64 = 64 << 20;

pub struct OpenRouter {
    agent: ureq::Agent,
    url: String,
    api_key: String,
    model: String,
    effort: Option<String>,
}

impl OpenRouter {
    pub fn new(base_url: &str, api_key: &str, model: &str, effort: Option<&str>) -> Self {
        Self {
            agent: http::agent(),
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            api_key: api_key.to_string(),
            model: model.to_string(),
            effort: effort.map(str::to_string),
        }
    }

    pub fn request_body(&self, request: &Request) -> Value {
        let mut messages = vec![json!({ "role": "system", "content": request.system })];
        for message in request.messages {
            push_message(&mut messages, message);
        }
        let mut body = json!({ "model": self.model, "messages": messages });
        if !request.tools.is_empty() {
            body["tools"] = request.tools.iter().map(tool_json).collect();
        }
        if let Some(effort) = &self.effort {
            // Ignored for models that don't reason.
            body["reasoning"] = json!({ "effort": effort });
        }
        // Claude caches only when asked; OpenRouter then moves the breakpoint to the end of the
        // conversation each turn. Other providers cache on their own.
        if self.model.starts_with("anthropic/") {
            body["cache_control"] = json!({ "type": "ephemeral" });
        }
        body
    }

    fn attempt(&self, body: &str, request: &Request) -> Result<Reply, Failure> {
        let authorization = format!("Bearer {}", self.api_key);
        let headers = [("authorization", authorization.as_str())];
        let response = http::post_json(&self.agent, &self.url, &headers, body, request.deadline, "OpenRouter")?;
        let text = response
            .into_body()
            .into_with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_string()
            .map_err(|e| Failure::retry(anyhow!("reading the OpenRouter response: {e}")))?;
        parse_response(&text)
    }
}

impl Model for OpenRouter {
    fn name(&self) -> &str {
        &self.model
    }

    fn complete(&self, request: &Request) -> Result<Reply> {
        let body = self.request_body(request).to_string();
        http::with_retries(request.deadline, || self.attempt(&body, request))
    }
}

fn tool_json(tool: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": { "name": tool.name, "description": tool.description, "parameters": tool.input_schema }
    })
}

fn push_message(out: &mut Vec<Value>, message: &Message) {
    match message {
        // Sent back whole, so `reasoning_details` carry the model's reasoning across tool calls.
        Message::Assistant(message) => out.push(message.clone()),
        Message::User(parts) => {
            let mut text = Vec::new();
            for part in parts {
                match part {
                    UserPart::ToolResult { id, content, is_error } => {
                        let content = if *is_error { format!("Error: {content}") } else { content.clone() };
                        out.push(json!({ "role": "tool", "tool_call_id": id, "content": content }));
                    }
                    UserPart::Text(t) => text.push(t.as_str()),
                }
            }
            if !text.is_empty() {
                out.push(json!({ "role": "user", "content": text.join("\n\n") }));
            }
        }
    }
}

pub fn parse_response(text: &str) -> Result<Reply, Failure> {
    // OpenRouter may pad a slow response with whitespace to keep the connection open.
    let text = text.trim();
    let value: Value = serde_json::from_str(text)
        .map_err(|e| Failure::retry(anyhow!("unreadable OpenRouter response ({e}): {}", head(text, 300))))?;
    if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
        let code = error["code"].as_u64();
        let message = error["message"].as_str().map_or_else(|| error.to_string(), str::to_string);
        let error = match code {
            Some(code) => anyhow!("OpenRouter returned an error ({code}): {}", head(&message, 500)),
            None => anyhow!("OpenRouter returned an error: {}", head(&message, 500)),
        };
        return Err(if code.is_none_or(is_retryable_status) { Failure::retry(error) } else { Failure::fatal(error) });
    }
    let Some(choice) = value["choices"].get(0) else {
        return Err(Failure::retry(anyhow!("OpenRouter returned no choices: {}", head(text, 300))));
    };
    if choice["finish_reason"] == "error" {
        return Err(Failure::retry(anyhow!("the model's provider failed partway through the reply")));
    }
    let message = choice["message"].clone();
    let tool_calls = message["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|call| ToolCall {
            id: call["id"].as_str().unwrap_or_default().to_string(),
            name: call["function"]["name"].as_str().unwrap_or_default().to_string(),
            input: parse_arguments(&call["function"]["arguments"]),
        })
        .collect();
    let stop = match choice["finish_reason"].as_str() {
        Some("tool_calls") => StopReason::ToolUse,
        Some("length") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::Refusal("stopped by the provider's content filter".into()),
        _ => StopReason::EndTurn,
    };
    let usage = &value["usage"];
    let tokens = |v: &Value| v.as_u64().unwrap_or(0);
    let cache_read = tokens(&usage["prompt_tokens_details"]["cached_tokens"]);
    let cache_write = tokens(&usage["prompt_tokens_details"]["cache_write_tokens"]);
    Ok(Reply {
        text: content_text(&message["content"]),
        message,
        tool_calls,
        stop,
        usage: Usage {
            input_tokens: tokens(&usage["prompt_tokens"]).saturating_sub(cache_read + cache_write),
            output_tokens: tokens(&usage["completion_tokens"]),
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            cost_usd: usage["cost"].as_f64(),
        },
    })
}

/// Tool arguments come as a JSON string (some providers send an object or nothing).
fn parse_arguments(arguments: &Value) -> Result<Value, String> {
    match arguments {
        Value::String(text) if text.trim().is_empty() => Ok(json!({})),
        Value::String(text) => serde_json::from_str(text).map_err(|_| text.clone()),
        Value::Null => Ok(json!({})),
        other => Ok(other.clone()),
    }
}

/// Message content is a string, or a list of parts.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().filter_map(|part| part["text"].as_str()).collect(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tool_calls_usage_and_cost() {
        let reply = parse_response(
            &json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": "Checking.",
                        "reasoning_details": [{"type": "reasoning.encrypted", "data": "x"}],
                        "tool_calls": [
                            {"id": "c1", "type": "function", "function": {"name": "Grep", "arguments": "{\"pattern\":\"foo\"}"}},
                            {"id": "c2", "type": "function", "function": {"name": "Glob", "arguments": "{oops"}},
                            {"id": "c3", "type": "function", "function": {"name": "Glob", "arguments": ""}}
                        ]
                    }
                }],
                "usage": {"prompt_tokens": 1000, "completion_tokens": 50, "cost": 0.012, "prompt_tokens_details": {"cached_tokens": 800}}
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(reply.text, "Checking.");
        assert_eq!(reply.stop, StopReason::ToolUse);
        assert_eq!(reply.tool_calls[0].input, Ok(json!({"pattern": "foo"})));
        assert_eq!(reply.tool_calls[1].input, Err("{oops".to_string()));
        assert_eq!(reply.tool_calls[2].input, Ok(json!({})));
        assert_eq!(reply.message["reasoning_details"][0]["data"], "x", "kept for the replay");
        assert_eq!((reply.usage.input_tokens, reply.usage.cache_read_tokens), (200, 800));
        assert_eq!(reply.usage.cost_usd, Some(0.012));
    }

    #[test]
    fn sorts_errors_into_retryable_and_fatal() {
        let error = |body: Value| parse_response(&body.to_string()).unwrap_err();
        assert!(matches!(error(json!({"error": {"code": 429, "message": "slow down"}})), Failure::Retry { .. }));
        assert!(matches!(error(json!({"error": {"code": 402, "message": "no credits"}})), Failure::Fatal(_)));
        assert!(matches!(error(json!({"choices": []})), Failure::Retry { .. }));
        assert!(matches!(
            error(json!({"choices": [{"finish_reason": "error", "message": {}}]})),
            Failure::Retry { .. }
        ));
        assert!(matches!(parse_response("  \n"), Err(Failure::Retry { .. })));
    }

    #[test]
    fn sends_tool_results_as_tool_messages_and_replays_assistant_turns() {
        let model = OpenRouter::new("https://example.test/api/v1/", "k", "anthropic/claude-opus-5.5", Some("high"));
        assert_eq!(model.url, "https://example.test/api/v1/chat/completions");
        let assistant =
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1"}], "reasoning_details": []});
        let messages = [
            Message::User(vec![UserPart::Text("Review".into())]),
            Message::Assistant(assistant.clone()),
            Message::User(vec![
                UserPart::ToolResult { id: "c1".into(), content: "no such file".into(), is_error: true },
                UserPart::Text("Wrap up.".into()),
            ]),
        ];
        let tools =
            [ToolSpec { name: "Read".into(), description: "d".into(), input_schema: json!({"type": "object"}) }];
        let body = model.request_body(&Request { system: "sys", messages: &messages, tools: &tools, deadline: None });
        assert_eq!(
            body["messages"],
            json!([
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "Review"},
                assistant,
                {"role": "tool", "tool_call_id": "c1", "content": "Error: no such file"},
                {"role": "user", "content": "Wrap up."}
            ])
        );
        assert_eq!(body["tools"][0]["function"]["name"], "Read");
        assert_eq!(body["reasoning"], json!({"effort": "high"}));
        assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));

        let other = OpenRouter::new(DEFAULT_BASE_URL, "k", "openai/gpt-5.5", None);
        let body = other.request_body(&Request { system: "", messages: &[], tools: &[], deadline: None });
        assert!(body.get("cache_control").is_none() && body.get("reasoning").is_none());
    }
}

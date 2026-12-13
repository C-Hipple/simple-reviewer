//! Claude models through the Anthropic Messages API, called over raw HTTP (there is no
//! official Rust SDK).
//!
//! Replies stream as server-sent events, so a long thinking turn keeps the connection busy
//! instead of sitting idle past a proxy's timeout. The loop only ever appends to the
//! conversation, which keeps the prompt cache warm and the replayed thinking blocks valid.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use anyhow::{Result, anyhow};
use serde_json::{Map, Value, json};

use super::http::{self, Failure};
use super::model::{Message, Model, Reply, Request, StopReason, ToolCall, ToolSpec, Usage, UserPart};
use crate::text::head;

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
/// Thinking counts toward this as well as the reply; streaming keeps long turns from timing out.
const MAX_TOKENS: u32 = 64_000;
/// Lets a request that a safety classifier declines (a false positive on security-sensitive
/// code, say) re-run on the model Anthropic recommends for that category instead of failing.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const MAX_STREAM_BYTES: u64 = 256 << 20;

pub struct Anthropic {
    agent: ureq::Agent,
    url: String,
    api_key: String,
    model: String,
    effort: Option<String>,
}

impl Anthropic {
    pub fn new(base_url: &str, api_key: &str, model: &str, effort: Option<&str>) -> Self {
        Self {
            agent: http::agent(),
            url: format!("{}/v1/messages", base_url.trim_end_matches('/')),
            api_key: api_key.to_string(),
            model: model.to_string(),
            effort: effort.map(str::to_string),
        }
    }

    pub fn request_body(&self, request: &Request) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": MAX_TOKENS,
            "stream": true,
            // One breakpoint that moves to the end of the conversation every turn, so each turn
            // reads everything before it from the cache.
            "cache_control": { "type": "ephemeral" },
            // Always on for current models; this turns it on where it is optional.
            "thinking": { "type": "adaptive" },
            "system": request.system,
            "messages": request.messages.iter().map(message_json).collect::<Vec<_>>(),
        });
        if !request.tools.is_empty() {
            body["tools"] = request.tools.iter().map(tool_json).collect();
        }
        if let Some(effort) = &self.effort {
            body["output_config"] = json!({ "effort": effort });
        }
        if has_server_fallbacks(&self.model) {
            body["fallbacks"] = json!("default");
        }
        body
    }

    fn attempt(&self, body: &str, request: &Request) -> Result<Reply, Failure> {
        let mut headers = vec![("x-api-key", self.api_key.as_str()), ("anthropic-version", API_VERSION)];
        if has_server_fallbacks(&self.model) {
            headers.push(("anthropic-beta", FALLBACK_BETA));
        }
        let response = http::post_json(&self.agent, &self.url, &headers, body, request.deadline, "Anthropic API")?;
        let reader = BufReader::new(response.into_body().into_with_config().limit(MAX_STREAM_BYTES).reader());
        Ok(read_stream(reader)?.into_reply(&self.model))
    }
}

impl Model for Anthropic {
    fn name(&self) -> &str {
        &self.model
    }

    fn complete(&self, request: &Request) -> Result<Reply> {
        let body = self.request_body(request).to_string();
        http::with_retries(request.deadline, || self.attempt(&body, request))
    }
}

/// The models that take `fallbacks: "default"`.
fn has_server_fallbacks(model: &str) -> bool {
    ["claude-opus-5", "claude-fable-5", "claude-mythos-5"].iter().any(|prefix| model.starts_with(prefix))
        || model == "claude-sonnet-5-5"
}

fn tool_json(tool: &ToolSpec) -> Value {
    json!({ "name": tool.name, "description": tool.description, "input_schema": tool.input_schema })
}

fn message_json(message: &Message) -> Value {
    match message {
        Message::Assistant(content) => json!({ "role": "assistant", "content": content }),
        Message::User(parts) => {
            let content: Vec<Value> = parts
                .iter()
                .map(|part| match part {
                    UserPart::Text(text) => json!({ "type": "text", "text": text }),
                    UserPart::ToolResult { id, content, is_error } => {
                        let mut block = json!({ "type": "tool_result", "tool_use_id": id, "content": content });
                        if *is_error {
                            block["is_error"] = json!(true);
                        }
                        block
                    }
                })
                .collect();
            json!({ "role": "user", "content": content })
        }
    }
}

/// A reply put back together from its stream of events.
#[derive(Debug, Default)]
struct Stream {
    model: Option<String>,
    content: Vec<Value>,
    /// Tool input JSON as it arrives, by content index.
    partial_json: HashMap<usize, String>,
    /// Tool calls whose input wasn't valid JSON: the raw text, by content index.
    bad_input: HashMap<usize, String>,
    stop_reason: Option<String>,
    stop_details: Value,
    usage: Map<String, Value>,
    done: bool,
}

fn read_stream(reader: impl BufRead) -> Result<Stream, Failure> {
    let mut stream = Stream::default();
    let mut data = String::new();
    for line in reader.lines() {
        let line = line.map_err(|e| Failure::retry(anyhow!("reading the Anthropic API stream: {e}")))?;
        if line.is_empty() {
            if !data.is_empty() {
                stream.event(&data)?;
                data.clear();
            }
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
        // `event:` lines repeat the type that is also in the data; comments are keep-alives.
    }
    if !data.is_empty() {
        stream.event(&data)?;
    }
    if !stream.done {
        return Err(Failure::retry(anyhow!("the Anthropic API stream ended before the message did")));
    }
    Ok(stream)
}

impl Stream {
    fn event(&mut self, data: &str) -> Result<(), Failure> {
        let event: Value = serde_json::from_str(data)
            .map_err(|e| Failure::retry(anyhow!("unreadable Anthropic API event ({e}): {}", head(data, 200))))?;
        let index = event["index"].as_u64().and_then(|i| usize::try_from(i).ok());
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.model = event["message"]["model"].as_str().map(str::to_string);
                self.merge_usage(&event["message"]["usage"]);
            }
            "content_block_start" => {
                let i = index.unwrap_or(self.content.len());
                if self.content.len() <= i {
                    self.content.resize(i + 1, Value::Null);
                }
                self.content[i] = event["content_block"].clone();
            }
            "content_block_delta" => {
                let (Some(i), delta) = (index, &event["delta"]) else { return Ok(()) };
                let Some(block) = self.content.get_mut(i) else { return Ok(()) };
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => append(block, "text", &delta["text"]),
                    "thinking_delta" => append(block, "thinking", &delta["thinking"]),
                    "signature_delta" => append(block, "signature", &delta["signature"]),
                    "input_json_delta" => self
                        .partial_json
                        .entry(i)
                        .or_default()
                        .push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "content_block_stop" => {
                let Some(i) = index else { return Ok(()) };
                let (Some(json), Some(block)) = (self.partial_json.remove(&i), self.content.get_mut(i)) else {
                    return Ok(());
                };
                if !json.trim().is_empty() {
                    match serde_json::from_str::<Value>(&json) {
                        Ok(input) => block["input"] = input,
                        Err(_) => {
                            // Replayed as an empty call; the model is told its arguments were bad.
                            block["input"] = json!({});
                            self.bad_input.insert(i, json);
                        }
                    }
                }
            }
            "message_delta" => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(reason.to_string());
                }
                if !event["delta"]["stop_details"].is_null() {
                    self.stop_details = event["delta"]["stop_details"].clone();
                }
                self.merge_usage(&event["usage"]);
            }
            "message_stop" => self.done = true,
            "error" => {
                let kind = event["error"]["type"].as_str().unwrap_or("error");
                let message = event["error"]["message"].as_str().unwrap_or_default();
                let error = anyhow!("Anthropic API stream failed ({kind}): {message}");
                let transient = matches!(kind, "overloaded_error" | "api_error" | "rate_limit_error" | "timeout_error");
                return Err(if transient { Failure::retry(error) } else { Failure::fatal(error) });
            }
            _ => {} // ping, and event types added later
        }
        Ok(())
    }

    fn merge_usage(&mut self, usage: &Value) {
        for (key, value) in usage.as_object().into_iter().flatten() {
            if !value.is_null() {
                self.usage.insert(key.clone(), value.clone());
            }
        }
    }

    fn into_reply(self, requested_model: &str) -> Reply {
        let mut text = String::new();
        let mut tool_calls = Vec::new();
        for (i, block) in self.content.iter().enumerate() {
            match block["type"].as_str() {
                Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
                Some("tool_use") => tool_calls.push(ToolCall {
                    id: block["id"].as_str().unwrap_or_default().to_string(),
                    name: block["name"].as_str().unwrap_or_default().to_string(),
                    input: self.bad_input.get(&i).map_or_else(|| Ok(block["input"].clone()), |raw| Err(raw.clone())),
                }),
                _ => {}
            }
        }
        let stop = match self.stop_reason.as_deref() {
            Some("tool_use") => StopReason::ToolUse,
            Some("max_tokens" | "model_context_window_exceeded") => StopReason::MaxTokens,
            Some("refusal") => StopReason::Refusal(describe_refusal(&self.stop_details)),
            _ => StopReason::EndTurn,
        };
        let tokens = |key: &str| self.usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        let mut usage = Usage {
            input_tokens: tokens("input_tokens"),
            output_tokens: tokens("output_tokens"),
            cache_read_tokens: tokens("cache_read_input_tokens"),
            cache_write_tokens: tokens("cache_creation_input_tokens"),
            cost_usd: None,
        };
        // After a fallback, `model` names the model that wrote the reply.
        usage.cost_usd = price(self.model.as_deref().unwrap_or(requested_model)).map(|price| price.cost(&usage));
        let content = self.content.into_iter().filter(|block| !block.is_null()).collect();
        Reply { message: Value::Array(content), text, tool_calls, stop, usage }
    }
}

fn append(block: &mut Value, key: &str, text: &Value) {
    let (Some(object), Some(text)) = (block.as_object_mut(), text.as_str()) else { return };
    match object.get_mut(key) {
        Some(Value::String(existing)) => existing.push_str(text),
        _ => {
            object.insert(key.to_string(), Value::from(text));
        }
    }
}

fn describe_refusal(details: &Value) -> String {
    let category = details["category"].as_str().unwrap_or("none given");
    match details["explanation"].as_str().filter(|e| !e.is_empty()) {
        Some(explanation) => format!("refusal, category {category}: {explanation}"),
        None => format!("refusal, category {category}"),
    }
}

/// List prices in USD per million tokens. Writes to the (5-minute) cache cost 1.25x input.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Price {
    input: f64,
    output: f64,
    cache_read: f64,
}

impl Price {
    fn cost(&self, usage: &Usage) -> f64 {
        let tokens = |n: u64| n as f64 / 1e6;
        tokens(usage.input_tokens) * self.input
            + tokens(usage.cache_write_tokens) * self.input * 1.25
            + tokens(usage.cache_read_tokens) * self.cache_read
            + tokens(usage.output_tokens) * self.output
    }
}

fn price(model: &str) -> Option<Price> {
    const PRICES: [(&str, f64, f64, f64); 15] = [
        ("claude-fable-5-2", 8.0, 40.0, 0.20),
        ("claude-mythos-5-2", 8.0, 40.0, 0.20),
        ("claude-fable-5-1", 10.0, 50.0, 0.25),
        ("claude-mythos-5-1", 10.0, 50.0, 0.25),
        ("claude-fable-5", 10.0, 50.0, 1.00),
        ("claude-opus-5-5", 4.0, 20.0, 0.20),
        ("claude-opus-5", 5.0, 25.0, 0.50),
        ("claude-opus-4-8", 5.0, 25.0, 0.50),
        ("claude-opus-4-7", 5.0, 25.0, 0.50),
        ("claude-opus-4-6", 5.0, 25.0, 0.50),
        ("claude-sonnet-5-5", 2.0, 10.0, 0.10),
        ("claude-sonnet-5", 2.0, 10.0, 0.20),
        ("claude-sonnet-4-6", 3.0, 15.0, 0.30),
        ("claude-haiku-5-5", 0.10, 0.50, 0.01),
        ("claude-haiku-4-5", 1.0, 5.0, 0.10),
    ];
    // Exact IDs, or an ID with a date suffix (claude-haiku-4-5-20251001).
    PRICES
        .iter()
        .find(|(id, ..)| model == *id || model.strip_prefix(id).is_some_and(|rest| rest.starts_with("-20")))
        .map(|&(_, input, output, cache_read)| Price { input, output, cache_read })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sse(events: &[Value]) -> String {
        events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect()
    }

    fn reply(events: &[Value]) -> Reply {
        read_stream(sse(events).as_bytes()).unwrap().into_reply("claude-opus-5-5")
    }

    #[test]
    fn puts_a_streamed_reply_back_together() {
        let reply = reply(&[
            json!({"type": "message_start", "message": {"model": "claude-opus-5-5", "usage": {"input_tokens": 1000, "cache_read_input_tokens": 2_000_000, "cache_creation_input_tokens": 0, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Let me "}}),
            json!({"type": "ping"}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "look."}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"file_path\": "}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"a.rs\"}"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 1_000_000}}),
            json!({"type": "message_stop"}),
        ]);
        assert_eq!(reply.text, "Let me look.");
        assert_eq!(reply.stop, StopReason::ToolUse);
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].name, "Read");
        assert_eq!(reply.tool_calls[0].input, Ok(json!({"file_path": "a.rs"})));
        // Replayed as-is: the thinking block keeps its signature, the tool call its parsed input.
        assert_eq!(reply.message[0], json!({"type": "thinking", "thinking": "", "signature": "sig"}));
        assert_eq!(reply.message[2]["input"], json!({"file_path": "a.rs"}));
        assert_eq!((reply.usage.input_tokens, reply.usage.output_tokens), (1000, 1_000_000));
        // 1000 input at $4/M, 2M cache reads at $0.20/M, 1M output at $20/M.
        assert!((reply.usage.cost_usd.unwrap() - (0.004 + 0.4 + 20.0)).abs() < 1e-9);
    }

    #[test]
    fn flags_tool_input_that_is_not_json() {
        let reply = reply(&[
            json!({"type": "message_start", "message": {"model": "claude-opus-5-5", "usage": {}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "t", "name": "Grep", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"pattern\": "}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {}}),
            json!({"type": "message_stop"}),
        ]);
        assert_eq!(reply.tool_calls[0].input, Err("{\"pattern\": ".to_string()));
        assert_eq!(reply.message[0]["input"], json!({}));
        assert_eq!(reply.stop, StopReason::MaxTokens);
    }

    #[test]
    fn reports_refusals_and_stream_errors() {
        let reply = reply(&[
            json!({"type": "message_start", "message": {"model": "claude-opus-5-5", "usage": {}}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "refusal", "stop_details": {"type": "refusal", "category": "cyber"}}, "usage": {}}),
            json!({"type": "message_stop"}),
        ]);
        assert_eq!(reply.stop, StopReason::Refusal("refusal, category cyber".into()));

        let overloaded =
            sse(&[json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})]);
        assert!(matches!(read_stream(overloaded.as_bytes()), Err(Failure::Retry { .. })));
        let invalid = sse(&[json!({"type": "error", "error": {"type": "invalid_request_error", "message": "bad"}})]);
        assert!(matches!(read_stream(invalid.as_bytes()), Err(Failure::Fatal(_))));
        let cut = sse(&[json!({"type": "message_start", "message": {"usage": {}}})]);
        assert!(matches!(read_stream(cut.as_bytes()), Err(Failure::Retry { .. })), "a stream cut short is retried");
    }

    #[test]
    fn builds_an_append_only_request_with_thinking_effort_caching_and_fallbacks() {
        let model = Anthropic::new("https://example.test/", "k", "claude-opus-5-5", Some("high"));
        assert_eq!(model.url, "https://example.test/v1/messages");
        let messages = [
            Message::User(vec![UserPart::Text("Review".into())]),
            Message::Assistant(json!([{"type": "tool_use", "id": "t1", "name": "Read", "input": {}}])),
            Message::User(vec![
                UserPart::ToolResult { id: "t1".into(), content: "nope".into(), is_error: true },
                UserPart::Text("Hurry up.".into()),
            ]),
        ];
        let tools =
            [ToolSpec { name: "Read".into(), description: "d".into(), input_schema: json!({"type": "object"}) }];
        let body = model.request_body(&Request { system: "sys", messages: &messages, tools: &tools, deadline: None });
        assert_eq!(body["stream"], true);
        assert_eq!(body["thinking"], json!({"type": "adaptive"}));
        assert_eq!(body["output_config"], json!({"effort": "high"}));
        assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["system"], "sys");
        assert_eq!(body["tools"][0]["input_schema"], json!({"type": "object"}));
        assert_eq!(body["messages"][1], json!({"role": "assistant", "content": messages_content(&messages[1])}));
        assert_eq!(
            body["messages"][2]["content"],
            json!([
                {"type": "tool_result", "tool_use_id": "t1", "content": "nope", "is_error": true},
                {"type": "text", "text": "Hurry up."}
            ])
        );
    }

    fn messages_content(message: &Message) -> Value {
        let Message::Assistant(content) = message else { unreachable!() };
        content.clone()
    }

    #[test]
    fn only_asks_for_fallbacks_on_models_that_take_them() {
        for model in ["claude-opus-5-5", "claude-opus-5", "claude-fable-5-2", "claude-sonnet-5-5"] {
            assert!(has_server_fallbacks(model), "{model}");
        }
        for model in ["claude-sonnet-5", "claude-haiku-5-5", "claude-opus-4-8"] {
            assert!(!has_server_fallbacks(model), "{model}");
        }
        let model = Anthropic::new(DEFAULT_BASE_URL, "k", "claude-haiku-5-5", None);
        let body = model.request_body(&Request { system: "", messages: &[], tools: &[], deadline: None });
        assert!(body.get("fallbacks").is_none() && body.get("output_config").is_none() && body.get("tools").is_none());
    }

    #[test]
    fn prices_known_models_only() {
        assert_eq!(price("claude-opus-5-5").map(|p| p.input), Some(4.0));
        assert_eq!(price("claude-opus-5").map(|p| p.input), Some(5.0));
        assert_eq!(price("claude-haiku-4-5-20251001").map(|p| p.output), Some(5.0));
        assert_eq!(price("claude-opus-5-5-fast"), None);
        assert_eq!(price("some-proxy-model"), None);
    }
}

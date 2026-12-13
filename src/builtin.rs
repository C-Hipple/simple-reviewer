//! Runs the review on the built-in agent harness (src/harness) instead of an agent CLI: the
//! model is called through its provider's API, reads the checkout with the harness's own
//! read-only tools, and hands in its review by calling a `submit_review` tool whose input is
//! the review schema.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use regex_lite::Regex;
use serde_json::Value;

use crate::claude::{AgentRun, SYSTEM_PROMPT, review_schema, validate_review};
use crate::env::Env;
use crate::harness::anthropic::{self, Anthropic};
use crate::harness::model::{Model, ToolSpec};
use crate::harness::openrouter::{self, OpenRouter};
use crate::harness::tools::{self, Workspace};
use crate::harness::{self, Finish, FinishTool, Limits, Task};
use crate::text::head;

const SUBMIT_TOOL: &str = "submit_review";
/// Model turns before the model is told to submit what it has.
const MAX_TURNS: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// The Claude API.
    Anthropic,
    /// Any model on OpenRouter.
    OpenRouter,
}

impl Provider {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "anthropic" => Some(Provider::Anthropic),
            "openrouter" => Some(Provider::OpenRouter),
            _ => None,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Anthropic => "claude-opus-5-5",
            Provider::OpenRouter => "anthropic/claude-opus-5.5",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BuiltinOptions {
    pub provider: Provider,
    pub model: String,
    pub effort: Option<String>,
    /// The checkout (or an empty directory when reviewing from the diff alone).
    pub cwd: PathBuf,
    /// More directories the model may read, e.g. one holding a diff too large to inline.
    pub read_dirs: Vec<PathBuf>,
    pub prompt: String,
    pub extra_instructions: Option<String>,
    pub timeout: Duration,
    pub max_budget_usd: Option<f64>,
}

pub fn system_prompt(extra_instructions: Option<&str>) -> String {
    let mut prompt = format!(
        "{SYSTEM_PROMPT}\n\nSubmit your review by calling the `{SUBMIT_TOOL}` tool: its input is the required JSON format, and calling it ends the review."
    );
    if let Some(extra) = extra_instructions {
        prompt.push_str(&format!("\n\nAdditional review instructions from the repository owner:\n{extra}"));
    }
    prompt
}

pub fn submit_tool() -> ToolSpec {
    ToolSpec {
        name: SUBMIT_TOOL.into(),
        description: "Submit the finished review. Call it once, when you are done reviewing.".into(),
        input_schema: review_schema(),
    }
}

/// The model for the provider, with its API key and base URL from the environment.
fn model(options: &BuiltinOptions, env: &Env) -> Result<Box<dyn Model>> {
    let var = |key: &str| env.get(key).map(str::trim).filter(|v| !v.is_empty());
    let effort = options.effort.as_deref();
    Ok(match options.provider {
        Provider::Anthropic => {
            let Some(key) = var("ANTHROPIC_API_KEY") else {
                bail!(
                    "No Anthropic API key: pass `anthropic-api-key` (the built-in agent calls the Claude API directly, so a Claude Code OAuth token does not work for it)"
                );
            };
            let url = var("ANTHROPIC_BASE_URL").unwrap_or(anthropic::DEFAULT_BASE_URL);
            Box::new(Anthropic::new(url, key, &options.model, effort))
        }
        Provider::OpenRouter => {
            let Some(key) = var("OPENROUTER_API_KEY") else {
                bail!("No OpenRouter API key: pass `openrouter-api-key` when the provider is openrouter");
            };
            let url = var("OPENROUTER_BASE_URL").unwrap_or(openrouter::DEFAULT_BASE_URL);
            Box::new(OpenRouter::new(url, key, &options.model, effort))
        }
    })
}

pub fn run_builtin(options: &BuiltinOptions, env: &Env) -> Result<AgentRun> {
    let model = model(options, env)?;
    let workspace = Workspace::new(&options.cwd, &options.read_dirs)?;
    let tools = tools::read_only(&workspace);
    let system = system_prompt(options.extra_instructions.as_deref());
    let validate = |input: &Value| validate_review(input).map(|_| ());
    let deadline = Instant::now().checked_add(options.timeout);
    let task = Task {
        system: &system,
        prompt: &options.prompt,
        tools: &tools,
        finish: Some(FinishTool { spec: submit_tool(), validate: &validate }),
        limits: Limits { max_turns: MAX_TURNS, deadline, max_cost_usd: options.max_budget_usd },
    };
    let outcome = harness::run(model.as_ref(), &task).map_err(|error| {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            anyhow!("timed out after {} minutes ({error:#})", (options.timeout.as_secs_f64() / 60.0).round())
        } else {
            error
        }
    })?;

    let usage = &outcome.usage;
    let cost = usage.cost_usd.map(|c| format!(", ${c:.2}")).unwrap_or_default();
    println!(
        "{} finished in {} turn(s): {} input, {} cached, {} output tokens{cost}.",
        model.name(),
        outcome.turns,
        usage.input_tokens + usage.cache_write_tokens,
        usage.cache_read_tokens,
        usage.output_tokens
    );
    let review = match &outcome.finish {
        Finish::Submitted(input) => validate_review(input)?,
        Finish::Answered(text) => match extract_json(text) {
            Some(value) => validate_review(&value)?,
            None => bail!("{} ended without submitting a review. Its last answer: {}", model.name(), head(text, 500)),
        },
    };
    Ok(AgentRun { review, cost_usd: usage.cost_usd })
}

/// The JSON object in a text answer: the whole text, a fenced block, or the outermost braces.
pub fn extract_json(text: &str) -> Option<Value> {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"```(?:json)?\s*\n([\s\S]*?)\n\s*```").unwrap());
    let mut candidates = vec![text.trim()];
    candidates.extend(FENCE.captures_iter(text).filter_map(|c| c.get(1)).map(|m| m.as_str().trim()));
    if let (Some(first), Some(last)) = (text.find('{'), text.rfind('}'))
        && last > first
    {
        candidates.push(&text[first..=last]);
    }
    candidates.into_iter().filter_map(|candidate| serde_json::from_str::<Value>(candidate).ok()).find(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn system_prompt_explains_submitting_and_carries_owner_instructions() {
        let prompt = system_prompt(Some("We use tabs."));
        assert!(prompt.starts_with(SYSTEM_PROMPT));
        assert!(prompt.contains("`submit_review` tool"));
        assert!(prompt.ends_with("We use tabs."));
        assert_eq!(submit_tool().input_schema, review_schema());
    }

    #[test]
    fn extracts_bare_fenced_and_wrapped_json() {
        let review = json!({ "rating": 4, "verdict": "approve", "summary": "ok", "comments": [] });
        assert_eq!(extract_json(&review.to_string()), Some(review.clone()));
        assert_eq!(extract_json(&format!("Here it is:\n```json\n{review}\n```\n")), Some(review.clone()));
        assert_eq!(extract_json(&format!("Review: {review} done.")), Some(review.clone()));
        assert_eq!(extract_json("no json here"), None);
        assert_eq!(extract_json("[1, 2]"), None);
    }

    #[test]
    fn needs_the_provider_key() {
        let options = BuiltinOptions {
            provider: Provider::OpenRouter,
            model: "openai/gpt-5.5".into(),
            effort: None,
            cwd: std::env::temp_dir(),
            read_dirs: vec![],
            prompt: String::new(),
            extra_instructions: None,
            timeout: Duration::from_secs(60),
            max_budget_usd: None,
        };
        let env: Env = [("OPENROUTER_API_KEY", " ")].into_iter().collect();
        assert!(run_builtin(&options, &env).unwrap_err().to_string().starts_with("No OpenRouter API key"));
        let options = BuiltinOptions { provider: Provider::Anthropic, ..options };
        let env: Env = [("CLAUDE_CODE_OAUTH_TOKEN", "oauth")].into_iter().collect();
        assert!(run_builtin(&options, &env).unwrap_err().to_string().starts_with("No Anthropic API key"));
    }

    #[test]
    fn parses_providers() {
        assert_eq!(Provider::parse("OpenRouter"), Some(Provider::OpenRouter));
        assert_eq!(Provider::parse("anthropic"), Some(Provider::Anthropic));
        assert_eq!(Provider::parse("openai"), None);
    }
}

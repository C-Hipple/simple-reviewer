//! Runs the review with Hermes Agent (https://github.com/NousResearch/hermes-agent) against a
//! model on OpenRouter, as an alternative to Claude Code.
//!
//! Hermes has no structured-output mode, so the review schema goes in the prompt and the JSON is
//! pulled out of the final answer. Its one-shot mode exits 0 even when the model call fails, so
//! success is read from the --usage-file report instead.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex_lite::Regex;
use serde_json::Value;

use crate::claude::{AgentRun, SYSTEM_PROMPT, child_env, exit_label, non_empty, review_schema, validate_review};
use crate::env::Env;
use crate::process::{ProcessOptions, run_process};
use crate::text::{head, tail};

pub const DEFAULT_HERMES_MODEL: &str = "anthropic/claude-opus-5.5";

/// The prompt goes on the command line (`-z`), and Linux caps one argument at 128 KiB; diffs
/// larger than this are written to a file the agent reads instead.
pub const MAX_HERMES_INLINE_DIFF_BYTES: usize = 80_000;

#[derive(Debug, Clone, Default)]
pub struct HermesOptions {
    pub bin: String,
    pub cwd: PathBuf,
    pub prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub extra_instructions: Option<String>,
    pub timeout: Duration,
}

pub fn build_hermes_prompt(prompt: &str, extra_instructions: Option<&str>) -> String {
    let system = SYSTEM_PROMPT
        .replacen("use Read, Grep and Glob to look at", "use the read_file and search_files tools to look at", 1)
        .replacen("You cannot run code.", "You cannot run code. Do not create, edit or delete any files.", 1);
    let mut parts = vec![system];
    if let Some(extra) = extra_instructions {
        parts.push(format!("Additional review instructions from the repository owner:\n{extra}"));
    }
    parts.push(format!(
        "Output format: your final answer must be a single JSON object matching this JSON Schema, and nothing else (no prose before or after it; a ```json fence is fine):\n{}",
        review_schema()
    ));
    parts.push("---".to_string());
    parts.push(prompt.to_string());
    parts.join("\n\n")
}

pub fn build_hermes_args(options: &HermesOptions, usage_file: &str) -> Vec<String> {
    let model = options.model.as_deref().filter(|m| !m.is_empty()).unwrap_or(DEFAULT_HERMES_MODEL);
    [
        "-z",
        &build_hermes_prompt(&options.prompt, options.extra_instructions.as_deref()),
        "--usage-file",
        usage_file,
        "--provider",
        "openrouter",
        "-m",
        model,
        // File tools only: no terminal, web, browser, code execution or delegation.
        "-t",
        "file",
        // Don't load AGENTS.md, SOUL.md, .cursorrules etc. from the PR's checkout into the prompt.
        "--ignore-rules",
    ]
    .map(str::to_string)
    .into()
}

/// Hermes config for the run; the home dir is fresh, so nothing else is loaded.
pub fn hermes_config(effort: Option<&str>) -> String {
    let mut lines = vec!["agent:".to_string(), "  max_turns: 60".to_string()];
    if let Some(effort) = effort {
        lines.push(format!("  reasoning_effort: {}", Value::from(effort)));
    }
    format!("{}\n", lines.join("\n"))
}

pub fn run_hermes(options: &HermesOptions, env: &Env) -> Result<AgentRun> {
    if env.get("OPENROUTER_API_KEY").is_none_or(str::is_empty) {
        bail!("No OpenRouter API key: pass `openrouter-api-key` when `agent` is hermes");
    }
    // A throwaway home (no user config, memory, skills, plugins or MCP servers), deleted on drop.
    let home = tempfile::Builder::new().prefix("hermes-home-").tempdir().context("creating the Hermes home")?;
    std::fs::write(home.path().join("config.yaml"), hermes_config(options.effort.as_deref()))?;
    let usage_file = home.path().join("usage.json");

    let mut env = child_env(env);
    env.retain(|key| !["ANTHROPIC_", "CLAUDE_CODE_", "HERMES_"].iter().any(|prefix| key.starts_with(prefix)));
    env.insert("HOME", home.path());
    env.insert("HERMES_HOME", home.path());
    // File writes are confined to the checkout, which is discarded after the run.
    env.insert("HERMES_WRITE_SAFE_ROOT", &options.cwd);

    let result = run_process(&ProcessOptions {
        bin: options.bin.clone(),
        args: build_hermes_args(options, &usage_file.to_string_lossy()),
        cwd: options.cwd.clone(),
        env,
        stdin: String::new(),
        timeout: options.timeout,
        name: "Hermes",
    })?;
    let usage = std::fs::read_to_string(&usage_file).ok().and_then(|text| serde_json::from_str(&text).ok());
    parse_hermes_output(&result.stdout, result.exit_code, &result.stderr, usage.as_ref())
}

/// The JSON object in the model's answer: the whole text, a fenced block, or the outermost braces.
pub fn extract_json(text: &str) -> Option<Value> {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"```(?:json)?\s*\n([\s\S]*?)\n\s*```").unwrap());
    let mut candidates = vec![text.trim()];
    candidates.extend(FENCE.captures_iter(text).filter_map(|c| c.get(1)).map(|m| m.as_str().trim()));
    if let (Some(first), Some(last)) = (text.find('{'), text.rfind('}'))
        && last > first
    {
        candidates.push(&text[first..=last]);
    }
    candidates
        .into_iter()
        .filter_map(|candidate| serde_json::from_str::<Value>(candidate).ok())
        .find(|value| value.is_object() || value.is_array())
}

pub fn parse_hermes_output(
    stdout: &str,
    exit_code: Option<i32>,
    stderr: &str,
    usage: Option<&Value>,
) -> Result<AgentRun> {
    let tail_text = format!("stderr: {} stdout: {}", non_empty(tail(stderr, 1000)), non_empty(head(stdout, 1000)));
    let field = |key: &str| usage.and_then(|u| u.get(key));
    let failed = field("failed").is_some_and(|f| f.as_bool() == Some(true));
    if exit_code != Some(0) || failed {
        let reported = if failed { ", run reported failed" } else { "" };
        bail!("Hermes failed (exit {}{reported}). {tail_text}", exit_label(exit_code));
    }
    let Some(structured) = extract_json(stdout) else { bail!("Hermes returned no JSON review. {tail_text}") };
    let cost_known = field("cost_status").and_then(Value::as_str) != Some("unknown");
    Ok(AgentRun {
        review: validate_review(&structured)?,
        cost_usd: field("estimated_cost_usd").and_then(Value::as_f64).filter(|_| cost_known),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_review() -> Value {
        json!({ "rating": 4, "verdict": "approve", "summary": "ok", "comments": [] })
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> &'a str {
        &args[args.iter().position(|a| a == flag).unwrap() + 1]
    }

    #[test]
    fn args_run_one_shot_on_openrouter_with_file_tools_only() {
        let args =
            build_hermes_args(&HermesOptions { prompt: "Review #7".into(), ..Default::default() }, "/h/usage.json");
        assert_eq!(value_after(&args, "--provider"), "openrouter");
        assert_eq!(value_after(&args, "-m"), DEFAULT_HERMES_MODEL);
        assert_eq!(value_after(&args, "-t"), "file");
        assert_eq!(value_after(&args, "--usage-file"), "/h/usage.json");
        assert!(args.iter().any(|a| a == "--ignore-rules"));
        assert!(value_after(&args, "-z").ends_with("Review #7"));
    }

    #[test]
    fn args_use_the_given_model() {
        let args = build_hermes_args(&HermesOptions { model: Some("openai/gpt-5".into()), ..Default::default() }, "u");
        assert_eq!(value_after(&args, "-m"), "openai/gpt-5");
    }

    #[test]
    fn prompt_carries_the_instructions_schema_and_owner_instructions() {
        let prompt = build_hermes_prompt("Review #7", Some("We use tabs."));
        assert!(prompt.contains("expert code reviewer"));
        assert!(prompt.contains("read_file and search_files"));
        assert!(prompt.contains(r#""required":["rating","verdict","summary","comments"]"#));
        assert!(prompt.find("We use tabs.").unwrap() < prompt.find("Review #7").unwrap());
    }

    #[test]
    fn config_sets_the_reasoning_effort_when_given() {
        assert!(hermes_config(Some("high")).contains(r#"reasoning_effort: "high""#));
        assert!(!hermes_config(None).contains("reasoning_effort"));
    }

    #[test]
    fn extracts_bare_fenced_and_wrapped_json() {
        let review = valid_review();
        assert_eq!(extract_json(&review.to_string()), Some(review.clone()));
        assert_eq!(extract_json(&format!("Here it is:\n```json\n{review}\n```\n")), Some(review.clone()));
        assert_eq!(extract_json(&format!("Review: {review} done.")), Some(review.clone()));
        assert_eq!(extract_json("no json here"), None);
    }

    #[test]
    fn parse_reads_the_review_and_cost() {
        let usage = json!({ "estimated_cost_usd": 0.3, "api_calls": 5, "failed": false });
        let run = parse_hermes_output(&valid_review().to_string(), Some(0), "", Some(&usage)).unwrap();
        assert_eq!(run.review.rating, 4);
        assert_eq!(run.cost_usd, Some(0.3));
    }

    #[test]
    fn parse_leaves_the_cost_out_when_hermes_does_not_know_it() {
        let usage = json!({ "estimated_cost_usd": 0, "cost_status": "unknown" });
        let run = parse_hermes_output(&valid_review().to_string(), Some(0), "", Some(&usage)).unwrap();
        assert_eq!(run.cost_usd, None);
    }

    #[test]
    fn parse_fails_when_the_run_failed_even_though_hermes_exited_0() {
        let error =
            parse_hermes_output("", Some(0), "API call failed after 3 retries", Some(&json!({ "failed": true })))
                .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("run reported failed") && message.contains("API call failed"), "{message}");
        let error = parse_hermes_output("", Some(1), "boom", None).unwrap_err();
        assert!(error.to_string().contains("exit 1"), "{error}");
    }

    #[test]
    fn parse_fails_when_the_answer_holds_no_review() {
        let error = parse_hermes_output("I could not review this.", Some(0), "", Some(&json!({ "failed": false })))
            .unwrap_err();
        assert!(error.to_string().contains("no JSON review"), "{error}");
    }
}

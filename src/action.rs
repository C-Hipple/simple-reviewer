//! GitHub Actions entry point. Runs inside the target repository's CI on a pull request:
//! reviews the PR head with Claude Code or with the built-in agent harness, posts inline
//! comments plus one summary comment that is updated in place on every push, and fails the job
//! when the review finds blocking problems, so a required status check keeps the PR from merging.
//!
//! Inputs arrive as REVIEWER_* environment variables set by action.yml.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::builtin::{self, BuiltinOptions, Provider};
use crate::claude::{self, AgentRun, Comment, PromptInput, Review, RunOptions};
use crate::diff::{annotate_diff, index_diff};
use crate::env::Env;
use crate::git::{self, Checkout};
use crate::github::{GitHubClient, GitHubError, NewReview, PullRequest};
use crate::review::{BodyOptions, Gate, build_review_body, evaluate_gate, place_comments, stars};
use crate::text::head;

const MARKER: &str = "<!-- simple-reviewer:summary -->";
const MAX_INLINE_DIFF_CHARS: usize = 200_000;
/// Credentials the reviewer must never echo into a PR comment, even if a prompt injection asks.
const CREDENTIAL_VARS: [&str; 3] = ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "OPENROUTER_API_KEY"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    /// Claude Code, run as a CLI.
    Claude,
    /// The built-in agent harness (src/harness), calling the provider's API directly.
    Builtin,
}

#[derive(Debug)]
pub struct Inputs {
    pub agent: Agent,
    /// Where the built-in agent's model runs (unused by Claude Code).
    pub provider: Provider,
    pub token: String,
    pub repo: String,
    pub api_url: String,
    pub run_url: Option<String>,
    pub claude_bin: String,
    pub model: String,
    pub effort: String,
    pub max_budget_usd: Option<String>,
    pub timeout: Duration,
    pub instructions: Option<String>,
    pub min_rating: u8,
    pub blocking: bool,
    pub review_drafts: bool,
    pub checkout: bool,
    pub pr_number: Option<u64>,
    pub work_root: PathBuf,
    /// Notes about the inputs (such as a deprecated value) to show as warnings.
    pub warnings: Vec<String>,
}

impl Inputs {
    /// How the reviewer is named in comments, annotations and logs: Claude Code, or the model
    /// the built-in agent runs.
    pub fn reviewer_name(&self) -> &str {
        match self.agent {
            Agent::Claude => "Claude Code",
            Agent::Builtin => &self.model,
        }
    }
}

/// A variable's value, trimmed, or None when it is unset or blank.
fn var<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).map(str::trim).filter(|v| !v.is_empty())
}

fn flag(env: &Env, name: &str, fallback: bool) -> bool {
    var(env, name).map_or(fallback, |v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// The leading integer of `value`, like JavaScript's parseInt: "20", "+3" and "20min" all parse.
fn parse_int(value: &str) -> Option<i64> {
    let (negative, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let n: i64 = digits[..end].parse().ok()?;
    Some(if negative { -n } else { n })
}

fn int(env: &Env, name: &str, fallback: i64) -> Result<i64> {
    match var(env, name) {
        None => Ok(fallback),
        Some(value) => parse_int(value).with_context(|| format!("{name} must be an integer, got \"{value}\"")),
    }
}

pub fn read_inputs(env: &Env) -> Result<Inputs> {
    let Some(token) = var(env, "REVIEWER_GITHUB_TOKEN").or_else(|| var(env, "GITHUB_TOKEN")) else {
        bail!("No GitHub token: pass `github-token` (defaults to github.token)");
    };
    let Some(repo) = var(env, "GITHUB_REPOSITORY") else {
        bail!("GITHUB_REPOSITORY is not set; this entry point runs inside GitHub Actions");
    };
    let min_rating = int(env, "REVIEWER_MIN_RATING", 4)?;
    if !(1..=5).contains(&min_rating) {
        bail!("min-rating must be between 1 and 5");
    }
    let mut warnings = Vec::new();
    let agent_input = var(env, "REVIEWER_AGENT").unwrap_or("claude").to_lowercase();
    let agent = match agent_input.as_str() {
        "claude" => Agent::Claude,
        "builtin" => Agent::Builtin,
        "hermes" => {
            warnings.push(
                "`agent: hermes` is deprecated: the built-in agent now runs OpenRouter models without Hermes. Use `agent: builtin` (with `provider: openrouter` unless the model is an OpenRouter slug)."
                    .to_string(),
            );
            Agent::Builtin
        }
        other => bail!("agent must be claude or builtin, got \"{other}\""),
    };
    let model = var(env, "REVIEWER_MODEL");
    let provider = match var(env, "REVIEWER_PROVIDER") {
        Some(name) => Provider::parse(name)
            .with_context(|| format!("provider must be anthropic or openrouter, got \"{}\"", name.to_lowercase()))?,
        // Hermes always ran on OpenRouter.
        None if agent_input == "hermes" => Provider::OpenRouter,
        None => infer_provider(model, env),
    };
    let timeout_minutes = int(env, "REVIEWER_TIMEOUT_MINUTES", 20)?;
    let run_url = match (var(env, "GITHUB_SERVER_URL"), var(env, "GITHUB_RUN_ID")) {
        (Some(server), Some(run_id)) => Some(format!("{server}/{repo}/actions/runs/{run_id}")),
        _ => None,
    };
    let default_model = match agent {
        Agent::Claude => "claude-opus-5-5",
        Agent::Builtin => provider.default_model(),
    };
    Ok(Inputs {
        agent,
        provider,
        token: token.to_string(),
        repo: repo.to_string(),
        api_url: var(env, "GITHUB_API_URL").unwrap_or("https://api.github.com").trim_end_matches('/').to_string(),
        run_url,
        claude_bin: var(env, "REVIEWER_CLAUDE_BIN").unwrap_or("claude").to_string(),
        model: model.unwrap_or(default_model).to_string(),
        effort: var(env, "REVIEWER_EFFORT").unwrap_or("high").to_string(),
        max_budget_usd: var(env, "REVIEWER_MAX_BUDGET_USD").map(str::to_string),
        timeout: Duration::from_secs(u64::try_from(timeout_minutes).unwrap_or(0).saturating_mul(60)),
        instructions: var(env, "REVIEWER_INSTRUCTIONS").map(str::to_string),
        min_rating: min_rating as u8,
        blocking: flag(env, "REVIEWER_BLOCKING", true),
        review_drafts: flag(env, "REVIEWER_REVIEW_DRAFTS", false),
        checkout: flag(env, "REVIEWER_CHECKOUT", true),
        pr_number: var(env, "REVIEWER_PR_NUMBER")
            .and_then(parse_int)
            .and_then(|n| u64::try_from(n).ok())
            .filter(|&n| n > 0),
        work_root: var(env, "RUNNER_TEMP").map_or_else(std::env::temp_dir, PathBuf::from),
        warnings,
    })
}

/// The built-in agent's provider when none is given: OpenRouter for an OpenRouter slug
/// (`vendor/model`), the Claude API for any other model name, and otherwise whichever of the
/// two has a key (the Claude API when both do).
fn infer_provider(model: Option<&str>, env: &Env) -> Provider {
    match model {
        Some(model) if model.contains('/') => Provider::OpenRouter,
        Some(_) => Provider::Anthropic,
        None if var(env, "ANTHROPIC_API_KEY").is_none() && var(env, "OPENROUTER_API_KEY").is_some() => {
            Provider::OpenRouter
        }
        None => Provider::Anthropic,
    }
}

/// `max-budget-usd` as a number, for the built-in agent (Claude Code checks it itself).
fn budget(value: Option<&str>) -> Result<Option<f64>> {
    let Some(value) = value else { return Ok(None) };
    match value.trim().trim_start_matches('$').parse::<f64>() {
        Ok(budget) if budget.is_finite() && budget > 0.0 => Ok(Some(budget)),
        _ => bail!("max-budget-usd must be a positive number of dollars, got \"{value}\""),
    }
}

/// The PR this run is about: the `pr-number` input, or the pull_request event's.
fn find_pr_number(inputs: &Inputs, env: &Env) -> Result<Option<u64>> {
    if inputs.pr_number.is_some() {
        return Ok(inputs.pr_number);
    }
    let Some(event_path) = var(env, "GITHUB_EVENT_PATH") else { return Ok(None) };
    let text = fs::read_to_string(event_path).with_context(|| format!("reading the event file {event_path}"))?;
    let event: Value = serde_json::from_str(&text).with_context(|| format!("parsing the event file {event_path}"))?;
    Ok(event.pointer("/pull_request/number").and_then(Value::as_u64))
}

// --- Workflow commands (https://docs.github.com/actions/reference/workflow-commands) ---

fn escape_data(value: &str) -> String {
    value.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A")
}

fn escape_property(value: &str) -> String {
    escape_data(value).replace(':', "%3A").replace(',', "%2C")
}

pub fn command(name: &str, message: &str, properties: &[(&str, String)]) {
    let props: Vec<String> =
        properties.iter().map(|(key, value)| format!("{key}={}", escape_property(value))).collect();
    let props = if props.is_empty() { String::new() } else { format!(" {}", props.join(",")) };
    println!("::{name}{props}::{}", escape_data(message));
}

fn append_to(env: &Env, variable: &str, text: &str) -> Result<()> {
    let Some(file) = var(env, variable) else { return Ok(()) };
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .with_context(|| format!("writing {variable} ({file})"))
}

fn set_outputs(env: &Env, outputs: &[(&str, Option<String>)]) -> Result<()> {
    let lines: String =
        outputs.iter().filter_map(|(key, value)| Some(format!("{key}={}\n", value.as_ref()?))).collect();
    append_to(env, "GITHUB_OUTPUT", &lines)
}

fn write_step_summary(env: &Env, markdown: &str) -> Result<()> {
    append_to(env, "GITHUB_STEP_SUMMARY", &format!("{markdown}\n"))
}

// --- Summary comment ---

pub fn gate_status(gate: &Gate, blocking: bool) -> String {
    if gate.passed {
        return "✅ **Passed**: no blocking issues found.".to_string();
    }
    let why = gate.reasons.join("; ");
    if blocking {
        format!("🛑 **Blocking**: {why}. This check fails until it is fixed.")
    } else {
        format!("⚠️ **Issues found**: {why}.")
    }
}

fn summary_footer(name: &str, sha: &str, run_url: Option<&str>) -> String {
    let run = run_url.map(|url| format!(" · [workflow run]({url})")).unwrap_or_default();
    format!("<sub>{name} review of {}{run}. Updated on every push; re-run the job to review again.</sub>", head(sha, 7))
}

/// Create the summary comment, or edit the one an earlier run left.
fn upsert_summary(gh: &GitHubClient, repo: &str, number: u64, body: &str) -> Result<String, GitHubError> {
    let text = format!("{MARKER}\n{body}");
    let comments = gh.list_issue_comments(repo, number)?;
    let existing = comments.iter().rev().find(|c| {
        c.body.as_deref().is_some_and(|b| b.contains(MARKER))
            && c.user.as_ref().and_then(|u| u.kind.as_deref()) == Some("Bot")
    });
    if let Some(existing) = existing {
        match gh.update_issue_comment(repo, existing.id, &text) {
            Ok(comment) => return Ok(comment.html_url),
            // The earlier summary was posted by a different identity (e.g. github-actions before
            // switching to an App token), which this token can't edit: start a new one.
            Err(error) if error.is_forbidden() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(gh.create_issue_comment(repo, number, &text)?.html_url)
}

fn try_upsert_summary(gh: &GitHubClient, repo: &str, number: u64, body: &str) -> Option<String> {
    upsert_summary(gh, repo, number, body)
        .inspect_err(|error| {
            command("warning", &format!("Could not post the summary comment ({})", permission_hint(error)), &[])
        })
        .ok()
}

fn permission_hint(error: &GitHubError) -> String {
    let message = error.to_string();
    if error.is_forbidden() {
        return format!(
            "{}. The job needs `permissions: pull-requests: write`; PRs from forks get a read-only token",
            head(&message, 200)
        );
    }
    head(&message, 500).to_string()
}

/// Error annotations for blocking findings, so they show on the check run and in "Files changed".
fn annotate(name: &str, comments: &[Comment]) {
    for c in comments.iter().filter(|c| c.severity.is_blocking()) {
        let mut props = vec![("title", format!("{name}: {}", c.severity.as_str())), ("file", c.path.clone())];
        match c.start_line {
            Some(start) => props.extend([("line", start.to_string()), ("endLine", c.line.to_string())]),
            None => props.push(("line", c.line.to_string())),
        }
        command("error", head(c.body.trim(), 4000), &props);
    }
}

// --- Secrets ---

fn secrets(inputs: &Inputs, env: &Env) -> Vec<String> {
    std::iter::once(inputs.token.as_str())
        .chain(CREDENTIAL_VARS.iter().filter_map(|key| env.get(key)))
        .filter(|value| value.chars().count() >= 8)
        .map(str::to_string)
        .collect()
}

pub fn redact(text: &str, values: &[String]) -> String {
    values.iter().fold(text.to_string(), |out, value| out.replace(value.as_str(), "[redacted]"))
}

pub fn redact_review(review: Review, values: &[String]) -> Review {
    if values.is_empty() {
        return review;
    }
    Review {
        summary: redact(&review.summary, values),
        comments: review
            .comments
            .into_iter()
            .map(|c| Comment { path: redact(&c.path, values), body: redact(&c.body, values), ..c })
            .collect(),
        ..review
    }
}

// --- Main ---

struct Outcome {
    run: AgentRun,
    diff: String,
}

fn create_dir(dir: &Path) -> Result<()> {
    fs::create_dir(dir).with_context(|| format!("creating {}", dir.display()))
}

fn review(inputs: &Inputs, env: &Env, gh: &GitHubClient, pr: &PullRequest, work_dir: &Path) -> Result<Option<Outcome>> {
    let repo = inputs.repo.as_str();
    let name = inputs.reviewer_name();
    let diff = gh.get_pull_diff(repo, pr.number)?;
    if diff.trim().is_empty() {
        return Ok(None);
    }
    let annotated = annotate_diff(&diff);

    let repo_dir = work_dir.join("repo");
    create_dir(&repo_dir)?;
    let mut has_checkout = false;
    if inputs.checkout {
        let checkout = Checkout {
            dir: &repo_dir,
            clone_url: &pr.base.repo.clone_url,
            sha: &pr.head.sha,
            fallback_ref: &format!("refs/pull/{}/head", pr.number),
            token: &inputs.token,
        };
        match git::checkout_commit(&checkout, env) {
            Ok(()) => has_checkout = true,
            Err(error) => {
                command("warning", &format!("Checkout failed, reviewing from the diff alone: {error:#}"), &[]);
                match fs::remove_dir_all(&repo_dir) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                    _ => create_dir(&repo_dir)?,
                }
            }
        }
    }

    let mut diff_file = None;
    let mut add_dirs = Vec::new();
    if annotated.chars().count() > MAX_INLINE_DIFF_CHARS {
        let meta_dir = work_dir.join("meta");
        create_dir(&meta_dir)?;
        let file = meta_dir.join("pr.diff");
        fs::write(&file, &annotated).with_context(|| format!("writing {}", file.display()))?;
        diff_file = Some(file);
        add_dirs.push(meta_dir);
    }

    println!("Reviewing {repo}#{} at {} with {name} ({})…", pr.number, head(&pr.head.sha, 7), inputs.model);
    let prompt = claude::build_prompt(&PromptInput {
        repo,
        number: pr.number,
        title: &pr.title,
        body: pr.body.as_deref(),
        author: pr.user.as_ref().map(|u| u.login.as_str()),
        base_ref: &pr.base.ref_name,
        head_ref: &pr.head.ref_name,
        head_sha: &pr.head.sha,
        annotated_diff: &annotated,
        diff_file: diff_file.as_deref(),
        has_checkout,
    });
    let run = match inputs.agent {
        Agent::Builtin => {
            let options = BuiltinOptions {
                provider: inputs.provider,
                model: inputs.model.clone(),
                effort: Some(inputs.effort.clone()),
                cwd: repo_dir,
                read_dirs: add_dirs,
                prompt,
                extra_instructions: inputs.instructions.clone(),
                timeout: inputs.timeout,
                max_budget_usd: budget(inputs.max_budget_usd.as_deref())?,
            };
            builtin::run_builtin(&options, env)?
        }
        Agent::Claude => {
            let options = RunOptions {
                bin: inputs.claude_bin.clone(),
                cwd: repo_dir,
                prompt,
                model: Some(inputs.model.clone()),
                effort: Some(inputs.effort.clone()),
                max_budget_usd: inputs.max_budget_usd.clone(),
                extra_instructions: inputs.instructions.clone(),
                add_dirs,
                timeout: inputs.timeout,
            };
            claude::run_claude(&options, env)?
        }
    };
    let review = redact_review(run.review, &secrets(inputs, env));
    Ok(Some(Outcome { run: AgentRun { review, ..run }, diff }))
}

fn publish(
    inputs: &Inputs,
    env: &Env,
    gh: &GitHubClient,
    pr: &PullRequest,
    result: &Review,
    diff: &str,
    gate: &Gate,
) -> Result<Option<String>> {
    let repo = inputs.repo.as_str();
    let name = inputs.reviewer_name();
    let sha = pr.head.sha.as_str();
    let status = gate_status(gate, inputs.blocking);
    let footer = summary_footer(name, sha, inputs.run_url.as_deref());
    let mut placement = place_comments(&result.comments, &index_diff(diff));

    if !placement.inline.is_empty() {
        let body = format!(
            "**{name}** left {} inline comment(s) on {}: {} ({}/5). See the summary comment for the overall verdict.",
            placement.inline.len(),
            head(sha, 7),
            stars(result.rating),
            result.rating
        );
        let review = NewReview { commit_id: sha, event: "COMMENT", body: &body, comments: &placement.inline };
        if let Err(error) = gh.create_review(repo, pr.number, &review) {
            if error.status == Some(422) {
                // GitHub rejects the whole review if one comment can't be placed; keep them all in the summary.
                command(
                    "warning",
                    &format!("Inline comments rejected ({}); moving them to the summary", head(&error.body, 200)),
                    &[],
                );
            } else {
                command("warning", &format!("Could not post inline comments ({})", permission_hint(&error)), &[]);
            }
            placement.inline.clear();
            placement.unplaced = result.comments.clone();
        }
    }

    let body = build_review_body(
        result,
        &BodyOptions { name, status: &status, unplaced: &placement.unplaced, footer: &footer },
    );
    write_step_summary(env, &body)?;
    Ok(try_upsert_summary(gh, repo, pr.number, &body))
}

pub fn main() -> Result<u8> {
    let mut env = Env::from_process();
    // An empty secret is passed through as an empty variable; don't let it shadow a stored login.
    for key in CREDENTIAL_VARS {
        if env.get(key).is_some_and(|v| v.trim().is_empty()) {
            env.remove(key);
        }
    }
    let inputs = read_inputs(&env)?;
    for warning in &inputs.warnings {
        command("warning", warning, &[]);
    }
    let name = inputs.reviewer_name();
    let Some(number) = find_pr_number(&inputs, &env)? else {
        command("notice", "Not a pull request event and no `pr-number` given; nothing to review.", &[]);
        return Ok(0);
    };

    let gh = GitHubClient::new(&inputs.api_url, &inputs.token);
    let pr = gh.get_pull(&inputs.repo, number)?;
    if pr.state != "open" {
        command("notice", &format!("#{number} is {}; skipping review.", pr.state), &[]);
        return Ok(0);
    }
    if pr.draft == Some(true) && !inputs.review_drafts {
        command("notice", &format!("#{number} is a draft; it will be reviewed when marked ready for review."), &[]);
        return Ok(0);
    }

    fs::create_dir_all(&inputs.work_root).with_context(|| format!("creating {}", inputs.work_root.display()))?;
    // Deleted when it goes out of scope, however the review ends.
    let work_dir = tempfile::Builder::new()
        .prefix("simple-reviewer-")
        .tempdir_in(&inputs.work_root)
        .with_context(|| format!("creating a work directory in {}", inputs.work_root.display()))?;

    let outcome = match review(&inputs, &env, &gh, &pr, work_dir.path()) {
        Ok(outcome) => outcome,
        Err(error) => {
            let message = redact(&format!("{error:#}"), &secrets(&inputs, &env));
            command("error", &format!("{name} review failed: {message}"), &[]);
            let body = format!(
                "### {name} review\n\n❌ **The review could not run** on {}. See the workflow log for details; re-run the job to try again.\n\n{}",
                head(&pr.head.sha, 7),
                summary_footer(name, &pr.head.sha, inputs.run_url.as_deref())
            );
            try_upsert_summary(&gh, &inputs.repo, number, &body);
            return Ok(1);
        }
    };
    let Some(Outcome { run, diff }) = outcome else {
        command("notice", &format!("#{number} has no changes to review."), &[]);
        return Ok(0);
    };

    let gate = evaluate_gate(&run.review, inputs.min_rating);
    annotate(name, &run.review.comments);
    let summary_url = publish(&inputs, &env, &gh, &pr, &run.review, &diff, &gate)?;
    set_outputs(
        &env,
        &[
            ("rating", Some(run.review.rating.to_string())),
            ("verdict", Some(run.review.verdict.as_str().to_string())),
            ("passed", Some(gate.passed.to_string())),
            ("cost-usd", run.cost_usd.map(|c| c.to_string())),
            ("summary-url", summary_url),
        ],
    )?;

    let cost = run.cost_usd.map(|c| format!(" (${c:.2})")).unwrap_or_default();
    println!(
        "Rating {}/5, verdict {}, {} comment(s){cost}.",
        run.review.rating,
        run.review.verdict.as_str(),
        run.review.comments.len()
    );
    if gate.passed {
        return Ok(0);
    }
    let reason = format!("{name} review: {}", gate.reasons.join("; "));
    if !inputs.blocking {
        command("warning", &reason, &[]);
        return Ok(0);
    }
    command("error", &reason, &[]);
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> Env {
        vars.iter().copied().collect()
    }

    const BASE: [(&str, &str); 2] = [("REVIEWER_GITHUB_TOKEN", "t"), ("GITHUB_REPOSITORY", "o/r")];

    #[test]
    fn reads_inputs_with_defaults() {
        let inputs = read_inputs(&env(&BASE)).unwrap();
        assert_eq!(inputs.agent, Agent::Claude);
        assert_eq!(inputs.model, "claude-opus-5-5");
        assert_eq!(inputs.effort, "high");
        assert_eq!(inputs.min_rating, 4);
        assert_eq!(inputs.timeout, Duration::from_secs(20 * 60));
        assert!(inputs.blocking && inputs.checkout && !inputs.review_drafts);
        assert_eq!(inputs.api_url, "https://api.github.com");
        assert_eq!(inputs.run_url, None);
    }

    #[test]
    fn reads_inputs_for_the_builtin_agent() {
        let vars = [
            BASE[0],
            BASE[1],
            ("REVIEWER_AGENT", " Builtin "),
            ("REVIEWER_BLOCKING", "FALSE"),
            ("REVIEWER_PR_NUMBER", "12"),
        ];
        let inputs = read_inputs(&env(&vars)).unwrap();
        assert_eq!(inputs.agent, Agent::Builtin);
        assert_eq!(inputs.provider, Provider::Anthropic);
        assert_eq!(inputs.model, "claude-opus-5-5");
        assert_eq!(inputs.reviewer_name(), "claude-opus-5-5");
        assert!(!inputs.blocking);
        assert_eq!(inputs.pr_number, Some(12));
        assert!(inputs.warnings.is_empty());
    }

    #[test]
    fn infers_the_provider_from_the_model_or_the_keys() {
        let provider = |extra: &[(&str, &str)]| {
            let mut vars = vec![BASE[0], BASE[1], ("REVIEWER_AGENT", "builtin")];
            vars.extend_from_slice(extra);
            let inputs = read_inputs(&env(&vars)).unwrap();
            (inputs.provider, inputs.model)
        };
        let openrouter = |model: &str| (Provider::OpenRouter, model.to_string());
        let anthropic = |model: &str| (Provider::Anthropic, model.to_string());
        assert_eq!(provider(&[("REVIEWER_MODEL", "openai/gpt-5.5")]), openrouter("openai/gpt-5.5"));
        assert_eq!(provider(&[("REVIEWER_MODEL", "claude-sonnet-5-5")]), anthropic("claude-sonnet-5-5"));
        assert_eq!(provider(&[("OPENROUTER_API_KEY", "k")]), openrouter("anthropic/claude-opus-5.5"));
        assert_eq!(provider(&[("OPENROUTER_API_KEY", "k"), ("ANTHROPIC_API_KEY", "k")]), anthropic("claude-opus-5-5"));
        assert_eq!(
            provider(&[("REVIEWER_PROVIDER", "OpenRouter"), ("REVIEWER_MODEL", "some-model")]),
            openrouter("some-model")
        );
    }

    #[test]
    fn treats_hermes_as_the_builtin_agent_on_openrouter() {
        let inputs = read_inputs(&env(&[BASE[0], BASE[1], ("REVIEWER_AGENT", "hermes")])).unwrap();
        assert_eq!((inputs.agent, inputs.provider), (Agent::Builtin, Provider::OpenRouter));
        assert_eq!(inputs.model, "anthropic/claude-opus-5.5");
        assert!(inputs.warnings[0].contains("`agent: hermes` is deprecated"));
    }

    #[test]
    fn rejects_bad_inputs() {
        let error = |extra: (&str, &str)| read_inputs(&env(&[BASE[0], BASE[1], extra])).unwrap_err().to_string();
        assert_eq!(error(("REVIEWER_MIN_RATING", "6")), "min-rating must be between 1 and 5");
        assert_eq!(error(("REVIEWER_MIN_RATING", "four")), "REVIEWER_MIN_RATING must be an integer, got \"four\"");
        assert_eq!(error(("REVIEWER_AGENT", "gpt")), "agent must be claude or builtin, got \"gpt\"");
        assert_eq!(error(("REVIEWER_PROVIDER", "OpenAI")), "provider must be anthropic or openrouter, got \"openai\"");
        assert!(read_inputs(&env(&[BASE[1]])).unwrap_err().to_string().starts_with("No GitHub token"));
    }

    #[test]
    fn parses_the_budget() {
        assert_eq!(budget(None).unwrap(), None);
        assert_eq!(budget(Some(" $2.50 ")).unwrap(), Some(2.5));
        for bad in ["0", "-1", "lots", "NaN"] {
            assert!(budget(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn escapes_workflow_commands() {
        assert_eq!(escape_data("50%\r\ndone"), "50%25%0D%0Adone");
        assert_eq!(escape_property("a: b, c"), "a%3A b%2C c");
    }

    #[test]
    fn redacts_secrets_from_the_review() {
        let review = Review {
            rating: 3,
            verdict: claude::Verdict::Comment,
            summary: "token ghs_secret123 leaked".into(),
            comments: vec![Comment {
                path: "a".into(),
                line: 1,
                start_line: None,
                side: claude::Side::Right,
                severity: claude::Severity::Minor,
                body: "ghs_secret123ghs_secret123".into(),
            }],
        };
        let redacted = redact_review(review, &["ghs_secret123".to_string()]);
        assert_eq!(redacted.summary, "token [redacted] leaked");
        assert_eq!(redacted.comments[0].body, "[redacted][redacted]");
    }

    #[test]
    fn describes_the_gate() {
        let failed = Gate { passed: false, reasons: vec!["rating 2/5 is below the required 4/5".into()] };
        assert!(gate_status(&failed, true).starts_with("🛑 **Blocking**: rating 2/5"));
        assert!(gate_status(&failed, false).starts_with("⚠️ **Issues found**"));
        assert!(gate_status(&Gate { passed: true, reasons: vec![] }, true).contains("Passed"));
    }
}

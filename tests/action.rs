//! End to end: runs the built binary the way action.yml does, against a fake GitHub API, the
//! fake claude and hermes CLIs in tests/fixtures, and a real local git repository.
#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_actions_token";
const MARKER: &str = "<!-- simple-reviewer:summary -->";
const DIFF: &str = "diff --git a/hello.txt b/hello.txt
--- a/hello.txt
+++ b/hello.txt
@@ -1 +1,2 @@
 hello
+world
";

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    path: String,
    body: Value,
}

#[derive(Default)]
struct Setup {
    draft: bool,
    existing_comments: Vec<Value>,
}

struct RunResult {
    code: i32,
    stdout: String,
    outputs: String,
    summary: String,
}

type Call = HashMap<String, String>;

struct Harness {
    work: TempDir,
    _repo: TempDir,
    head_sha: String,
    github_url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

impl Harness {
    fn new(setup: Setup) -> Self {
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init", "-q"]);
        fs::write(repo.path().join("hello.txt"), "hello\nworld\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "head"]);
        let head_sha = git(repo.path(), &["rev-parse", "HEAD"]);

        let requests = Arc::new(Mutex::new(Vec::new()));
        let github_url =
            start_github(repo.path().to_string_lossy().into_owned(), head_sha.clone(), setup, requests.clone());
        Self { work: TempDir::new().unwrap(), _repo: repo, head_sha, github_url, requests }
    }

    fn log(&self, agent: &str) -> PathBuf {
        self.work.path().join(format!("{agent}.log"))
    }

    fn run(&self, review: Option<Value>, extra_env: &[(&str, &str)]) -> RunResult {
        let work = self.work.path();
        let event_path = work.join("event.json");
        fs::write(&event_path, json!({ "action": "synchronize", "pull_request": { "number": 7 } }).to_string())
            .unwrap();
        let output_file = work.join("output");
        let summary_file = work.join("summary");
        fs::write(&output_file, "").unwrap();
        fs::write(&summary_file, "").unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_simple-reviewer"));
        command.env_clear().current_dir(work);
        for key in ["PATH", "HOME"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_REPOSITORY", "o/r")
            .env("GITHUB_EVENT_NAME", "pull_request")
            .env("GITHUB_EVENT_PATH", &event_path)
            .env("GITHUB_API_URL", &self.github_url)
            .env("GITHUB_SERVER_URL", "https://github.com")
            .env("GITHUB_RUN_ID", "55")
            .env("GITHUB_OUTPUT", &output_file)
            .env("GITHUB_STEP_SUMMARY", &summary_file)
            .env("ACTIONS_RUNTIME_TOKEN", "secret-runtime-token")
            .env("RUNNER_TEMP", work)
            .env("REVIEWER_GITHUB_TOKEN", TOKEN)
            .env("REVIEWER_CLAUDE_BIN", fixture("fake-claude"))
            .env("REVIEWER_HERMES_BIN", fixture("fake-hermes"))
            .env("ANTHROPIC_API_KEY", "sk-test")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "")
            .env("FAKE_CLAUDE_LOG", self.log("claude"))
            .env("FAKE_HERMES_LOG", self.log("hermes"));
        if let Some(review) = review {
            command.env("FAKE_CLAUDE_OUTPUT", review.to_string());
        }
        command.envs(extra_env.iter().copied());
        let output = command.output().expect("the action runs");
        RunResult {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            outputs: fs::read_to_string(&output_file).unwrap(),
            summary: fs::read_to_string(&summary_file).unwrap(),
        }
    }

    /// The fake agent's recorded calls.
    fn calls(&self, agent: &str) -> Vec<Call> {
        let text = fs::read_to_string(self.log(agent)).unwrap_or_default();
        let mut calls: Vec<Call> = Vec::new();
        for line in text.lines() {
            if line == "call" {
                calls.push(Call::new());
            } else if let (Some(call), Some((key, value))) = (calls.last_mut(), line.split_once('=')) {
                call.insert(key.to_string(), value.to_string());
            }
        }
        calls
    }

    /// The arguments of the fake agent's last call.
    fn args(&self, agent: &str) -> Vec<String> {
        let raw = fs::read(self.log(agent).with_extension("log.args")).unwrap();
        let mut args: Vec<String> = raw.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        args.pop(); // after the trailing NUL
        args
    }

    fn posted(&self, method: &str, prefix: &str) -> Vec<Recorded> {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|r| r.method == method && r.path.starts_with(prefix)).cloned().collect()
    }
}

fn value_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    &args[args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("missing {flag} in {args:?}")) + 1]
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

fn start_github(clone_url: String, head_sha: String, setup: Setup, requests: Arc<Mutex<Vec<Recorded>>>) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let method = request.method().as_str().to_string();
            let path = request.url().to_string();
            let header = |name: &str| {
                request
                    .headers()
                    .iter()
                    .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                    .map(|h| h.value.as_str().to_string())
            };
            let (authorization, accept) = (header("Authorization"), header("Accept"));
            let mut text = String::new();
            request.as_reader().read_to_string(&mut text).unwrap();
            let body = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap() };
            requests.lock().unwrap().push(Recorded { method: method.clone(), path: path.clone(), body });

            let json = |status: u16, value: Value| (status, value.to_string(), "application/json");
            let (status, content, content_type) = if authorization.as_deref() != Some(&format!("token {TOKEN}")) {
                json(401, json!({ "message": "bad token" }))
            } else if path == "/repos/o/r/pulls/7" && accept.as_deref() == Some("application/vnd.github.diff") {
                (200, DIFF.to_string(), "text/plain")
            } else if path == "/repos/o/r/pulls/7" {
                json(
                    200,
                    json!({
                        "number": 7,
                        "title": "Add world",
                        "body": "Says hello to the world.",
                        "state": "open",
                        "draft": setup.draft,
                        "html_url": "https://github.com/o/r/pull/7",
                        "user": { "login": "dev" },
                        "head": { "sha": head_sha, "ref": "feature" },
                        "base": { "sha": "base", "ref": "main", "repo": { "full_name": "o/r", "clone_url": clone_url } }
                    }),
                )
            } else if path == "/repos/o/r/pulls/7/reviews" && method == "POST" {
                json(200, json!({ "id": 1, "html_url": "r" }))
            } else if path.starts_with("/repos/o/r/issues/7/comments?") {
                json(200, Value::from(setup.existing_comments.clone()))
            } else if path == "/repos/o/r/issues/7/comments" && method == "POST" {
                json(201, json!({ "id": 9, "html_url": "https://c/new" }))
            } else if path == "/repos/o/r/issues/comments/4" && method == "PATCH" {
                json(403, json!({ "message": "not yours" }))
            } else if path.starts_with("/repos/o/r/issues/comments/") && method == "PATCH" {
                json(200, json!({ "id": 3, "html_url": "https://c/3" }))
            } else {
                json(404, json!({ "message": format!("unexpected {method} {path}") }))
            };
            let content_type = tiny_http::Header::from_bytes("Content-Type", content_type).unwrap();
            let _ = request
                .respond(tiny_http::Response::from_string(content).with_status_code(status).with_header(content_type));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn bot_summary(id: u64, body: &str) -> Value {
    json!({ "id": id, "body": format!("{MARKER}\n{body}"), "html_url": "x", "user": { "login": "github-actions[bot]", "type": "Bot" } })
}

#[test]
fn passes_a_good_pr_and_posts_inline_comments_and_a_summary() {
    let h = Harness::new(Setup::default());
    let result = h.run(
        Some(json!({
            "rating": 5,
            "verdict": "approve",
            "summary": "Adds a second line.",
            "comments": [{ "path": "hello.txt", "line": 2, "side": "RIGHT", "severity": "nit", "body": "Maybe capitalize?" }]
        })),
        &[],
    );
    assert_eq!(result.code, 0, "{}", result.stdout);

    let reviews = h.posted("POST", "/repos/o/r/pulls/7/reviews");
    let review = &reviews[0].body;
    assert_eq!(review["event"], "COMMENT", "never approves with the Actions token");
    assert_eq!(review["commit_id"], h.head_sha.as_str());
    let lines: Vec<&Value> = review["comments"].as_array().unwrap().iter().map(|c| &c["line"]).collect();
    assert_eq!(lines, [&json!(2)]);

    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    let summary = summaries[0].body["body"].as_str().unwrap();
    assert!(summary.starts_with(MARKER));
    assert!(summary.contains("★★★★★ (5/5)"));
    assert!(summary.contains("Passed"));
    assert!(summary.contains("actions/runs/55"));
    assert!(result.summary.contains("Passed"), "job summary is written");
    assert!(has_line(&result.outputs, "passed=true"), "{}", result.outputs);
    assert!(has_line(&result.outputs, "rating=5"));
    assert!(has_line(&result.outputs, "cost-usd=0.42"));
    assert!(has_line(&result.outputs, "summary-url=https://c/new"));

    let calls = h.calls("claude");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["checkedOut"], "true");
    assert_eq!(calls[0]["sawGithubEnv"], "false", "GITHUB_* variables are not passed to Claude");
    assert!(h.args("claude").iter().any(|a| a == "--restricted"));
}

#[test]
fn fails_the_job_on_blocking_findings_and_edits_the_earlier_summary_in_place() {
    let h = Harness::new(Setup {
        existing_comments: vec![
            json!({ "id": 2, "body": format!("{MARKER} by a human"), "html_url": "x", "user": { "login": "dev", "type": "User" } }),
            bot_summary(3, "old"),
        ],
        ..Setup::default()
    });
    let result = h.run(
        Some(json!({
            "rating": 2,
            "verdict": "request_changes",
            "summary": "Has a bug.",
            "comments": [{ "path": "hello.txt", "line": 2, "side": "RIGHT", "severity": "major", "body": "This breaks parsing." }]
        })),
        &[],
    );
    assert_eq!(result.code, 1);
    assert!(
        result.stdout.contains("::error title=Claude Code%3A major,file=hello.txt,line=2::This breaks parsing."),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains("::error::Claude Code review: 1 critical/major finding(s); rating 2/5 is below the required 4/5")
    );
    assert!(h.posted("POST", "/repos/o/r/issues/7/comments").is_empty());
    let edits = h.posted("PATCH", "/repos/o/r/issues/comments/");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].path, "/repos/o/r/issues/comments/3", "only the bot's own summary is edited");
    assert!(edits[0].body["body"].as_str().unwrap().contains("Blocking"));
    assert!(has_line(&result.outputs, "passed=false"));
}

#[test]
fn posts_a_new_summary_when_the_earlier_one_belongs_to_another_bot() {
    let h = Harness::new(Setup { existing_comments: vec![bot_summary(4, "old")], ..Setup::default() });
    let result = h.run(Some(json!({ "rating": 5, "verdict": "approve", "summary": "Good.", "comments": [] })), &[]);
    assert_eq!(result.code, 0, "{}", result.stdout);
    assert_eq!(h.posted("PATCH", "/repos/o/r/issues/comments/4").len(), 1);
    assert_eq!(h.posted("POST", "/repos/o/r/issues/7/comments").len(), 1);
    assert!(has_line(&result.outputs, "summary-url=https://c/new"));
}

#[test]
fn only_warns_when_blocking_is_off() {
    let h = Harness::new(Setup::default());
    let review = json!({ "rating": 3, "verdict": "comment", "summary": "Meh.", "comments": [] });
    let result = h.run(Some(review), &[("REVIEWER_BLOCKING", "false")]);
    assert_eq!(result.code, 0);
    assert!(result.stdout.contains("::warning::Claude Code review: rating 3/5"), "{}", result.stdout);
    assert!(h.posted("POST", "/repos/o/r/pulls/7/reviews").is_empty(), "no review without inline comments");
}

#[test]
fn respects_min_rating() {
    let h = Harness::new(Setup::default());
    let review = json!({ "rating": 3, "verdict": "comment", "summary": "OK.", "comments": [] });
    assert_eq!(h.run(Some(review), &[("REVIEWER_MIN_RATING", "3")]).code, 0);
}

#[test]
fn skips_drafts_without_running_claude() {
    let h = Harness::new(Setup { draft: true, ..Setup::default() });
    let result = h.run(Some(json!({ "rating": 1, "verdict": "request_changes", "summary": "", "comments": [] })), &[]);
    assert_eq!(result.code, 0);
    assert!(result.stdout.contains("::notice::#7 is a draft"), "{}", result.stdout);
    assert!(h.calls("claude").is_empty());
}

#[test]
fn reviews_from_the_diff_alone_when_checkout_is_off() {
    let h = Harness::new(Setup::default());
    let result = h.run(
        Some(json!({ "rating": 5, "verdict": "approve", "summary": "", "comments": [] })),
        &[("REVIEWER_CHECKOUT", "false")],
    );
    assert_eq!(result.code, 0, "{}", result.stdout);
    assert_eq!(h.calls("claude")[0]["checkedOut"], "false");
    let prompt = fs::read_to_string(h.log("claude").with_extension("log.prompt")).unwrap();
    assert!(prompt.contains("No checkout of the repository is available"));
    assert!(prompt.contains("+world"));
}

#[test]
fn fails_the_job_and_says_so_on_the_pr_when_claude_code_fails() {
    let h = Harness::new(Setup::default());
    let result = h.run(None, &[("FAKE_CLAUDE_FAIL", "1")]);
    assert_eq!(result.code, 1);
    let error =
        result.stdout.lines().find(|l| l.starts_with("::error::Claude Code review failed: ")).unwrap_or_default();
    assert!(error.contains("simulated failure"), "{}", result.stdout);
    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    assert!(summaries[0].body["body"].as_str().unwrap().contains("could not run"));
}

fn hermes_env<'a>(answer: &'a str, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut env =
        vec![("REVIEWER_AGENT", "hermes"), ("OPENROUTER_API_KEY", "sk-or-test-key"), ("FAKE_HERMES_OUTPUT", answer)];
    env.extend_from_slice(extra);
    env
}

#[test]
fn hermes_reviews_on_openrouter_and_posts_as_hermes() {
    let h = Harness::new(Setup::default());
    let review = json!({
        "rating": 2,
        "verdict": "request_changes",
        "summary": "Leaks the token ghs_actions_token.",
        "comments": [{ "path": "hello.txt", "line": 2, "side": "RIGHT", "severity": "major", "body": "This breaks parsing." }]
    });
    let answer = format!("Here is my review:\n```json\n{review}\n```");
    let result = h.run(None, &hermes_env(&answer, &[]));
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(h.calls("claude").is_empty(), "Claude Code is not run");

    let calls = h.calls("hermes");
    let call = &calls[0];
    assert_eq!(call["checkedOut"], "true");
    assert_eq!(call["sawGithubEnv"], "false", "GITHUB_* variables are not passed to Hermes");
    assert_eq!(call["sawAnthropicKey"], "false", "Anthropic credentials are not passed to Hermes");
    assert_eq!(call["OPENROUTER_API_KEY"], "sk-or-test-key");
    // The checkout is gone by now, and cwd is the physical path, so compare from the work dir down.
    let from_work_dir = |path: &str| path[path.find("/simple-reviewer-").expect("inside the work dir")..].to_string();
    let safe_root = from_work_dir(&call["HERMES_WRITE_SAFE_ROOT"]);
    assert!(safe_root.ends_with("/repo"), "{safe_root}");
    assert_eq!(safe_root, from_work_dir(&call["cwd"]), "writes are confined to the checkout");
    assert_eq!(call["HERMES_HOME"], call["HOME"]);
    let args = h.args("hermes");
    assert_eq!(value_after(&args, "-m"), "anthropic/claude-opus-5.5");
    assert_eq!(value_after(&args, "-t"), "file");

    assert!(
        result.stdout.contains("::error title=Hermes%3A major,file=hello.txt,line=2::This breaks parsing."),
        "{}",
        result.stdout
    );
    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    let summary = summaries[0].body["body"].as_str().unwrap();
    assert!(summary.contains("### Hermes review: ★★☆☆☆ (2/5)"), "{summary}");
    assert!(!summary.contains(TOKEN), "the GitHub token is redacted");
    assert!(summary.contains("[redacted]"));
    assert!(has_line(&result.outputs, "cost-usd=0.17"), "{}", result.outputs);
}

#[test]
fn hermes_gets_the_model_input() {
    let h = Harness::new(Setup::default());
    let answer = json!({ "rating": 5, "verdict": "approve", "summary": "Good.", "comments": [] }).to_string();
    let result = h.run(None, &hermes_env(&answer, &[("REVIEWER_MODEL", "openai/gpt-5")]));
    assert_eq!(result.code, 0, "{}", result.stdout);
    assert_eq!(value_after(&h.args("hermes"), "-m"), "openai/gpt-5");
}

#[test]
fn fails_the_job_when_the_hermes_run_fails_even_though_it_exits_0() {
    let h = Harness::new(Setup::default());
    let result = h.run(None, &hermes_env("", &[("FAKE_HERMES_FAIL", "1")]));
    assert_eq!(result.code, 1);
    let error = result.stdout.lines().find(|l| l.starts_with("::error::Hermes review failed: ")).unwrap_or_default();
    assert!(error.contains("simulated failure"), "{}", result.stdout);
    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    let summary = summaries[0].body["body"].as_str().unwrap();
    assert!(summary.contains("### Hermes review") && summary.contains("could not run"), "{summary}");
}

#[test]
fn fails_clearly_without_an_openrouter_key() {
    let h = Harness::new(Setup::default());
    let result = h.run(None, &hermes_env("{}", &[("OPENROUTER_API_KEY", "")]));
    assert_eq!(result.code, 1);
    assert!(result.stdout.contains("No OpenRouter API key"), "{}", result.stdout);
    assert!(h.calls("hermes").is_empty());
}

#[test]
fn prints_its_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_simple-reviewer")).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("simple-reviewer {}\n", env!("CARGO_PKG_VERSION")));
}

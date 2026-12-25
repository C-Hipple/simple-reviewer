//! End to end: runs the built binary the way action.yml does, against a fake GitHub API, the
//! fake claude CLI in tests/fixtures, fake model APIs for the built-in agent, and a real local
//! git repository.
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
            .env("ANTHROPIC_API_KEY", "sk-test")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "")
            .env("FAKE_CLAUDE_LOG", self.log("claude"));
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

const THREE_REVIEWS: &str = "
general: { model: m-general }
security: { model: m-security, instructions: Tenants are isolated. }
slop: { model: m-slop, blocking: false }
";

/// Run `THREE_REVIEWS`, with a result for each review in `results`. The others fail.
fn run_three_reviews(h: &Harness, results: &[(&str, Value)]) -> RunResult {
    let dir = h.work.path();
    for (name, review) in results {
        fs::write(dir.join(format!("m-{name}.json")), review.to_string()).unwrap();
    }
    h.run(None, &[("REVIEWER_REVIEWS", THREE_REVIEWS), ("FAKE_CLAUDE_DIR", dir.to_str().unwrap())])
}

fn finding(severity: &str, body: &str) -> Value {
    json!([{ "path": "hello.txt", "line": 2, "side": "RIGHT", "severity": severity, "body": body }])
}

#[test]
fn joins_the_results_of_several_reviews() {
    let h = Harness::new(Setup::default());
    let result = run_three_reviews(
        &h,
        &[
            ("general", json!({ "rating": 5, "verdict": "approve", "summary": "Adds a line.", "comments": [] })),
            (
                "security",
                json!({ "rating": 2, "verdict": "request_changes", "summary": "Not safe.", "comments": finding("critical", "Injection.") }),
            ),
            (
                "slop",
                json!({ "rating": 3, "verdict": "comment", "summary": "Trim it.", "comments": finding("minor", "Not needed.") }),
            ),
        ],
    );
    assert_eq!(result.code, 1, "{}", result.stdout);

    let reviews = h.posted("POST", "/repos/o/r/pulls/7/reviews");
    assert_eq!(reviews.len(), 1, "one review holds every inline comment");
    let bodies: Vec<&str> =
        reviews[0].body["comments"].as_array().unwrap().iter().map(|c| c["body"].as_str().unwrap()).collect();
    assert_eq!(bodies, ["🔴 **Critical** (Security): Injection.", "🟡 **Minor** (Slop): Not needed."]);

    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    assert_eq!(summaries.len(), 1);
    let summary = summaries[0].body["body"].as_str().unwrap();
    let expected = [
        "### Claude Code review: ★★☆☆☆ (2/5)\n\n🛑 **Blocking**: security review.",
        "#### General: ★★★★★ (5/5)\n\n✅ **Passed**",
        "#### Security: ★★☆☆☆ (2/5)\n\n🛑 **Blocking**: 1 critical/major finding(s)",
        "#### Slop: ★★★☆☆ (3/5)\n\n⚠️ **Issues found**: rating 3/5",
    ];
    let positions: Vec<Option<usize>> = expected.iter().map(|part| summary.find(part)).collect();
    assert!(positions.iter().all(Option::is_some) && positions.is_sorted(), "{summary}");

    assert!(result.stdout.contains("::error::Claude Code (security) review: 1 critical/major"), "{}", result.stdout);
    assert!(result.stdout.contains("::warning::Claude Code (slop) review: rating 3/5"), "{}", result.stdout);
    for line in ["rating=2", "verdict=request_changes", "passed=false", "cost-usd=1.26"] {
        assert!(has_line(&result.outputs, line), "{line}: {}", result.outputs);
    }

    let system = |name: &str| fs::read_to_string(h.work.path().join(format!("m-{name}.system"))).unwrap();
    assert!(system("security").contains("This is a security review"));
    assert!(system("security").contains("the same pull request: General, Slop."));
    assert!(system("security").ends_with("Tenants are isolated."));
    assert!(system("slop").contains("This is a slop review") && !system("slop").contains("Tenants"));
}

#[test]
fn fails_the_job_but_posts_the_rest_when_one_review_cannot_run() {
    let h = Harness::new(Setup::default());
    let good = json!({ "rating": 5, "verdict": "approve", "summary": "Good.", "comments": [] });
    let result = run_three_reviews(&h, &[("general", good.clone()), ("security", good)]);
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(result.stdout.contains("::error::Claude Code (slop) review failed: "), "{}", result.stdout);
    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    let summary = summaries[0].body["body"].as_str().unwrap();
    assert!(summary.contains("### Claude Code review\n\n🛑 **Blocking**: slop review could not run."), "{summary}");
    assert!(summary.contains("#### Security: ★★★★★ (5/5)"), "{summary}");
    assert!(summary.contains("#### Slop\n\n❌ **The review could not run**"), "{summary}");
    assert!(has_line(&result.outputs, "passed=false"));
    assert!(!result.outputs.contains("rating="), "{}", result.outputs);
}

/// A response the fake model API sends, in order.
struct Canned {
    status: u16,
    content_type: &'static str,
    body: String,
    headers: Vec<(&'static str, &'static str)>,
}

#[derive(Debug, Clone)]
struct ModelRequest {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

/// A fake model API that answers with `responses` in order and records each request.
fn start_model_api(responses: Vec<Canned>) -> (String, Arc<Mutex<Vec<ModelRequest>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    thread::spawn(move || {
        let mut responses = responses.into_iter();
        for mut request in server.incoming_requests() {
            let headers = request
                .headers()
                .iter()
                .map(|h| (h.field.as_str().as_str().to_ascii_lowercase(), h.value.as_str().to_string()))
                .collect();
            let mut text = String::new();
            request.as_reader().read_to_string(&mut text).unwrap();
            let body = serde_json::from_str(&text).unwrap_or(Value::Null);
            recorded.lock().unwrap().push(ModelRequest { path: request.url().to_string(), headers, body });
            // A 400 is not retried, so running out of responses fails fast.
            let canned = responses.next().unwrap_or(Canned {
                status: 400,
                content_type: "application/json",
                body: json!({ "error": { "message": "no more canned responses" } }).to_string(),
                headers: vec![],
            });
            let mut response = tiny_http::Response::from_string(canned.body)
                .with_status_code(canned.status)
                .with_header(tiny_http::Header::from_bytes("Content-Type", canned.content_type).unwrap());
            for (name, value) in canned.headers {
                response = response.with_header(tiny_http::Header::from_bytes(name, value).unwrap());
            }
            let _ = request.respond(response);
        }
    });
    (format!("http://127.0.0.1:{port}"), requests)
}

fn json_response(status: u16, body: Value) -> Canned {
    Canned { status, content_type: "application/json", body: body.to_string(), headers: vec![] }
}

/// A Messages API reply streamed as server-sent events, one block at a time.
fn anthropic_stream(content: &[Value], stop_reason: &str, input_tokens: u64, cache_read: u64, output: u64) -> Canned {
    let usage = json!({ "input_tokens": input_tokens, "cache_read_input_tokens": cache_read, "cache_creation_input_tokens": 0, "output_tokens": 1 });
    let mut events = vec![
        json!({ "type": "message_start", "message": { "model": "claude-opus-5-5", "content": [], "usage": usage } }),
    ];
    for (index, block) in content.iter().enumerate() {
        let (start, delta) = match block["type"].as_str().unwrap() {
            "thinking" => (
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
                json!({ "type": "signature_delta", "signature": block["signature"] }),
            ),
            "text" => (json!({ "type": "text", "text": "" }), json!({ "type": "text_delta", "text": block["text"] })),
            "tool_use" => (
                json!({ "type": "tool_use", "id": block["id"], "name": block["name"], "input": {} }),
                json!({ "type": "input_json_delta", "partial_json": block["input"].to_string() }),
            ),
            other => panic!("no stream for {other}"),
        };
        events.push(json!({ "type": "content_block_start", "index": index, "content_block": start }));
        events.push(json!({ "type": "ping" }));
        events.push(json!({ "type": "content_block_delta", "index": index, "delta": delta }));
        events.push(json!({ "type": "content_block_stop", "index": index }));
    }
    events.push(json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason }, "usage": { "output_tokens": output } }));
    events.push(json!({ "type": "message_stop" }));
    let body = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect();
    Canned { status: 200, content_type: "text/event-stream", body, headers: vec![] }
}

fn blocking_review() -> Value {
    json!({
        "rating": 2,
        "verdict": "request_changes",
        "summary": "Leaks the token ghs_actions_token.",
        "comments": [{ "path": "hello.txt", "line": 2, "side": "RIGHT", "severity": "major", "body": "This breaks parsing." }]
    })
}

#[test]
fn builtin_agent_reviews_with_the_claude_api_and_its_own_tools() {
    let h = Harness::new(Setup::default());
    let (url, requests) = start_model_api(vec![
        Canned {
            headers: vec![("retry-after", "0")],
            ..json_response(
                529,
                json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } }),
            )
        },
        anthropic_stream(
            &[
                json!({ "type": "thinking", "signature": "sig-1" }),
                json!({ "type": "text", "text": "Reading the file." }),
                json!({ "type": "tool_use", "id": "toolu_1", "name": "Read", "input": { "file_path": "hello.txt" } }),
            ],
            "tool_use",
            1000,
            0,
            100,
        ),
        anthropic_stream(
            &[json!({ "type": "tool_use", "id": "toolu_2", "name": "submit_review", "input": blocking_review() })],
            "tool_use",
            0,
            1100,
            200,
        ),
    ]);
    let result = h.run(None, &[("REVIEWER_AGENT", "builtin"), ("ANTHROPIC_BASE_URL", &url)]);
    assert_eq!(result.code, 1, "{}", result.stdout);
    assert!(h.calls("claude").is_empty(), "Claude Code is not run");

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "one retry after the 529, then two turns");
    let first = &requests[1];
    assert_eq!(first.path, "/v1/messages");
    assert_eq!(first.headers["x-api-key"], "sk-test");
    assert_eq!(first.headers["anthropic-version"], "2026-10-21");
    assert_eq!(first.headers["anthropic-beta"], "server-side-fallback-2026-07-01");
    assert_eq!(first.body["model"], "claude-opus-5-5");
    assert_eq!(first.body["output_config"], json!({ "effort": "high" }));
    assert_eq!(first.body["stream"], true);
    let tools: Vec<&str> =
        first.body["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tools, ["Read", "Grep", "Glob", "submit_review"]);
    assert!(first.body["messages"][0]["content"][0]["text"].as_str().unwrap().contains("+world"));

    // The second turn replays the first unchanged and carries the file the tool read.
    let messages = requests[2].body["messages"].as_array().unwrap();
    assert_eq!(messages[0], first.body["messages"][0]);
    assert_eq!(messages[1]["content"][0], json!({ "type": "thinking", "thinking": "", "signature": "sig-1" }));
    assert_eq!(messages[1]["content"][2]["input"], json!({ "file_path": "hello.txt" }));
    assert_eq!(
        messages[2]["content"][0],
        json!({ "type": "tool_result", "tool_use_id": "toolu_1", "content": "     1\thello\n     2\tworld" })
    );

    assert!(
        result.stdout.contains("::error title=claude-opus-5-5%3A major,file=hello.txt,line=2::This breaks parsing."),
        "{}",
        result.stdout
    );
    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    let summary = summaries[0].body["body"].as_str().unwrap();
    assert!(summary.contains("### claude-opus-5-5 review: ★★☆☆☆ (2/5)"), "{summary}");
    assert!(!summary.contains(TOKEN), "the GitHub token is redacted");
    // 1000 input at $4/M, 1100 cache reads at $0.20/M, 300 output at $20/M.
    assert!(result.outputs.contains("cost-usd=0.0102"), "{}", result.outputs);
}

#[test]
fn builtin_agent_reviews_with_an_openrouter_model() {
    let h = Harness::new(Setup::default());
    let call = |id: &str, name: &str, arguments: Value| json!({ "id": id, "type": "function", "function": { "name": name, "arguments": arguments.to_string() } });
    let reply = |calls: Vec<Value>| {
        json_response(
            200,
            json!({
                "choices": [{ "finish_reason": "tool_calls", "message": { "role": "assistant", "content": null, "tool_calls": calls } }],
                "usage": { "prompt_tokens": 900, "completion_tokens": 50, "cost": 0.03 }
            }),
        )
    };
    let review = json!({ "rating": 5, "verdict": "approve", "summary": "Good.", "comments": [] });
    let (url, requests) = start_model_api(vec![
        reply(vec![call("call_1", "Grep", json!({ "pattern": "wor" }))]),
        reply(vec![call("call_2", "submit_review", review)]),
    ]);
    let result = h.run(
        None,
        &[
            ("REVIEWER_AGENT", "hermes"),
            ("REVIEWER_MODEL", "openai/gpt-5.5"),
            ("OPENROUTER_API_KEY", "sk-or-test-key"),
            ("OPENROUTER_BASE_URL", &url),
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stdout);
    assert!(result.stdout.contains("::warning::`agent: hermes` is deprecated"), "{}", result.stdout);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[0].headers["authorization"], "Bearer sk-or-test-key");
    assert_eq!(requests[0].body["model"], "openai/gpt-5.5");
    assert_eq!(requests[0].body["reasoning"], json!({ "effort": "high" }));
    let messages = requests[1].body["messages"].as_array().unwrap();
    assert_eq!(messages[3], json!({ "role": "tool", "tool_call_id": "call_1", "content": "hello.txt:2: world" }));

    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    assert!(summaries[0].body["body"].as_str().unwrap().contains("### openai/gpt-5.5 review: ★★★★★ (5/5)"));
    assert!(has_line(&result.outputs, "cost-usd=0.06"), "{}", result.outputs);
}

#[test]
fn builtin_agent_fails_the_job_when_the_api_rejects_it() {
    let h = Harness::new(Setup::default());
    let (url, requests) = start_model_api(vec![json_response(
        401,
        json!({ "type": "error", "error": { "type": "authentication_error", "message": "invalid x-api-key" } }),
    )]);
    let result = h.run(None, &[("REVIEWER_AGENT", "builtin"), ("ANTHROPIC_BASE_URL", &url)]);
    assert_eq!(result.code, 1);
    assert_eq!(requests.lock().unwrap().len(), 1, "a 401 is not retried");
    let error =
        result.stdout.lines().find(|l| l.starts_with("::error::claude-opus-5-5 review failed: ")).unwrap_or_default();
    assert!(error.contains("Anthropic API returned 401") && error.contains("invalid x-api-key"), "{}", result.stdout);
    let summaries = h.posted("POST", "/repos/o/r/issues/7/comments");
    assert!(summaries[0].body["body"].as_str().unwrap().contains("could not run"));
}

#[test]
fn builtin_agent_needs_an_api_key_for_its_provider() {
    let h = Harness::new(Setup::default());
    let result =
        h.run(None, &[("REVIEWER_AGENT", "builtin"), ("ANTHROPIC_API_KEY", ""), ("CLAUDE_CODE_OAUTH_TOKEN", "oauth")]);
    assert_eq!(result.code, 1);
    assert!(result.stdout.contains("No Anthropic API key"), "{}", result.stdout);
    let result = h.run(None, &[("REVIEWER_AGENT", "builtin"), ("REVIEWER_PROVIDER", "openrouter")]);
    assert!(result.stdout.contains("No OpenRouter API key"), "{}", result.stdout);
}

#[test]
fn prints_its_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_simple-reviewer")).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("simple-reviewer {}\n", env!("CARGO_PKG_VERSION")));
}

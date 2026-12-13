//! The few GitHub REST calls the action makes.

use std::fmt;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use ureq::config::RedirectAuthHeaders;
use ureq::http;

use crate::claude::Side;
use crate::text::head;

/// Large diffs are read whole; this only guards against a runaway response.
const MAX_RESPONSE_BYTES: u64 = 1 << 30;

#[derive(Debug)]
pub struct GitHubError {
    /// The HTTP status, or None when there was no usable response.
    pub status: Option<u16>,
    pub body: String,
    message: String,
}

impl GitHubError {
    fn status(method: &str, path: &str, status: u16, body: String) -> Self {
        let message = format!("GitHub {method} {path} failed with {status}: {}", head(&body, 500));
        Self { status: Some(status), body, message }
    }

    fn other(method: &str, path: &str, error: impl fmt::Display) -> Self {
        Self { status: None, body: String::new(), message: format!("GitHub {method} {path} failed: {error}") }
    }

    /// The token may not write to the PR (or can't see it).
    pub fn is_forbidden(&self) -> bool {
        matches!(self.status, Some(403 | 404))
    }
}

impl fmt::Display for GitHubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GitHubError {}

#[derive(Debug, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    #[serde(default)]
    pub draft: Option<bool>,
    pub user: Option<User>,
    pub head: Head,
    pub base: Base,
}

#[derive(Debug, Deserialize)]
pub struct User {
    pub login: String,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Head {
    pub sha: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
}

#[derive(Debug, Deserialize)]
pub struct Base {
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub repo: BaseRepo,
}

#[derive(Debug, Deserialize)]
pub struct BaseRepo {
    pub clone_url: String,
}

/// An inline comment as the create-review endpoint takes it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewComment {
    pub path: String,
    pub line: u64,
    pub side: Side,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_side: Option<Side>,
    pub body: String,
}

#[derive(Debug, Serialize)]
pub struct NewReview<'a> {
    pub commit_id: &'a str,
    pub body: &'a str,
    /// APPROVE, COMMENT or REQUEST_CHANGES.
    pub event: &'a str,
    pub comments: &'a [ReviewComment],
}

#[derive(Debug, Deserialize)]
struct PullFile {
    filename: String,
    previous_filename: Option<String>,
    status: String,
    patch: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct IssueComment {
    pub id: u64,
    #[serde(default)]
    pub body: Option<String>,
    pub html_url: String,
    #[serde(default)]
    pub user: Option<User>,
}

/// REST calls against one repository's pull requests.
pub struct GitHubClient {
    api_url: String,
    token: String,
    agent: ureq::Agent,
}

impl GitHubClient {
    pub fn new(api_url: &str, token: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // Keep the token on same-host redirects (e.g. a renamed repository), like fetch does.
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .new_agent();
        Self { api_url: api_url.to_string(), token: token.to_string(), agent }
    }

    fn request(&self, method: &str, path: &str, accept: &str, body: Option<String>) -> Result<String, GitHubError> {
        let request = http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.api_url))
            .header("accept", accept)
            .header("authorization", format!("token {}", self.token))
            .header("user-agent", "simple-reviewer")
            .header("x-github-api-version", "2022-11-28");
        let response = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(body)
                .map_err(|e| GitHubError::other(method, path, e))
                .and_then(|r| self.agent.run(r).map_err(|e| GitHubError::other(method, path, e))),
            None => request
                .body(())
                .map_err(|e| GitHubError::other(method, path, e))
                .and_then(|r| self.agent.run(r).map_err(|e| GitHubError::other(method, path, e))),
        }?;
        let status = response.status().as_u16();
        let bytes = response
            .into_body()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(|e| GitHubError::other(method, path, e))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if !(200..300).contains(&status) {
            return Err(GitHubError::status(method, path, status, text));
        }
        Ok(text)
    }

    fn json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T, GitHubError> {
        let body = body.map(|b| serde_json::to_string(b).expect("request bodies serialize"));
        let text = self.request(method, path, "application/vnd.github+json", body)?;
        serde_json::from_str(&text).map_err(|e| GitHubError::other(method, path, format!("unexpected response ({e})")))
    }

    pub fn get_pull(&self, repo: &str, number: u64) -> Result<PullRequest, GitHubError> {
        self.json("GET", &format!("/repos/{repo}/pulls/{number}"), None::<&()>)
    }

    /// The PR's unified diff. GitHub refuses to render very large diffs (406), in which case
    /// the diff is rebuilt from the per-file patches (which GitHub may truncate for huge files).
    pub fn get_pull_diff(&self, repo: &str, number: u64) -> Result<String, GitHubError> {
        match self.request("GET", &format!("/repos/{repo}/pulls/{number}"), "application/vnd.github.diff", None) {
            Err(error) if error.status == Some(406) => {}
            result => return result,
        }
        let mut parts: Vec<String> = Vec::new();
        for page in 1..=30 {
            let path = format!("/repos/{repo}/pulls/{number}/files?per_page=100&page={page}");
            let files: Vec<PullFile> = self.json("GET", &path, None::<&()>)?;
            for file in &files {
                let old_name = file.previous_filename.as_deref().unwrap_or(&file.filename);
                let old_path = if file.status == "added" { "/dev/null".to_string() } else { format!("a/{old_name}") };
                let new_path =
                    if file.status == "removed" { "/dev/null".to_string() } else { format!("b/{}", file.filename) };
                parts.push(format!("diff --git a/{old_name} b/{}", file.filename));
                parts.push(format!("--- {old_path}"));
                parts.push(format!("+++ {new_path}"));
                parts.push(
                    file.patch
                        .clone()
                        .unwrap_or_else(|| "(no textual diff available: binary or too large)".to_string()),
                );
            }
            if files.len() < 100 {
                break;
            }
        }
        Ok(format!("{}\n", parts.join("\n")))
    }

    pub fn create_review(&self, repo: &str, number: u64, review: &NewReview) -> Result<(), GitHubError> {
        self.json::<serde::de::IgnoredAny>("POST", &format!("/repos/{repo}/pulls/{number}/reviews"), Some(review))?;
        Ok(())
    }

    pub fn list_issue_comments(&self, repo: &str, number: u64) -> Result<Vec<IssueComment>, GitHubError> {
        let mut comments = Vec::new();
        for page in 1..=30 {
            let path = format!("/repos/{repo}/issues/{number}/comments?per_page=100&page={page}");
            let batch: Vec<IssueComment> = self.json("GET", &path, None::<&()>)?;
            let done = batch.len() < 100;
            comments.extend(batch);
            if done {
                break;
            }
        }
        Ok(comments)
    }

    pub fn create_issue_comment(&self, repo: &str, number: u64, body: &str) -> Result<IssueComment, GitHubError> {
        self.json(
            "POST",
            &format!("/repos/{repo}/issues/{number}/comments"),
            Some(&serde_json::json!({ "body": body })),
        )
    }

    pub fn update_issue_comment(&self, repo: &str, id: u64, body: &str) -> Result<IssueComment, GitHubError> {
        self.json("PATCH", &format!("/repos/{repo}/issues/comments/{id}"), Some(&serde_json::json!({ "body": body })))
    }
}

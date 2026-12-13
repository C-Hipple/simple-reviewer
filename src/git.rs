use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::claude::exit_label;
use crate::env::Env;
use crate::process::{ProcessOptions, run_process};
use crate::text::head;

pub struct Checkout<'a> {
    pub dir: &'a Path,
    pub clone_url: &'a str,
    pub sha: &'a str,
    /// Fetched instead when the server refuses to fetch `sha` directly.
    pub fallback_ref: &'a str,
    pub token: &'a str,
}

/// Fetch a single commit into `dir` and check it out, authenticating with the token. The
/// checkout is untrusted code, so it is isolated from the user's git config (no global
/// filters, credential helpers or hooks), LFS smudging is skipped, and symlinks are checked
/// out as plain files so they can't point the reviewer at files outside the checkout.
pub fn checkout_commit(checkout: &Checkout, env: &Env) -> Result<()> {
    let mut git_env = Env::default();
    for key in ["PATH", "HOME"] {
        if let Some(value) = env.get_os(key) {
            git_env.insert(key, value);
        }
    }
    let basic_auth = base64(format!("x-access-token:{}", checkout.token).as_bytes());
    let settings = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_LFS_SKIP_SMUDGE", "1"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        // Passed via env rather than argv so the token doesn't show up in `ps`.
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "http.extraHeader"),
        ("GIT_CONFIG_VALUE_0", &format!("Authorization: Basic {basic_auth}")),
    ];
    for (key, value) in settings {
        git_env.insert(key, value);
    }

    let git = |args: &[&str]| -> Result<()> {
        let mut full = vec!["-c", "core.symlinks=false", "-c", "core.hooksPath=/dev/null"];
        full.extend_from_slice(args);
        let result = run_process(&ProcessOptions {
            bin: "git".to_string(),
            args: full.iter().map(|a| a.to_string()).collect(),
            cwd: checkout.dir.to_path_buf(),
            env: git_env.clone(),
            stdin: String::new(),
            timeout: Duration::from_secs(10 * 60),
            name: "git",
        })?;
        if result.exit_code != Some(0) {
            bail!(
                "git {} exited with {}: {}",
                args.join(" "),
                exit_label(result.exit_code),
                head(&result.stderr, 1000)
            );
        }
        Ok(())
    };

    git(&["init", "-q"])?;
    if git(&["fetch", "-q", "--depth=1", "--no-tags", checkout.clone_url, checkout.sha]).is_err() {
        // Some servers refuse fetching by SHA; the PR ref points at the same (or a newer) commit.
        git(&["fetch", "-q", "--depth=1", "--no-tags", checkout.clone_url, checkout.fallback_ref])?;
    }
    git(&["checkout", "-q", "--detach", "FETCH_HEAD"])
}

fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"x-access-token:ghs_abc"), "eC1hY2Nlc3MtdG9rZW46Z2hzX2FiYw==");
    }
}

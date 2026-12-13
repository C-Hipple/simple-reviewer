//! The tools the harness ships with. They only read, and only inside a workspace: paths are
//! resolved through symlinks and `..` and refused when they land outside its directories.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use globset::{GlobBuilder, GlobMatcher};
use regex_lite::RegexBuilder;
use serde_json::{Value, json};

use super::model::ToolSpec;
use crate::text::head;

/// A tool the model can call.
pub trait Tool {
    fn spec(&self) -> ToolSpec;

    /// Run the tool. An error goes back to the model as a failed call, so it can try again.
    fn call(&self, input: &Value) -> Result<String>;
}

/// The directories the tools may read. Relative paths start at the first.
#[derive(Debug, Clone)]
pub struct Workspace {
    root: PathBuf,
    roots: Vec<PathBuf>,
}

/// Walks stop after this many files, so a huge tree can't stall a tool call.
const MAX_WALK_FILES: usize = 200_000;
const MAX_GLOB_RESULTS: usize = 500;
const MAX_GREP_MATCHES: usize = 200;
const MAX_GREP_LINE_CHARS: usize = 300;
const MAX_GREP_FILE_BYTES: u64 = 2 << 20;
const MAX_READ_FILE_BYTES: u64 = 20 << 20;
const DEFAULT_READ_LINES: usize = 2000;
const MAX_READ_LINE_CHARS: usize = 2000;

impl Workspace {
    /// `root` is where relative paths start; `extra` are more directories the tools may read.
    pub fn new(root: &Path, extra: &[PathBuf]) -> Result<Self> {
        let resolve = |dir: &Path| dir.canonicalize().with_context(|| format!("resolving {}", dir.display()));
        let root = resolve(root)?;
        let mut roots = vec![root.clone()];
        for dir in extra {
            roots.push(resolve(dir)?);
        }
        Ok(Self { root, roots })
    }

    /// The real path of `path` (relative to the root, or absolute), if it exists inside the workspace.
    /// An absolute path that doesn't exist is tried relative to the root, since models often
    /// write repository paths as `/src/main.rs`.
    pub fn resolve(&self, path: &str) -> Result<PathBuf> {
        let path = path.trim();
        let real = self
            .root
            .join(path)
            .canonicalize()
            .or_else(|error| match path.strip_prefix('/') {
                Some(relative) => self.root.join(relative).canonicalize(),
                None => Err(error),
            })
            .map_err(|_| anyhow!("{path} does not exist"))?;
        if self.roots.iter().any(|root| real.starts_with(root)) {
            Ok(real)
        } else {
            bail!("{path} is outside the directories you can read")
        }
    }

    /// `path` as the model should write it: relative to the root, or absolute outside it.
    pub fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(relative) if relative.as_os_str().is_empty() => ".".to_string(),
            Ok(relative) => relative.to_string_lossy().into_owned(),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }
}

/// Read, Grep and Glob over the workspace. The names match Claude Code's, so prompts written for
/// either harness work with both.
pub fn read_only(workspace: &Workspace) -> Vec<Box<dyn Tool>> {
    vec![Box::new(Read(workspace.clone())), Box::new(Grep(workspace.clone())), Box::new(Glob(workspace.clone()))]
}

fn string_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input.get(key).and_then(Value::as_str).with_context(|| format!("`{key}` (a string) is required"))
}

fn optional_string<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str).filter(|value| !value.trim().is_empty())
}

/// A positive integer argument; a number written as a string counts.
fn count_arg(input: &Value, key: &str) -> Result<Option<usize>> {
    let value = match input.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(text)) => text.trim().parse::<usize>().ok(),
        Some(value) => value.as_u64().and_then(|n| usize::try_from(n).ok()),
    };
    match value {
        Some(n) if n >= 1 => Ok(Some(n)),
        _ => bail!("`{key}` must be a positive integer"),
    }
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8000)].contains(&0)
}

/// Every regular file at or under `start`, sorted. Skips `.git` directories and symlinks.
fn files_under(start: &Path) -> Vec<PathBuf> {
    if start.is_file() {
        return vec![start.to_path_buf()];
    }
    let mut files = Vec::new();
    let mut dirs = vec![start.to_path_buf()];
    'walk: while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() && entry.file_name() != ".git" {
                dirs.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
                if files.len() >= MAX_WALK_FILES {
                    break 'walk;
                }
            }
        }
    }
    files.sort();
    files
}

fn glob_matcher(pattern: &str) -> Result<GlobMatcher> {
    let pattern = pattern.trim().trim_start_matches("./");
    // `*` stays within one directory; `**` crosses them.
    let glob =
        GlobBuilder::new(pattern).literal_separator(true).build().with_context(|| format!("bad glob {pattern}"))?;
    Ok(glob.compile_matcher())
}

struct Read(Workspace);

impl Tool for Read {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Read".into(),
            description: format!(
                "Read a text file. Returns its lines numbered from 1 (cat -n style). Reads up to {DEFAULT_READ_LINES} lines at a time; for longer files pass `offset` and `limit` to read the rest in chunks."
            ),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["file_path"],
                "properties": {
                    "file_path": { "type": "string", "description": "Path relative to the repository root, or an absolute path." },
                    "offset": { "type": "integer", "description": "Line number to start at (1-based)." },
                    "limit": { "type": "integer", "description": format!("How many lines to read (default {DEFAULT_READ_LINES}).") }
                }
            }),
        }
    }

    fn call(&self, input: &Value) -> Result<String> {
        let file_path = string_arg(input, "file_path")?;
        let path = self.0.resolve(file_path)?;
        if path.is_dir() {
            bail!("{file_path} is a directory; use Glob to list its files");
        }
        let size = fs::metadata(&path)?.len();
        if size > MAX_READ_FILE_BYTES {
            bail!("{file_path} is too large to read ({size} bytes)");
        }
        let bytes = fs::read(&path)?;
        if is_binary(&bytes) {
            return Ok(format!("{file_path} is a binary file ({size} bytes)."));
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            return Ok(format!("{file_path} is empty."));
        }
        let start = count_arg(input, "offset")?.unwrap_or(1) - 1;
        if start >= lines.len() {
            bail!("{file_path} has only {} lines", lines.len());
        }
        let end = lines.len().min(start.saturating_add(count_arg(input, "limit")?.unwrap_or(DEFAULT_READ_LINES)));
        let mut out: Vec<String> = lines[start..end]
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\t{}", start + i + 1, head(line, MAX_READ_LINE_CHARS)))
            .collect();
        if end < lines.len() {
            out.push(format!("({} more lines; continue with offset {})", lines.len() - end, end + 1));
        }
        Ok(out.join("\n"))
    }
}

struct Glob(Workspace);

impl Tool for Glob {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Glob".into(),
            description: "Find files by path pattern, such as `**/*.rs` or `src/**/test_*.py` (`*` stays within one directory, `**` spans any number). Returns matching paths relative to the repository root, sorted.".into(),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "Glob matched against paths relative to `path`." },
                    "path": { "type": "string", "description": "Directory to search in (default: the repository root)." }
                }
            }),
        }
    }

    fn call(&self, input: &Value) -> Result<String> {
        let pattern = string_arg(input, "pattern")?;
        let matcher = glob_matcher(pattern)?;
        let base = self.0.resolve(optional_string(input, "path").unwrap_or(""))?;
        let matches: Vec<String> = files_under(&base)
            .iter()
            .filter(|file| file.strip_prefix(&base).is_ok_and(|relative| matcher.is_match(relative)))
            .map(|file| self.0.display(file))
            .collect();
        if matches.is_empty() {
            return Ok(format!("No files match {pattern}."));
        }
        let mut out = matches.iter().take(MAX_GLOB_RESULTS).cloned().collect::<Vec<_>>().join("\n");
        if matches.len() > MAX_GLOB_RESULTS {
            out.push_str(&format!("\n({} more; use a narrower pattern)", matches.len() - MAX_GLOB_RESULTS));
        }
        Ok(out)
    }
}

struct Grep(Workspace);

impl Tool for Grep {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Grep".into(),
            description: format!(
                "Search file contents with a regular expression (Rust regex syntax). Returns matching lines as `path:line: text`, up to {MAX_GREP_MATCHES} matches. Binary files and files over {} MB are skipped.",
                MAX_GREP_FILE_BYTES >> 20
            ),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "Regular expression to find in each line." },
                    "path": { "type": "string", "description": "File or directory to search (default: the repository root)." },
                    "glob": { "type": "string", "description": "Only search files matching this glob, e.g. `*.rs` (matched against the file name) or `src/**/*.ts` (against the path relative to `path`)." },
                    "ignore_case": { "type": "boolean", "description": "Match case-insensitively." }
                }
            }),
        }
    }

    fn call(&self, input: &Value) -> Result<String> {
        let pattern = string_arg(input, "pattern")?;
        let ignore_case = input.get("ignore_case").and_then(Value::as_bool).unwrap_or(false);
        let regex = RegexBuilder::new(pattern)
            .case_insensitive(ignore_case)
            .build()
            .with_context(|| format!("bad regular expression {pattern}"))?;
        let filter = optional_string(input, "glob")
            .map(|glob| Ok::<_, anyhow::Error>((glob_matcher(glob)?, glob.contains('/'))));
        let filter = filter.transpose()?;
        let base = self.0.resolve(optional_string(input, "path").unwrap_or(""))?;

        let mut matches = Vec::new();
        'files: for file in files_under(&base) {
            if let Some((matcher, by_path)) = &filter {
                let subject = if *by_path {
                    file.strip_prefix(&base).unwrap_or(&file)
                } else {
                    Path::new(file.file_name().unwrap_or_default())
                };
                if !matcher.is_match(subject) {
                    continue;
                }
            }
            if fs::metadata(&file).map_or(true, |m| m.len() > MAX_GREP_FILE_BYTES) {
                continue;
            }
            let Ok(bytes) = fs::read(&file) else { continue };
            if is_binary(&bytes) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            for (number, line) in text.lines().enumerate().filter(|(_, line)| regex.is_match(line)) {
                if matches.len() == MAX_GREP_MATCHES {
                    matches.push(format!("(stopped at {MAX_GREP_MATCHES} matches; narrow the search)"));
                    break 'files;
                }
                matches.push(format!(
                    "{}:{}: {}",
                    self.0.display(&file),
                    number + 1,
                    head(line.trim_end(), MAX_GREP_LINE_CHARS)
                ));
            }
        }
        if matches.is_empty() {
            return Ok(format!("No matches for {pattern}."));
        }
        Ok(matches.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    struct Fixture {
        repo: TempDir,
        outside: TempDir,
        tools: Vec<Box<dyn Tool>>,
    }

    fn fixture() -> Fixture {
        let repo = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let root = repo.path();
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join("README.md"), "# Title\nhello\n").unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {\n    println!(\"Hello\");\n}\n").unwrap();
        fs::write(root.join("src/nested/lib.rs"), "pub fn hello() {}\n").unwrap();
        fs::write(root.join("src/blob.bin"), b"hello\0world").unwrap();
        fs::write(root.join(".git/config"), "hello = from git\n").unwrap();
        fs::write(outside.path().join("secret.txt"), "hello secret\n").unwrap();
        let workspace = Workspace::new(root, &[]).unwrap();
        Fixture { tools: read_only(&workspace), repo, outside }
    }

    fn call(f: &Fixture, name: &str, input: Value) -> Result<String> {
        f.tools.iter().find(|t| t.spec().name == name).unwrap().call(&input)
    }

    #[test]
    fn reads_numbered_lines_in_chunks() {
        let f = fixture();
        assert_eq!(
            call(&f, "Read", json!({"file_path": "src/main.rs"})).unwrap(),
            "     1\tfn main() {\n     2\t    println!(\"Hello\");\n     3\t}"
        );
        assert_eq!(
            call(&f, "Read", json!({"file_path": "src/main.rs", "offset": 2, "limit": "1"})).unwrap(),
            "     2\t    println!(\"Hello\");\n(1 more lines; continue with offset 3)"
        );
        assert!(
            call(&f, "Read", json!({"file_path": "src/main.rs", "offset": 9}))
                .unwrap_err()
                .to_string()
                .contains("only 3 lines")
        );
        assert!(call(&f, "Read", json!({"file_path": "src/blob.bin"})).unwrap().contains("binary file"));
        assert!(call(&f, "Read", json!({"file_path": "src"})).unwrap_err().to_string().contains("is a directory"));
        assert!(call(&f, "Read", json!({})).unwrap_err().to_string().contains("`file_path`"));
        assert!(call(&f, "Read", json!({"file_path": "/src/main.rs"})).unwrap().starts_with("     1\tfn main()"));
    }

    #[test]
    fn refuses_paths_outside_the_workspace() {
        let f = fixture();
        let secret = f.outside.path().join("secret.txt");
        let escape = format!("../{}/secret.txt", f.outside.path().file_name().unwrap().to_string_lossy());
        for path in [secret.to_string_lossy().into_owned(), escape, "/etc/passwd".to_string()] {
            let error = call(&f, "Read", json!({"file_path": path})).unwrap_err().to_string();
            assert!(error.contains("outside") || error.contains("does not exist"), "{path}: {error}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, f.repo.path().join("link.txt")).unwrap();
            let error = call(&f, "Read", json!({"file_path": "link.txt"})).unwrap_err().to_string();
            assert!(error.contains("outside"), "{error}");
            assert!(
                !call(&f, "Grep", json!({"pattern": "secret"})).unwrap().contains("secret.txt"),
                "walks skip symlinks"
            );
        }
    }

    #[test]
    fn reads_extra_directories_by_absolute_path() {
        let f = fixture();
        let workspace = Workspace::new(f.repo.path(), &[f.outside.path().to_path_buf()]).unwrap();
        let secret = f.outside.path().join("secret.txt");
        let output = Read(workspace).call(&json!({"file_path": secret.to_string_lossy()})).unwrap();
        assert_eq!(output, "     1\thello secret");
    }

    #[test]
    fn globs_paths_relative_to_the_root() {
        let f = fixture();
        assert_eq!(call(&f, "Glob", json!({"pattern": "**/*.rs"})).unwrap(), "src/main.rs\nsrc/nested/lib.rs");
        assert_eq!(call(&f, "Glob", json!({"pattern": "*.rs", "path": "src"})).unwrap(), "src/main.rs");
        assert_eq!(call(&f, "Glob", json!({"pattern": "**/*.{md,bin}"})).unwrap(), "README.md\nsrc/blob.bin");
        assert_eq!(
            call(&f, "Glob", json!({"pattern": "**/config"})).unwrap(),
            "No files match **/config.",
            "skips .git"
        );
    }

    #[test]
    fn greps_text_files_with_filters() {
        let f = fixture();
        assert_eq!(
            call(&f, "Grep", json!({"pattern": "hello", "ignore_case": true})).unwrap(),
            "README.md:2: hello\nsrc/main.rs:2:     println!(\"Hello\");\nsrc/nested/lib.rs:1: pub fn hello() {}"
        );
        assert_eq!(
            call(&f, "Grep", json!({"pattern": "hello", "glob": "*.rs"})).unwrap(),
            "src/nested/lib.rs:1: pub fn hello() {}"
        );
        assert_eq!(
            call(&f, "Grep", json!({"pattern": "fn", "path": "src/nested"})).unwrap(),
            "src/nested/lib.rs:1: pub fn hello() {}"
        );
        assert_eq!(call(&f, "Grep", json!({"pattern": "nothing"})).unwrap(), "No matches for nothing.");
        assert!(call(&f, "Grep", json!({"pattern": "("})).unwrap_err().to_string().contains("bad regular expression"));
    }
}

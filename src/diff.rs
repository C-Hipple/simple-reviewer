use std::collections::{BTreeSet, HashMap};

/// Lines of one file that GitHub accepts review comments on (they appear in the diff).
#[derive(Debug, Default, Clone)]
pub struct FileLines {
    /// Old-file line numbers (removed and context lines): comment with side LEFT.
    pub left: BTreeSet<u64>,
    /// New-file line numbers (added and context lines): comment with side RIGHT.
    pub right: BTreeSet<u64>,
}

pub type DiffIndex = HashMap<String, FileLines>;

enum DiffEvent<'a> {
    File { path: String, old_path: Option<String>, new_path: Option<String> },
    Hunk { header: &'a str },
    Line { tag: char, old_line: Option<u64>, new_line: Option<u64>, text: &'a str },
    Other { text: &'a str },
}

/// Parse `@@ -old[,count] +new[,count] @@` into (old start, old count, new start, new count).
fn parse_hunk_header(line: &str) -> Option<(u64, u64, u64, u64)> {
    fn number(s: &str) -> Option<(u64, &str)> {
        let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        Some((s[..end].parse().ok()?, &s[end..]))
    }
    fn range(s: &str) -> Option<(u64, u64, &str)> {
        let (start, rest) = number(s)?;
        match rest.strip_prefix(',') {
            Some(rest) => {
                let (count, rest) = number(rest)?;
                Some((start, count, rest))
            }
            None => Some((start, 1, rest)),
        }
    }
    let (old_start, old_count, rest) = range(line.strip_prefix("@@ -")?)?;
    let (new_start, new_count, rest) = range(rest.strip_prefix(" +")?)?;
    rest.starts_with(" @@").then_some((old_start, old_count, new_start, new_count))
}

/// Decode a git C-style quoted path such as "caf\303\251.txt".
fn unquote(quoted: &str) -> String {
    let inner: Vec<char> = quoted.chars().collect();
    let inner = if inner.len() >= 2 { &inner[1..inner.len() - 1] } else { &[][..] };
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < inner.len() {
        let ch = inner[i];
        i += 1;
        if ch != '\\' {
            let mut buf = [0; 4];
            bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        let Some(&next) = inner.get(i) else { break };
        if ('0'..='7').contains(&next) {
            let digits: String = inner[i..].iter().take(3).take_while(|c| ('0'..='7').contains(*c)).collect();
            bytes.push(u32::from_str_radix(&digits, 8).unwrap_or(0) as u8);
            i += 3;
            continue;
        }
        i += 1;
        match next {
            'n' => bytes.push(b'\n'),
            't' => bytes.push(b'\t'),
            'r' => bytes.push(b'\r'),
            'a' => bytes.push(7),
            'b' => bytes.push(8),
            'f' => bytes.push(12),
            'v' => bytes.push(11),
            other => {
                let mut buf = [0; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Path from a `--- a/x` / `+++ b/x` header, or None for /dev/null.
fn header_path(rest: &str) -> Option<String> {
    let path = rest.split('\t').next().unwrap_or_default();
    let path = if path.starts_with('"') && path.ends_with('"') { unquote(path) } else { path.to_string() };
    if path == "/dev/null" {
        return None;
    }
    let stripped = path.strip_prefix("a/").or_else(|| path.strip_prefix("b/"));
    Some(stripped.map(str::to_string).unwrap_or(path))
}

fn walk_diff(diff: &str) -> Vec<DiffEvent<'_>> {
    let mut events = Vec::new();
    let mut old_path: Option<String> = None;
    let mut in_file = false;
    let (mut old_line, mut new_line) = (0u64, 0u64);
    let (mut old_left, mut new_left) = (0u64, 0u64);

    for line in diff.split('\n') {
        if old_left > 0 || new_left > 0 {
            // Inside a hunk: count lines so content like "--- foo" isn't mistaken for a header.
            let tag = line.chars().next().unwrap_or(' ');
            let text = line.get(1..).unwrap_or("");
            match tag {
                ' ' => {
                    events.push(DiffEvent::Line { tag, old_line: Some(old_line), new_line: Some(new_line), text });
                    old_line += 1;
                    new_line += 1;
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    continue;
                }
                '-' => {
                    events.push(DiffEvent::Line { tag, old_line: Some(old_line), new_line: None, text });
                    old_line += 1;
                    old_left = old_left.saturating_sub(1);
                    continue;
                }
                '+' => {
                    events.push(DiffEvent::Line { tag, old_line: None, new_line: Some(new_line), text });
                    new_line += 1;
                    new_left = new_left.saturating_sub(1);
                    continue;
                }
                '\\' => {
                    events.push(DiffEvent::Other { text: line });
                    continue;
                }
                _ => {
                    // Malformed hunk; fall back to header parsing.
                    old_left = 0;
                    new_left = 0;
                }
            }
        }

        if line.starts_with("diff --git ") {
            in_file = false;
            old_path = None;
            events.push(DiffEvent::Other { text: line });
        } else if let Some(rest) = line.strip_prefix("--- ") {
            old_path = header_path(rest);
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let new_path = header_path(rest);
            if let Some(path) = new_path.clone().or_else(|| old_path.clone()) {
                in_file = true;
                events.push(DiffEvent::File { path, old_path: old_path.clone(), new_path });
            }
        } else if let Some((old_start, old_count, new_start, new_count)) =
            in_file.then(|| parse_hunk_header(line)).flatten()
        {
            old_line = old_start;
            old_left = old_count;
            new_line = new_start;
            new_left = new_count;
            events.push(DiffEvent::Hunk { header: line });
        } else {
            events.push(DiffEvent::Other { text: line });
        }
    }
    events
}

/// Index of every line a review comment can be attached to, keyed by new path.
pub fn index_diff(diff: &str) -> DiffIndex {
    let mut index = DiffIndex::new();
    let mut current: Option<String> = None;
    for event in walk_diff(diff) {
        match event {
            DiffEvent::File { path, .. } => {
                index.entry(path.clone()).or_default();
                current = Some(path);
            }
            DiffEvent::Line { old_line, new_line, .. } => {
                let Some(lines) = current.as_ref().and_then(|path| index.get_mut(path)) else { continue };
                if let Some(n) = old_line {
                    lines.left.insert(n);
                }
                if let Some(n) = new_line {
                    lines.right.insert(n);
                }
            }
            _ => {}
        }
    }
    index
}

/// Rewrite a unified diff with explicit old/new line numbers on every line, so the model
/// can cite exact lines for inline comments instead of counting from hunk headers.
pub fn annotate_diff(diff: &str) -> String {
    let pad = |n: Option<u64>| format!("{:>6}", n.map(|n| n.to_string()).unwrap_or_default());
    let mut out: Vec<String> = Vec::new();
    for event in walk_diff(diff) {
        match event {
            DiffEvent::File { path, old_path, new_path } => {
                let label = match (&old_path, &new_path) {
                    (None, _) => format!("{path} (new file)"),
                    (_, None) => format!("{path} (deleted)"),
                    (Some(old), Some(new)) if old != new => format!("{path} (renamed from {old})"),
                    _ => path,
                };
                out.extend([String::new(), format!("=== FILE: {label}"), "   OLD    NEW |".to_string()]);
            }
            DiffEvent::Hunk { header } => out.push(header.to_string()),
            DiffEvent::Line { tag, old_line, new_line, text } => {
                out.push(format!("{} {} |{tag}{text}", pad(old_line), pad(new_line)));
            }
            DiffEvent::Other { text } => {
                // Keep binary/rename notices; drop git's own "diff --git"/index/mode noise.
                const KEEP: [&str; 4] = ["Binary files ", "rename from ", "rename to ", "(no textual diff"];
                if KEEP.iter().any(|prefix| text.starts_with(prefix)) {
                    out.push(text.to_string());
                }
            }
        }
    }
    out.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = r#"diff --git a/src/app.ts b/src/app.ts
index 1111111..2222222 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -1,4 +1,5 @@
 import x from 'x';
-const a = 1;
+const a = 2;
+const b = 3;

 export { a };
@@ -10,2 +11,2 @@ function f() {
--- not a header, a removed line starting with "-- "
+++ not a header either
 }
diff --git a/old.txt b/old.txt
deleted file mode 100644
index 3333333..0000000
--- a/old.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-one
-two
diff --git a/new.md b/new.md
new file mode 100644
index 0000000..4444444
--- /dev/null
+++ b/new.md
@@ -0,0 +1 @@
+hello
\ No newline at end of file
diff --git a/logo.png b/logo.png
new file mode 100644
index 0000000..5555555
Binary files /dev/null and b/logo.png differ
diff --git "a/caf\303\251 menu.txt" "b/caf\303\251 menu.txt"
index 6666666..7777777 100644
--- "a/caf\303\251 menu.txt"
+++ "b/caf\303\251 menu.txt"
@@ -3 +3 @@
-espresso
+latte
"#;

    fn lines(set: &BTreeSet<u64>) -> Vec<u64> {
        set.iter().copied().collect()
    }

    #[test]
    fn records_new_side_lines_for_added_and_context_lines() {
        let index = index_diff(DIFF);
        assert_eq!(lines(&index["src/app.ts"].right), [1, 2, 3, 4, 5, 11, 12]);
    }

    #[test]
    fn records_old_side_lines_for_removed_and_context_lines() {
        let index = index_diff(DIFF);
        assert_eq!(lines(&index["src/app.ts"].left), [1, 2, 3, 4, 10, 11]);
    }

    #[test]
    fn does_not_mistake_hunk_content_for_file_headers() {
        let index = index_diff(DIFF);
        assert!(!index.contains_key(r#"not a header, a removed line starting with "-- ""#));
        assert_eq!(index.len(), 4);
    }

    #[test]
    fn indexes_deleted_files_by_their_old_path_on_the_left() {
        let index = index_diff(DIFF);
        assert_eq!(lines(&index["old.txt"].left), [1, 2]);
        assert!(index["old.txt"].right.is_empty());
    }

    #[test]
    fn handles_new_files_and_no_newline_markers() {
        let index = index_diff(DIFF);
        assert_eq!(lines(&index["new.md"].right), [1]);
    }

    #[test]
    fn decodes_quoted_paths_with_octal_escapes() {
        let index = index_diff(DIFF);
        assert_eq!(lines(&index["café menu.txt"].right), [3]);
    }

    #[test]
    fn labels_files_and_numbers_every_line() {
        let annotated = annotate_diff(DIFF);
        assert!(annotated.contains("=== FILE: src/app.ts\n"));
        assert!(annotated.contains("\n     2        |-const a = 1;\n"));
        assert!(annotated.contains("\n            2 |+const a = 2;\n"));
        assert!(annotated.contains("\n     1      1 | import x from 'x';\n"));
    }

    #[test]
    fn marks_new_deleted_and_binary_files() {
        let annotated = annotate_diff(DIFF);
        assert!(annotated.contains("=== FILE: old.txt (deleted)"));
        assert!(annotated.contains("=== FILE: new.md (new file)"));
        assert!(annotated.contains("Binary files /dev/null and b/logo.png differ"));
    }

    #[test]
    fn drops_git_index_noise() {
        let annotated = annotate_diff(DIFF);
        assert!(!annotated.lines().any(|l| l.starts_with("index ") || l.starts_with("diff --git")));
    }

    #[test]
    fn parses_hunk_headers() {
        assert_eq!(parse_hunk_header("@@ -1,4 +1,5 @@"), Some((1, 4, 1, 5)));
        assert_eq!(parse_hunk_header("@@ -3 +3 @@ fn x()"), Some((3, 1, 3, 1)));
        assert_eq!(parse_hunk_header("@@ -1,x +1 @@"), None);
        assert_eq!(parse_hunk_header("@@ -1 +1"), None);
    }
}

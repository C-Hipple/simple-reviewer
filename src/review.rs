//! Turning the reviewer's findings into GitHub comments, the summary text and the merge gate.

use std::sync::LazyLock;

use regex_lite::Regex;

use crate::claude::{Comment, Review, Severity, Side, Verdict};
use crate::diff::DiffIndex;
use crate::github::ReviewComment;
use crate::text::truncate;

/// GitHub caps bodies at 65536 characters; leave headroom for the footer.
const MAX_BODY_CHARS: usize = 60_000;
const MAX_INLINE_COMMENTS: usize = 40;

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "🔴 **Critical**",
        Severity::Major => "🟠 **Major**",
        Severity::Minor => "🟡 **Minor**",
        Severity::Nit => "⚪ **Nit**",
    }
}

/// The severity, and which specialized review the comment is from.
fn comment_label(comment: &Comment) -> String {
    let severity = severity_label(comment.severity);
    comment.review.map_or_else(|| severity.to_string(), |review| format!("{severity} ({review})"))
}

pub fn stars(rating: u8) -> String {
    let filled = usize::from(rating.min(5));
    format!("{}{}", "★".repeat(filled), "☆".repeat(5 - filled))
}

/// Map a path the model wrote back to a path in the diff, tolerating common slips.
fn resolve_path(path: &str, index: &DiffIndex) -> Option<String> {
    static SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+\((new file|deleted|renamed from .*)\)$").unwrap());
    let candidates = [
        path.to_string(),
        path.strip_prefix("./").unwrap_or(path).to_string(),
        path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")).unwrap_or(path).to_string(),
        SUFFIX.replace(path, "").into_owned(),
    ];
    candidates.into_iter().find(|candidate| index.contains_key(candidate))
}

pub fn format_comment_body(comment: &Comment) -> String {
    let label = comment_label(comment);
    let body = truncate(comment.body.trim(), MAX_BODY_CHARS);
    if body.starts_with("```") { format!("{label}\n\n{body}") } else { format!("{label}: {body}") }
}

pub struct Placement {
    /// Comments GitHub will accept inline (the line is part of the diff).
    pub inline: Vec<ReviewComment>,
    /// Comments that have to go in the summary instead.
    pub unplaced: Vec<Comment>,
}

/// Split the model's comments into ones GitHub will accept inline and ones that have to go in
/// the summary, most severe first.
pub fn place_comments(comments: &[Comment], index: &DiffIndex) -> Placement {
    let mut inline: Vec<ReviewComment> = Vec::new();
    let mut unplaced = Vec::new();
    let mut by_severity: Vec<&Comment> = comments.iter().collect();
    by_severity.sort_by_key(|c| c.severity);

    for comment in by_severity {
        let path = resolve_path(&comment.path, index);
        let valid = path.as_ref().and_then(|p| index.get(p)).map(|lines| match comment.side {
            Side::Left => &lines.left,
            Side::Right => &lines.right,
        });
        let (Some(path), Some(valid)) = (path, valid) else {
            unplaced.push(comment.clone());
            continue;
        };
        if !valid.contains(&comment.line) || inline.len() >= MAX_INLINE_COMMENTS {
            unplaced.push(comment.clone());
            continue;
        }
        // A multi-line range must lie within one hunk: every line in between must be in the diff.
        let range = comment
            .start_line
            .filter(|&start| start < comment.line && (start..comment.line).all(|n| valid.contains(&n)));
        inline.push(ReviewComment {
            path,
            line: comment.line,
            side: comment.side,
            start_line: range,
            start_side: range.map(|_| comment.side),
            body: format_comment_body(comment),
        });
    }
    Placement { inline, unplaced }
}

#[derive(Debug, PartialEq)]
pub struct Gate {
    pub passed: bool,
    /// Why the gate failed; empty when it passed.
    pub reasons: Vec<String>,
}

/// The CI merge gate: no critical/major findings, rating at or above the threshold, no "request changes".
pub fn evaluate_gate(review: &Review, min_rating: u8) -> Gate {
    let mut reasons = Vec::new();
    let blocking = review.comments.iter().filter(|c| c.severity.is_blocking()).count();
    if blocking > 0 {
        reasons.push(format!("{blocking} critical/major finding(s)"));
    }
    if review.rating < min_rating {
        reasons.push(format!("rating {}/5 is below the required {min_rating}/5", review.rating));
    }
    if review.verdict == Verdict::RequestChanges && reasons.is_empty() {
        reasons.push("the reviewer requested changes".to_string());
    }
    Gate { passed: reasons.is_empty(), reasons }
}

/// One review's part of the summary.
pub struct Section<'a> {
    pub title: &'a str,
    pub status: String,
    /// None when the review could not run.
    pub review: Option<&'a Review>,
}

pub struct BodyOptions<'a> {
    /// How the reviewer is named ("Claude Code" or a model).
    pub name: &'a str,
    /// The lowest rating; None when a review could not run.
    pub rating: Option<u8>,
    pub status: &'a str,
    pub unplaced: &'a [Comment],
    pub footer: &'a str,
}

/// ": ★★★★☆ (4/5)", or nothing without a rating.
pub fn rating_suffix(rating: Option<u8>) -> String {
    rating.map(|rating| format!(": {} ({rating}/5)", stars(rating))).unwrap_or_default()
}

/// The summary: every review's result joined into one text. A lone review needs no headings of
/// its own.
pub fn build_review_body(sections: &[Section], options: &BodyOptions) -> String {
    let mut parts =
        vec![format!("### {} review{}", options.name, rating_suffix(options.rating)), options.status.to_string()];
    for section in sections {
        if sections.len() > 1 {
            parts.push(format!("#### {}{}", section.title, rating_suffix(section.review.map(|r| r.rating))));
            parts.push(section.status.clone());
        }
        if let Some(review) = section.review.filter(|r| !r.summary.trim().is_empty()) {
            parts.push(review.summary.trim().to_string());
        }
    }
    if !options.unplaced.is_empty() {
        let items: Vec<String> = options
            .unplaced
            .iter()
            .map(|c| {
                let old = if c.side == Side::Left { "old " } else { "" };
                let start = c.start_line.map(|s| format!("{s}-")).unwrap_or_default();
                format!("{} · `{}` {old}line {start}{}\n\n{}", comment_label(c), c.path, c.line, c.body.trim())
            })
            .collect();
        parts.push(format!(
            "<details><summary>{} comment(s) on lines outside the diff</summary>\n\n{}\n\n</details>",
            options.unplaced.len(),
            items.join("\n\n---\n\n")
        ));
    }
    format!("{}\n\n{}", truncate(&parts.join("\n\n"), MAX_BODY_CHARS), options.footer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::index_diff;

    const DIFF: &str = "diff --git a/a.ts b/a.ts
--- a/a.ts
+++ b/a.ts
@@ -1,3 +1,4 @@
 one
-two
+TWO
+three
 four
";

    fn comment(f: impl FnOnce(&mut Comment)) -> Comment {
        let mut c = Comment {
            path: "a.ts".into(),
            line: 2,
            start_line: None,
            side: Side::Right,
            severity: Severity::Minor,
            body: "Consider this.".into(),
            review: None,
        };
        f(&mut c);
        c
    }

    fn review(f: impl FnOnce(&mut Review)) -> Review {
        let mut r = Review { rating: 5, verdict: Verdict::Approve, summary: "Adds a thing.".into(), comments: vec![] };
        f(&mut r);
        r
    }

    #[test]
    fn keeps_comments_on_diff_lines_inline_and_moves_the_rest() {
        let placement = place_comments(
            &[
                comment(|c| c.line = 3),
                comment(|c| {
                    c.side = Side::Left;
                    c.body = "removed line".into();
                }),
                comment(|c| {
                    c.line = 40;
                    c.body = "outside the diff".into();
                }),
                comment(|c| c.path = "missing.ts".into()),
            ],
            &index_diff(DIFF),
        );
        let inline: Vec<_> = placement.inline.iter().map(|c| (c.path.as_str(), c.line, c.side)).collect();
        assert_eq!(inline, [("a.ts", 3, Side::Right), ("a.ts", 2, Side::Left)]);
        let unplaced: Vec<_> = placement.unplaced.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(unplaced, ["outside the diff", "Consider this."]);
    }

    #[test]
    fn tolerates_prefixes_and_annotation_suffixes_in_paths() {
        let placement = place_comments(
            &[comment(|c| c.path = "b/a.ts".into()), comment(|c| c.path = "a.ts (new file)".into())],
            &index_diff(DIFF),
        );
        assert_eq!(placement.inline.len(), 2);
        assert!(placement.inline.iter().all(|c| c.path == "a.ts"));
    }

    #[test]
    fn keeps_multi_line_ranges_only_when_every_line_is_in_the_diff() {
        let placement = place_comments(
            &[
                comment(|c| {
                    c.start_line = Some(1);
                    c.line = 3;
                }),
                comment(|c| {
                    c.start_line = Some(1);
                    c.line = 3;
                    c.side = Side::Left;
                }),
            ],
            &index_diff(DIFF),
        );
        assert_eq!(placement.inline[0].start_line, Some(1));
        assert_eq!(placement.inline[0].start_side, Some(Side::Right));
        // LEFT lines 1..3 exist (one, two, four), so the range is kept on that side too.
        assert_eq!(placement.inline[1].start_line, Some(1));
    }

    #[test]
    fn drops_ranges_with_gaps() {
        let diff = "diff --git a/b.ts b/b.ts\n--- a/b.ts\n+++ b/b.ts\n@@ -1 +1 @@\n-x\n+y\n@@ -9 +9 @@\n-x\n+y\n";
        let placement = place_comments(
            &[comment(|c| {
                c.path = "b.ts".into();
                c.start_line = Some(1);
                c.line = 9;
            })],
            &index_diff(diff),
        );
        assert_eq!(placement.inline[0].start_line, None);
        assert_eq!(placement.inline[0].start_side, None);
    }

    #[test]
    fn puts_the_most_severe_comments_first_and_labels_them() {
        let placement = place_comments(
            &[
                comment(|c| c.severity = Severity::Nit),
                comment(|c| {
                    c.severity = Severity::Critical;
                    c.line = 3;
                }),
            ],
            &index_diff(DIFF),
        );
        assert!(placement.inline[0].body.contains("Critical"));
        assert!(placement.inline[1].body.contains("Nit"));
    }

    #[test]
    fn body_shows_rating_status_summary_unplaced_comments_and_footer() {
        let unplaced = [comment(|c| {
            c.line = 40;
            c.severity = Severity::Major;
            c.body = "Outside the diff.".into();
        })];
        let review = review(|r| r.rating = 3);
        let body = build_review_body(
            &[Section { title: "General", status: "❌ **Blocking**".into(), review: Some(&review) }],
            &BodyOptions {
                name: "Claude Code",
                rating: Some(3),
                status: "❌ **Blocking**",
                unplaced: &unplaced,
                footer: "<sub>abcdef1</sub>",
            },
        );
        assert!(body.contains("★★★☆☆ (3/5)"));
        assert_eq!(body.matches("Blocking").count(), 1);
        assert!(!body.contains("General"), "a lone review has no section heading");
        assert!(body.contains("Adds a thing."));
        assert!(body.contains("1 comment(s) on lines outside the diff"));
        assert!(body.contains("`a.ts` line 40"));
        assert!(body.contains("abcdef1"));
    }

    #[test]
    fn body_joins_the_reviews_and_labels_their_comments() {
        let (general, security) = (review(|_| {}), review(|r| r.summary = "Not safe to merge.".into()));
        let unplaced = [comment(|c| c.review = Some("Security"))];
        let section = |title, review| Section { title, status: format!("{title} status"), review };
        let body = build_review_body(
            &[section("General", Some(&general)), section("Security", Some(&security)), section("Slop", None)],
            &BodyOptions {
                name: "Claude Code",
                rating: None,
                status: "overall",
                unplaced: &unplaced,
                footer: "footer",
            },
        );
        let expected = "### Claude Code review

overall

#### General: ★★★★★ (5/5)

General status

Adds a thing.

#### Security: ★★★★★ (5/5)

Security status

Not safe to merge.

#### Slop

Slop status

<details>";
        assert!(body.starts_with(expected), "{body}");
        assert!(body.contains("🟡 **Minor** (Security) · `a.ts` line 2"), "{body}");
    }

    #[test]
    fn renders_stars() {
        assert_eq!(stars(1), "★☆☆☆☆");
        assert_eq!(stars(5), "★★★★★");
    }

    #[test]
    fn gate_passes_a_clean_review_at_or_above_the_threshold() {
        assert_eq!(evaluate_gate(&review(|r| r.rating = 4), 4), Gate { passed: true, reasons: vec![] });
        let review = review(|r| {
            r.rating = 3;
            r.verdict = Verdict::Comment;
        });
        assert!(evaluate_gate(&review, 3).passed);
    }

    #[test]
    fn gate_fails_on_blocking_findings_a_low_rating_or_requested_changes() {
        let blocked = review(|r| {
            r.comments = vec![comment(|c| c.severity = Severity::Critical), comment(|c| c.severity = Severity::Nit)]
        });
        assert_eq!(evaluate_gate(&blocked, 4).reasons, ["1 critical/major finding(s)"]);
        assert!(evaluate_gate(&review(|r| r.rating = 3), 4).reasons[0].contains("below the required 4/5"));
        let changes = review(|r| {
            r.rating = 4;
            r.verdict = Verdict::RequestChanges;
        });
        assert_eq!(evaluate_gate(&changes, 3).reasons, ["the reviewer requested changes"]);
    }
}

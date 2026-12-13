import { SEVERITIES, type ClaudeComment, type ClaudeReview, type Severity } from './claude.ts';
import type { DiffIndex } from './diff.ts';
import type { ReviewComment, ReviewEvent } from './github.ts';

/** GitHub caps bodies at 65536 characters; leave headroom for the footer. */
const MAX_BODY_CHARS = 60_000;
const MAX_INLINE_COMMENTS = 40;

const SEVERITY_LABEL: Record<Severity, string> = {
  critical: '🔴 **Critical**',
  major: '🟠 **Major**',
  minor: '🟡 **Minor**',
  nit: '⚪ **Nit**',
};

export function stars(rating: number): string {
  return '★'.repeat(rating) + '☆'.repeat(5 - rating);
}

function truncate(text: string, max: number): string {
  return text.length <= max ? text : `${text.slice(0, max)}\n\n…(truncated)`;
}

/** Map a path the model wrote back to a path in the diff, tolerating common slips. */
function resolvePath(path: string, index: DiffIndex): string | undefined {
  const candidates = [
    path,
    path.replace(/^\.\//, ''),
    path.replace(/^[ab]\//, ''),
    path.replace(/\s+\((new file|deleted|renamed from .*)\)$/, ''),
  ];
  return candidates.find((candidate) => index.has(candidate));
}

export function formatCommentBody(comment: ClaudeComment): string {
  const label = SEVERITY_LABEL[comment.severity];
  const body = truncate(comment.body.trim(), MAX_BODY_CHARS);
  return body.startsWith('```') ? `${label}\n\n${body}` : `${label}: ${body}`;
}

/**
 * Split the model's comments into ones GitHub will accept inline (the line is part of the
 * diff) and ones that have to go in the review body instead.
 */
export function placeComments(
  comments: ClaudeComment[],
  index: DiffIndex,
): { inline: ReviewComment[]; unplaced: ClaudeComment[] } {
  const inline: ReviewComment[] = [];
  const unplaced: ClaudeComment[] = [];
  const bySeverity = [...comments].sort((a, b) => SEVERITIES.indexOf(a.severity) - SEVERITIES.indexOf(b.severity));

  for (const comment of bySeverity) {
    const path = resolvePath(comment.path, index);
    const lines = path === undefined ? undefined : index.get(path);
    const valid = lines && (comment.side === 'LEFT' ? lines.left : lines.right);
    if (path === undefined || !valid?.has(comment.line) || inline.length >= MAX_INLINE_COMMENTS) {
      unplaced.push(comment);
      continue;
    }
    const placed: ReviewComment = { path, line: comment.line, side: comment.side, body: formatCommentBody(comment) };
    const start = comment.start_line;
    // A multi-line range must lie within one hunk: every line in between must be in the diff.
    if (start !== undefined && start < comment.line) {
      let contiguous = true;
      for (let n = start; n < comment.line; n++) contiguous &&= valid.has(n);
      if (contiguous) {
        placed.start_line = start;
        placed.start_side = comment.side;
      }
    }
    inline.push(placed);
  }
  return { inline, unplaced };
}

export interface Decision {
  event: ReviewEvent;
  /** Why an "approve" verdict was not turned into an approval, if it wasn't. */
  heldBack?: string;
}

export function decideEvent(review: ClaudeReview, options: { autoApprove: boolean; approveMinRating: number }): Decision {
  if (review.verdict !== 'approve') return { event: 'COMMENT' };
  const blocking = review.comments.filter((c) => c.severity === 'critical' || c.severity === 'major').length;
  if (blocking > 0) return { event: 'COMMENT', heldBack: `${blocking} critical/major comment(s)` };
  if (review.rating < options.approveMinRating) {
    return { event: 'COMMENT', heldBack: `rating is below the auto-approve threshold of ${options.approveMinRating}` };
  }
  if (!options.autoApprove) return { event: 'COMMENT', heldBack: 'auto-approve is turned off' };
  return { event: 'APPROVE' };
}

export interface Gate {
  passed: boolean;
  /** Why the gate failed; empty when it passed. */
  reasons: string[];
}

/** The CI merge gate: no critical/major findings, rating at or above the threshold, no "request changes". */
export function evaluateGate(review: ClaudeReview, minRating: number): Gate {
  const reasons: string[] = [];
  const blocking = review.comments.filter((c) => c.severity === 'critical' || c.severity === 'major').length;
  if (blocking > 0) reasons.push(`${blocking} critical/major finding(s)`);
  if (review.rating < minRating) reasons.push(`rating ${review.rating}/5 is below the required ${minRating}/5`);
  if (review.verdict === 'request_changes' && reasons.length === 0) reasons.push('the reviewer requested changes');
  return { passed: reasons.length === 0, reasons };
}

export function buildReviewBody(
  review: ClaudeReview,
  options: { decision: Decision; unplaced: ClaudeComment[]; headSha: string; status?: string; footer?: string },
): string {
  const { decision, unplaced } = options;
  let status: string;
  if (options.status) status = options.status;
  else if (decision.event === 'APPROVE') status = '✅ **Approved**: looks good to merge.';
  else if (review.verdict === 'approve') status = `👍 **Looks good**, but not auto-approved (${decision.heldBack}).`;
  else if (review.verdict === 'request_changes') status = '🛑 **Needs changes** before merging.';
  else status = '💬 **Changes suggested.**';

  const parts = [`### Claude Code review: ${stars(review.rating)} (${review.rating}/5)`, status];
  if (review.summary.trim()) parts.push(review.summary.trim());

  if (unplaced.length > 0) {
    const items = unplaced.map((c) => {
      const where = `\`${c.path}\` ${c.side === 'LEFT' ? 'old ' : ''}line ${c.start_line ? `${c.start_line}-` : ''}${c.line}`;
      return `${SEVERITY_LABEL[c.severity]} · ${where}\n\n${c.body.trim()}`;
    });
    parts.push(
      `<details><summary>${unplaced.length} comment(s) on lines outside the diff</summary>\n\n${items.join('\n\n---\n\n')}\n\n</details>`,
    );
  }

  const footer = options.footer ?? `<sub>Automated review of ${options.headSha.slice(0, 7)} by Claude Code. Comment \`/review\` to run it again.</sub>`;
  return `${truncate(parts.join('\n\n'), MAX_BODY_CHARS)}\n\n${footer}`;
}

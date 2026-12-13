import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import type { ClaudeComment, ClaudeReview } from '../src/claude.ts';
import { indexDiff } from '../src/diff.ts';
import { buildReviewBody, decideEvent, evaluateGate, placeComments, stars } from '../src/review.ts';

const DIFF = `diff --git a/a.ts b/a.ts
--- a/a.ts
+++ b/a.ts
@@ -1,3 +1,4 @@
 one
-two
+TWO
+three
 four
`;

const comment = (overrides: Partial<ClaudeComment>): ClaudeComment => ({
  path: 'a.ts',
  line: 2,
  side: 'RIGHT',
  severity: 'minor',
  body: 'Consider this.',
  ...overrides,
});

const review = (overrides: Partial<ClaudeReview>): ClaudeReview => ({
  rating: 5,
  verdict: 'approve',
  summary: 'Adds a thing.',
  comments: [],
  ...overrides,
});

describe('placeComments', () => {
  const index = indexDiff(DIFF);

  it('keeps comments on diff lines inline and moves the rest to the body', () => {
    const { inline, unplaced } = placeComments(
      [
        comment({ line: 3 }),
        comment({ line: 2, side: 'LEFT', body: 'removed line' }),
        comment({ line: 40, body: 'outside the diff' }),
        comment({ path: 'missing.ts' }),
      ],
      index,
    );
    assert.deepEqual(
      inline.map((c) => [c.path, c.line, c.side]),
      [
        ['a.ts', 3, 'RIGHT'],
        ['a.ts', 2, 'LEFT'],
      ],
    );
    assert.deepEqual(
      unplaced.map((c) => c.body),
      ['outside the diff', 'Consider this.'],
    );
  });

  it('tolerates a/ b/ prefixes and annotation suffixes in paths', () => {
    const { inline } = placeComments([comment({ path: 'b/a.ts' }), comment({ path: 'a.ts (new file)' })], index);
    assert.equal(inline.length, 2);
    assert.ok(inline.every((c) => c.path === 'a.ts'));
  });

  it('keeps multi-line ranges only when every line is in the diff', () => {
    const { inline } = placeComments([comment({ start_line: 1, line: 3 }), comment({ start_line: 1, line: 3, side: 'LEFT' })], index);
    assert.equal(inline[0]?.start_line, 1);
    assert.equal(inline[0]?.start_side, 'RIGHT');
    // LEFT lines 1..3 exist (one, two, four), so the range is kept on that side too.
    assert.equal(inline[1]?.start_line, 1);
  });

  it('puts the most severe comments first and labels them', () => {
    const { inline } = placeComments([comment({ severity: 'nit' }), comment({ severity: 'critical', line: 3 })], index);
    assert.match(inline[0]!.body, /Critical/);
    assert.match(inline[1]!.body, /Nit/);
  });
});

describe('decideEvent', () => {
  const options = { autoApprove: true, approveMinRating: 4 };

  it('approves a clean, highly rated PR', () => {
    assert.deepEqual(decideEvent(review({}), options), { event: 'APPROVE' });
  });

  it('only comments when the verdict is not approve', () => {
    assert.equal(decideEvent(review({ verdict: 'request_changes', rating: 2 }), options).event, 'COMMENT');
    assert.equal(decideEvent(review({ verdict: 'comment', rating: 3 }), options).event, 'COMMENT');
  });

  it('holds back approval with blocking comments, a low rating, or auto-approve off', () => {
    assert.match(decideEvent(review({ comments: [comment({ severity: 'major' })] }), options).heldBack!, /critical\/major/);
    assert.match(decideEvent(review({ rating: 4 }), { ...options, approveMinRating: 5 }).heldBack!, /threshold of 5/);
    assert.match(decideEvent(review({}), { ...options, autoApprove: false }).heldBack!, /turned off/);
  });
});

describe('buildReviewBody', () => {
  it('shows the rating, status, summary and unplaced comments', () => {
    const body = buildReviewBody(review({ rating: 3, verdict: 'comment' }), {
      decision: { event: 'COMMENT' },
      unplaced: [comment({ line: 40, severity: 'major', body: 'Outside the diff.' })],
      headSha: 'abcdef1234567',
    });
    assert.match(body, /★★★☆☆ \(3\/5\)/);
    assert.match(body, /Changes suggested/);
    assert.match(body, /Adds a thing\./);
    assert.match(body, /1 comment\(s\) on lines outside the diff/);
    assert.match(body, /`a\.ts` line 40/);
    assert.match(body, /abcdef1/);
  });

  it('says when an approve verdict was held back', () => {
    const body = buildReviewBody(review({}), {
      decision: { event: 'COMMENT', heldBack: 'auto-approve is turned off' },
      unplaced: [],
      headSha: 'abcdef1',
    });
    assert.match(body, /Looks good.*auto-approve is turned off/);
  });

  it('renders stars', () => {
    assert.equal(stars(1), '★☆☆☆☆');
    assert.equal(stars(5), '★★★★★');
  });
});

describe('evaluateGate', () => {
  it('passes a clean review at or above the threshold', () => {
    assert.deepEqual(evaluateGate(review({ rating: 4 }), 4), { passed: true, reasons: [] });
    assert.equal(evaluateGate(review({ rating: 3, verdict: 'comment' }), 3).passed, true);
  });

  it('fails on critical/major findings, a low rating or a request for changes', () => {
    const blocked = evaluateGate(review({ comments: [comment({ severity: 'critical' }), comment({ severity: 'nit' })] }), 4);
    assert.deepEqual(blocked.reasons, ['1 critical/major finding(s)']);
    assert.match(evaluateGate(review({ rating: 3 }), 4).reasons[0]!, /below the required 4\/5/);
    assert.deepEqual(evaluateGate(review({ rating: 4, verdict: 'request_changes' }), 3).reasons, ['the reviewer requested changes']);
  });
});

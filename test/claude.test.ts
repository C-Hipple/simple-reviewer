import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { ClaudeError, buildArgs, buildPrompt, parseClaudeOutput, validateReview } from '../src/claude.ts';

const validReview = { rating: 4, verdict: 'approve', summary: 'ok', comments: [] };

describe('buildArgs', () => {
  it('runs headless, read-only and restricted, with the review schema', () => {
    const args = buildArgs({ bin: 'claude', cwd: '/tmp', prompt: '', timeoutMs: 1000, model: 'opus', addDirs: ['/meta'] });
    for (const flag of ['-p', '--restricted', '--strict-mcp-config', '--no-session-persistence', '--disable-slash-commands']) {
      assert.ok(args.includes(flag), `missing ${flag}`);
    }
    assert.equal(args[args.indexOf('--tools') + 1], 'Read,Grep,Glob');
    assert.equal(args[args.indexOf('--output-format') + 1], 'json');
    assert.equal(args[args.indexOf('--model') + 1], 'opus');
    assert.equal(args[args.indexOf('--add-dir') + 1], '/meta');
    assert.ok(JSON.parse(args[args.indexOf('--json-schema') + 1]!).properties.rating);
  });

  it('appends repository-specific instructions to the system prompt', () => {
    const args = buildArgs({ bin: 'claude', cwd: '/tmp', prompt: '', timeoutMs: 1000, extraInstructions: 'We use tabs.' });
    assert.match(args[args.indexOf('--append-system-prompt') + 1]!, /We use tabs\.$/);
  });
});

describe('buildPrompt', () => {
  const base = {
    repo: 'o/r',
    number: 7,
    title: 'Add thing',
    body: null,
    author: 'dev',
    baseRef: 'main',
    headRef: 'feature',
    headSha: 'abc',
    annotatedDiff: '=== FILE: a.ts',
    diffFile: undefined,
    hasCheckout: true,
  };

  it('wraps PR content in an untrusted block and inlines the diff', () => {
    const prompt = buildPrompt(base);
    assert.match(prompt, /<pull_request>[\s\S]*=== FILE: a\.ts[\s\S]*<\/pull_request>/);
    assert.match(prompt, /\(no description\)/);
  });

  it('points at the diff file instead when the diff is large', () => {
    const prompt = buildPrompt({ ...base, diffFile: '/meta/pr.diff' });
    assert.match(prompt, /\/meta\/pr\.diff/);
    assert.doesNotMatch(prompt, /=== FILE/);
  });
});

describe('parseClaudeOutput', () => {
  it('reads the structured review, cost and turns', () => {
    const run = parseClaudeOutput(
      JSON.stringify({ subtype: 'success', is_error: false, structured_output: validReview, total_cost_usd: 0.5, num_turns: 3 }),
      0,
    );
    assert.equal(run.review.rating, 4);
    assert.equal(run.costUsd, 0.5);
    assert.equal(run.numTurns, 3);
  });

  it('falls back to parsing the result text', () => {
    const run = parseClaudeOutput(JSON.stringify({ subtype: 'success', is_error: false, result: JSON.stringify(validReview) }), 0);
    assert.equal(run.review.verdict, 'approve');
  });

  it('reports CLI errors and garbage output', () => {
    assert.throws(
      () => parseClaudeOutput(JSON.stringify({ subtype: 'error_max_turns', is_error: true, result: 'too many turns' }), 1),
      /too many turns/,
    );
    assert.throws(() => parseClaudeOutput('not json', 1, 'auth failed'), /auth failed/);
  });
});

describe('validateReview', () => {
  it('rejects out-of-range ratings and unknown verdicts', () => {
    assert.throws(() => validateReview({ ...validReview, rating: 6 }), ClaudeError);
    assert.throws(() => validateReview({ ...validReview, verdict: 'lgtm' }), ClaudeError);
    assert.throws(() => validateReview(null), ClaudeError);
  });

  it('drops malformed comments and normalizes the rest', () => {
    const review = validateReview({
      ...validReview,
      comments: [
        { path: 'a.ts', line: 3, side: 'RIGHT', severity: 'major', body: 'x', start_line: 5 },
        { path: 'a.ts', line: 0, side: 'RIGHT', severity: 'major', body: 'bad line' },
        { line: 3, body: 'no path' },
        { path: 'b.ts', line: 2, side: 'weird', severity: 'weird', body: 'y' },
      ],
    });
    assert.equal(review.comments.length, 2);
    assert.equal(review.comments[0]!.start_line, undefined, 'start_line after line is dropped');
    assert.equal(review.comments[1]!.side, 'RIGHT');
    assert.equal(review.comments[1]!.severity, 'minor');
  });
});

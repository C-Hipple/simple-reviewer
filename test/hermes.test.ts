import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { ClaudeError } from '../src/claude.ts';
import { DEFAULT_HERMES_MODEL, buildHermesArgs, buildHermesPrompt, extractJson, hermesConfig, parseHermesOutput } from '../src/hermes.ts';

const validReview = { rating: 4, verdict: 'approve', summary: 'ok', comments: [] };

describe('buildHermesArgs', () => {
  it('runs one-shot on OpenRouter with file tools only and repository rules ignored', () => {
    const args = buildHermesArgs({ bin: 'hermes', cwd: '/tmp', prompt: 'Review #7', timeoutMs: 1000 }, '/h/usage.json');
    assert.equal(args[args.indexOf('--provider') + 1], 'openrouter');
    assert.equal(args[args.indexOf('-m') + 1], DEFAULT_HERMES_MODEL);
    assert.equal(args[args.indexOf('-t') + 1], 'file');
    assert.equal(args[args.indexOf('--usage-file') + 1], '/h/usage.json');
    assert.ok(args.includes('--ignore-rules'));
    assert.match(args[args.indexOf('-z') + 1]!, /Review #7$/);
  });

  it('uses the given model', () => {
    const args = buildHermesArgs({ bin: 'hermes', cwd: '/tmp', prompt: '', timeoutMs: 1000, model: 'openai/gpt-5' }, 'u');
    assert.equal(args[args.indexOf('-m') + 1], 'openai/gpt-5');
  });
});

describe('buildHermesPrompt', () => {
  it('carries the reviewer instructions, the schema and the owner’s instructions', () => {
    const prompt = buildHermesPrompt('Review #7', 'We use tabs.');
    assert.match(prompt, /expert code reviewer/);
    assert.match(prompt, /read_file and search_files/);
    assert.match(prompt, /"required":\["rating","verdict","summary","comments"\]/);
    assert.match(prompt, /We use tabs\./);
    assert.ok(prompt.indexOf('We use tabs.') < prompt.indexOf('Review #7'));
  });
});

describe('hermesConfig', () => {
  it('sets the reasoning effort when given', () => {
    assert.match(hermesConfig('high'), /reasoning_effort: "high"/);
    assert.doesNotMatch(hermesConfig(undefined), /reasoning_effort/);
  });
});

describe('extractJson', () => {
  it('reads bare JSON, fenced JSON and JSON wrapped in prose', () => {
    assert.deepEqual(extractJson(JSON.stringify(validReview)), validReview);
    assert.deepEqual(extractJson('Here it is:\n```json\n' + JSON.stringify(validReview) + '\n```\n'), validReview);
    assert.deepEqual(extractJson('Review: ' + JSON.stringify(validReview) + ' done.'), validReview);
    assert.equal(extractJson('no json here'), undefined);
  });
});

describe('parseHermesOutput', () => {
  it('reads the review, cost and API calls', () => {
    const run = parseHermesOutput(JSON.stringify(validReview), 0, '', { estimated_cost_usd: 0.3, api_calls: 5, failed: false });
    assert.equal(run.review.rating, 4);
    assert.equal(run.costUsd, 0.3);
    assert.equal(run.numTurns, 5);
  });

  it('leaves the cost out when Hermes does not know it', () => {
    const run = parseHermesOutput(JSON.stringify(validReview), 0, '', { estimated_cost_usd: 0, cost_status: 'unknown' });
    assert.equal(run.costUsd, undefined);
  });

  it('fails when the run failed even though Hermes exited 0', () => {
    assert.throws(
      () => parseHermesOutput('', 0, 'API call failed after 3 retries', { failed: true }),
      /run reported failed.*API call failed/,
    );
    assert.throws(() => parseHermesOutput('', 1, 'boom', undefined), /exit 1/);
  });

  it('fails when the answer holds no review', () => {
    assert.throws(
      () => parseHermesOutput('I could not review this.', 0, '', { failed: false }),
      (error: unknown) => error instanceof ClaudeError && /no JSON review/.test(error.message),
    );
  });
});

import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { describe, it } from 'node:test';
import { routeEvent, verifySignature } from '../src/webhooks.ts';

const options = { reviewDrafts: false, reviewOnPush: true };
const base = { installation: { id: 42 }, repository: { full_name: 'o/r' } };
const pr = (overrides: object = {}) => ({ number: 7, state: 'open', draft: false, ...overrides });

describe('verifySignature', () => {
  const body = Buffer.from('{"hello":"world"}');
  const good = `sha256=${createHmac('sha256', 's3cret').update(body).digest('hex')}`;

  it('accepts a correct signature', () => {
    assert.equal(verifySignature('s3cret', body, good), true);
  });

  it('rejects wrong, missing or malformed signatures', () => {
    assert.equal(verifySignature('other', body, good), false);
    assert.equal(verifySignature('s3cret', Buffer.from('tampered'), good), false);
    assert.equal(verifySignature('s3cret', body, undefined), false);
    assert.equal(verifySignature('s3cret', body, 'sha1=abc'), false);
    assert.equal(verifySignature('s3cret', body, 'sha256=short'), false);
  });
});

describe('routeEvent: pull_request', () => {
  for (const action of ['opened', 'reopened', 'ready_for_review', 'synchronize']) {
    it(`reviews on ${action}`, () => {
      const routed = routeEvent('pull_request', { ...base, action, pull_request: pr() }, options);
      assert.deepEqual(routed, {
        action: 'review',
        request: { installationId: 42, repo: 'o/r', number: 7, trigger: `pull_request.${action}`, manual: false },
      });
    });
  }

  it('ignores other actions, drafts and closed PRs', () => {
    assert.equal(routeEvent('pull_request', { ...base, action: 'labeled', pull_request: pr() }, options).action, 'ignore');
    assert.equal(routeEvent('pull_request', { ...base, action: 'opened', pull_request: pr({ draft: true }) }, options).action, 'ignore');
    assert.equal(routeEvent('pull_request', { ...base, action: 'opened', pull_request: pr({ state: 'closed' }) }, options).action, 'ignore');
  });

  it('respects REVIEW_DRAFTS and REVIEW_ON_PUSH', () => {
    const draft = { ...base, action: 'opened', pull_request: pr({ draft: true }) };
    assert.equal(routeEvent('pull_request', draft, { ...options, reviewDrafts: true }).action, 'review');
    const push = { ...base, action: 'synchronize', pull_request: pr() };
    assert.equal(routeEvent('pull_request', push, { ...options, reviewOnPush: false }).action, 'ignore');
  });
});

describe('routeEvent: /review comments', () => {
  const comment = (overrides: object = {}) => ({
    ...base,
    action: 'created',
    issue: { number: 7, state: 'open', pull_request: {} },
    comment: { body: '/review', author_association: 'MEMBER', user: { login: 'dev', type: 'User' }, ...overrides },
  });

  it('queues a manual review for trusted commenters', () => {
    const routed = routeEvent('issue_comment', comment(), options);
    assert.equal(routed.action, 'review');
    assert.equal(routed.action === 'review' && routed.request.manual, true);
  });

  it('ignores untrusted commenters, bots, other comments and plain issues', () => {
    assert.equal(routeEvent('issue_comment', comment({ author_association: 'NONE' }), options).action, 'ignore');
    assert.equal(routeEvent('issue_comment', comment({ user: { login: 'x[bot]', type: 'Bot' } }), options).action, 'ignore');
    assert.equal(routeEvent('issue_comment', comment({ body: 'looks good' }), options).action, 'ignore');
    const issue = { ...comment(), issue: { number: 7, state: 'open' } };
    assert.equal(routeEvent('issue_comment', issue, options).action, 'ignore');
  });
});

describe('routeEvent: other events', () => {
  it('ignores unhandled events', () => {
    assert.equal(routeEvent('push', base, options).action, 'ignore');
  });
});

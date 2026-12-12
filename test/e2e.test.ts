/**
 * End to end: a signed webhook goes in, a review comes out. GitHub is a local fake that
 * checks auth, `claude` is test/fixtures/fake-claude.mjs, and the PR head is checked out
 * from a real local git repository.
 */
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHmac, generateKeyPairSync, verify } from 'node:crypto';
import { mkdtempSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, beforeEach, describe, it } from 'node:test';
import type { Config } from '../src/config.ts';
import { createAppServer, type AppServer } from '../src/server.ts';

const SECRET = 'webhook-secret';
const INSTALLATION_TOKEN = 'ghs_installation_token';
const FAKE_CLAUDE = join(import.meta.dirname, 'fixtures', 'fake-claude.mjs');

const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });

interface Recorded {
  method: string;
  path: string;
  auth: string | undefined;
  body: any;
}

function listen(server: Server): Promise<string> {
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(`http://127.0.0.1:${(server.address() as AddressInfo).port}`)));
}

function readJson(req: IncomingMessage): Promise<any> {
  return new Promise((resolve) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const text = Buffer.concat(chunks).toString();
      resolve(text ? JSON.parse(text) : undefined);
    });
  });
}

function git(cwd: string, ...args: string[]): string {
  return execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@example.com', ...args], { cwd }).toString().trim();
}

describe('webhook to posted review', () => {
  let github: Server;
  let app: AppServer;
  let appUrl: string;
  let requests: Recorded[];
  let claudeLog: string;
  let headSha: string;
  let repoDir: string;
  const diff = `diff --git a/hello.txt b/hello.txt
--- a/hello.txt
+++ b/hello.txt
@@ -1 +1,2 @@
 hello
+world
`;

  before(async () => {
    // A real repository for the checkout step, including a symlink that must not survive as one.
    repoDir = mkdtempSync(join(tmpdir(), 'reviewer-repo-'));
    git(repoDir, 'init', '-q');
    writeFileSync(join(repoDir, 'hello.txt'), 'hello\nworld\n');
    symlinkSync('/etc/hostname', join(repoDir, 'link'));
    git(repoDir, 'add', '.');
    git(repoDir, 'commit', '-qm', 'head');
    headSha = git(repoDir, 'rev-parse', 'HEAD');

    github = createServer(async (req, res) => {
      const path = req.url ?? '';
      const body = await readJson(req);
      requests.push({ method: req.method!, path, auth: req.headers.authorization, body });
      const json = (status: number, value: unknown) => {
        res.writeHead(status, { 'content-type': 'application/json' });
        res.end(JSON.stringify(value));
      };
      const appJwtValid = () => {
        const [header, payload, signature] = (req.headers.authorization ?? '').replace('Bearer ', '').split('.');
        return verify('sha256', Buffer.from(`${header}.${payload}`), publicKey, Buffer.from(signature ?? '', 'base64url'));
      };

      if (path === '/app') return appJwtValid() ? json(200, { slug: 'test-reviewer' }) : json(401, {});
      if (path === '/app/installations/42/access_tokens') {
        return appJwtValid() ? json(201, { token: INSTALLATION_TOKEN, expires_at: new Date(Date.now() + 3600_000).toISOString() }) : json(401, {});
      }
      if (req.headers.authorization !== `token ${INSTALLATION_TOKEN}`) return json(401, { message: 'bad token' });
      if (path === '/repos/o/r/pulls/7' && req.headers.accept === 'application/vnd.github.diff') {
        res.writeHead(200, { 'content-type': 'text/plain' });
        return res.end(diff);
      }
      if (path === '/repos/o/r/pulls/7') {
        return json(200, {
          number: 7,
          title: 'Add world',
          body: 'Says hello to the world.',
          state: 'open',
          draft: false,
          html_url: 'https://github.com/o/r/pull/7',
          user: { login: 'dev' },
          head: { sha: headSha, ref: 'feature' },
          base: { sha: 'base', ref: 'main', repo: { full_name: 'o/r', clone_url: repoDir } },
        });
      }
      if (path === '/repos/o/r/pulls/7/reviews' && req.method === 'POST') {
        return json(200, { id: 1000, html_url: 'https://github.com/o/r/pull/7#pullrequestreview-1000' });
      }
      if (path.startsWith('/repos/o/r/pulls/7/reviews?')) {
        return json(200, [
          { id: 5, state: 'APPROVED', user: { login: 'test-reviewer[bot]' } },
          { id: 6, state: 'APPROVED', user: { login: 'human' } },
          { id: 1000, state: 'COMMENTED', user: { login: 'test-reviewer[bot]' } },
        ]);
      }
      if (path === '/repos/o/r/pulls/7/reviews/5/dismissals') return json(200, {});
      json(404, { message: `unexpected ${req.method} ${path}` });
    });
    const githubUrl = await listen(github);

    const workDir = mkdtempSync(join(tmpdir(), 'reviewer-work-'));
    claudeLog = join(workDir, 'claude.log');
    process.env.FAKE_CLAUDE_LOG = claudeLog;
    process.env.GITHUB_TOKEN_SHOULD_NOT_LEAK = 'x';
    const config: Config = {
      port: 0,
      host: '127.0.0.1',
      publicUrl: undefined,
      dashboardPassword: undefined,
      githubApiUrl: githubUrl,
      appId: '123',
      privateKey: privateKey.export({ type: 'pkcs1', format: 'pem' }).toString(),
      webhookSecret: SECRET,
      claudeBin: FAKE_CLAUDE,
      claudeModel: undefined,
      claudeEffort: undefined,
      claudeMaxBudgetUsd: undefined,
      claudeTimeoutMs: 30_000,
      reviewInstructions: undefined,
      checkout: true,
      workDir,
      maxConcurrentReviews: 1,
      autoApprove: true,
      approveMinRating: 4,
      reviewDrafts: false,
      reviewOnPush: true,
      envFile: join(workDir, '.env'),
    };
    app = createAppServer(config);
    appUrl = await listen(app.server);
  });

  after(() => {
    app.server.close();
    github.close();
    delete process.env.FAKE_CLAUDE_OUTPUT;
    delete process.env.FAKE_CLAUDE_LOG;
    delete process.env.GITHUB_TOKEN_SHOULD_NOT_LEAK;
  });

  beforeEach(() => {
    requests = [];
    writeFileSync(claudeLog, '');
  });

  async function sendWebhook(event: string, payload: object, secret = SECRET): Promise<Response> {
    const body = JSON.stringify(payload);
    return fetch(`${appUrl}/webhook`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-github-event': event,
        'x-github-delivery': 'test-delivery',
        'x-hub-signature-256': `sha256=${createHmac('sha256', secret).update(body).digest('hex')}`,
      },
      body,
    });
  }

  const opened = {
    action: 'opened',
    installation: { id: 42 },
    repository: { full_name: 'o/r' },
    pull_request: { number: 7, state: 'open', draft: false, user: { login: 'dev' } },
  };

  const postedReviews = () => requests.filter((r) => r.method === 'POST' && r.path === '/repos/o/r/pulls/7/reviews');

  it('approves a good PR with inline comments, after checking it out safely', async () => {
    process.env.FAKE_CLAUDE_OUTPUT = JSON.stringify({
      rating: 5,
      verdict: 'approve',
      summary: 'Adds a second line.',
      comments: [{ path: 'hello.txt', line: 2, side: 'RIGHT', severity: 'nit', body: 'Maybe capitalize?' }],
    });
    const response = await sendWebhook('pull_request', opened);
    assert.equal(response.status, 202);
    await app.reviewer()!.idle();

    const [review, ...extra] = postedReviews();
    assert.equal(extra.length, 0);
    assert.equal(review!.body.event, 'APPROVE');
    assert.equal(review!.body.commit_id, headSha);
    assert.match(review!.body.body, /★★★★★ \(5\/5\)/);
    assert.deepEqual(review!.body.comments, [{ path: 'hello.txt', line: 2, side: 'RIGHT', body: '⚪ **Nit**: Maybe capitalize?' }]);
    assert.equal(requests.filter((r) => r.path.includes('dismissals')).length, 0, 'approvals are not dismissed');

    const call = JSON.parse(readFileSync(claudeLog, 'utf8').trim());
    assert.equal(call.checkedOut, true, 'PR head is checked out in the working directory');
    assert.equal(call.linkIsSymlink, false, 'symlinks are checked out as plain files');
    assert.equal(call.sawGithubEnv, false, 'GITHUB_* variables are not passed to Claude');
    assert.ok(call.args.includes('--restricted'));
    assert.match(call.prompt, /Says hello to the world\./);
    assert.match(call.prompt, / {7}2 \|\+world/);

    const [record] = app.reviewer()!.records;
    assert.equal(record!.status, 'posted');
    assert.equal(record!.rating, 5);
    assert.equal(record!.costUsd, 0.42);
  });

  it('comments instead of approving, moves bad lines to the body and dismisses its old approval', async () => {
    process.env.FAKE_CLAUDE_OUTPUT = JSON.stringify({
      rating: 2,
      verdict: 'request_changes',
      summary: 'Has a bug.',
      comments: [
        { path: 'hello.txt', line: 2, side: 'RIGHT', severity: 'major', body: 'This breaks parsing.' },
        { path: 'hello.txt', line: 50, side: 'RIGHT', severity: 'minor', body: 'Outside the diff.' },
      ],
    });
    await sendWebhook('pull_request', { ...opened, action: 'synchronize' });
    await app.reviewer()!.idle();

    const [review] = postedReviews();
    assert.equal(review!.body.event, 'COMMENT');
    assert.equal(review!.body.comments.length, 1);
    assert.match(review!.body.body, /Needs changes/);
    assert.match(review!.body.body, /Outside the diff\./);
    const dismissals = requests.filter((r) => r.path.includes('dismissals'));
    assert.deepEqual(
      dismissals.map((r) => r.path),
      ['/repos/o/r/pulls/7/reviews/5/dismissals'],
      'only this app’s own approval is dismissed',
    );
  });

  it('retries without inline comments when GitHub rejects them', async () => {
    process.env.FAKE_CLAUDE_OUTPUT = JSON.stringify({
      rating: 3,
      verdict: 'comment',
      summary: 'Fine-ish.',
      comments: [{ path: 'hello.txt', line: 2, side: 'RIGHT', severity: 'minor', body: 'Note.' }],
    });
    // GitHub can still reject a comment we consider valid; fail the first review POST with 422.
    const originalFetch = globalThis.fetch;
    let rejected = false;
    globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      if (!rejected && String(input).endsWith('/repos/o/r/pulls/7/reviews') && init?.method === 'POST') {
        rejected = true;
        return new Response(JSON.stringify({ message: 'Line could not be resolved' }), { status: 422 });
      }
      return originalFetch(input, init);
    }) as typeof fetch;
    try {
      await sendWebhook('pull_request', opened);
      await app.reviewer()!.idle();
    } finally {
      globalThis.fetch = originalFetch;
    }
    const [review] = postedReviews();
    assert.equal(rejected, true);
    assert.deepEqual(review!.body.comments, []);
    assert.match(review!.body.body, /1 comment\(s\) on lines outside the diff[\s\S]*Note\./);
  });

  it('records a failure when Claude Code fails, without posting', async () => {
    process.env.FAKE_CLAUDE_FAIL = '1';
    try {
      await sendWebhook('pull_request', opened);
      await app.reviewer()!.idle();
    } finally {
      delete process.env.FAKE_CLAUDE_FAIL;
    }
    assert.equal(postedReviews().length, 0);
    const [record] = app.reviewer()!.records;
    assert.equal(record!.status, 'failed');
    assert.match(record!.detail!, /simulated failure/);
  });

  it('rejects unsigned webhooks and ignores events it does not handle', async () => {
    const bad = await sendWebhook('pull_request', opened, 'wrong-secret');
    assert.equal(bad.status, 401);
    const ignored = await sendWebhook('pull_request', { ...opened, action: 'labeled' });
    assert.equal(ignored.status, 200);
    assert.match(((await ignored.json()) as { ignored: string }).ignored, /labeled/);
    const ping = await sendWebhook('ping', { zen: 'hi' });
    assert.equal(ping.status, 200);
    assert.equal(requests.length, 0);
  });

  it('serves the dashboard locally but not through a tunnel', async () => {
    const local = await fetch(`${appUrl}/`);
    assert.equal(local.status, 200);
    assert.match(await local.text(), /Recent reviews/);
    const proxied = await fetch(`${appUrl}/`, { headers: { 'x-forwarded-for': '203.0.113.9' } });
    assert.equal(proxied.status, 404);
    const health = await fetch(`${appUrl}/healthz`, { headers: { 'x-forwarded-for': '203.0.113.9' } });
    assert.equal(health.status, 200);
  });
});

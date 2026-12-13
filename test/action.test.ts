/**
 * End to end for the GitHub Actions entry point: runs `node src/action.ts` the way action.yml
 * does, against a fake GitHub API, the fake claude binary and a real local git repository.
 */
import assert from 'node:assert/strict';
import { execFile, execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, beforeEach, describe, it } from 'node:test';

const TOKEN = 'ghs_actions_token';
const ROOT = join(import.meta.dirname, '..');
const FAKE_CLAUDE = join(import.meta.dirname, 'fixtures', 'fake-claude.mjs');
const FAKE_HERMES = join(import.meta.dirname, 'fixtures', 'fake-hermes.mjs');

interface Recorded {
  method: string;
  path: string;
  body: any;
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

describe('GitHub Action', () => {
  let github: Server;
  let githubUrl: string;
  let requests: Recorded[];
  let work: string;
  let claudeLog: string;
  let hermesLog: string;
  let headSha: string;
  let repoDir: string;
  let draft: boolean;
  let existingComments: object[];
  const diff = `diff --git a/hello.txt b/hello.txt
--- a/hello.txt
+++ b/hello.txt
@@ -1 +1,2 @@
 hello
+world
`;

  before(async () => {
    repoDir = mkdtempSync(join(tmpdir(), 'action-repo-'));
    git(repoDir, 'init', '-q');
    writeFileSync(join(repoDir, 'hello.txt'), 'hello\nworld\n');
    git(repoDir, 'add', '.');
    git(repoDir, 'commit', '-qm', 'head');
    headSha = git(repoDir, 'rev-parse', 'HEAD');

    github = createServer(async (req, res) => {
      const path = req.url ?? '';
      const body = await readJson(req);
      requests.push({ method: req.method!, path, body });
      const json = (status: number, value: unknown) => {
        res.writeHead(status, { 'content-type': 'application/json' });
        res.end(JSON.stringify(value));
      };
      if (req.headers.authorization !== `token ${TOKEN}`) return json(401, { message: 'bad token' });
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
          draft,
          html_url: 'https://github.com/o/r/pull/7',
          user: { login: 'dev' },
          head: { sha: headSha, ref: 'feature' },
          base: { sha: 'base', ref: 'main', repo: { full_name: 'o/r', clone_url: repoDir } },
        });
      }
      if (path === '/repos/o/r/pulls/7/reviews' && req.method === 'POST') return json(200, { id: 1, html_url: 'r' });
      if (path.startsWith('/repos/o/r/issues/7/comments?')) return json(200, existingComments);
      if (path === '/repos/o/r/issues/7/comments' && req.method === 'POST') return json(201, { id: 9, html_url: 'https://c/new' });
      if (path === '/repos/o/r/issues/comments/4' && req.method === 'PATCH') return json(403, { message: 'not yours' });
      if (path.startsWith('/repos/o/r/issues/comments/') && req.method === 'PATCH') return json(200, { id: 3, html_url: 'https://c/3' });
      json(404, { message: `unexpected ${req.method} ${path}` });
    });
    await new Promise<void>((resolve) => github.listen(0, '127.0.0.1', resolve));
    githubUrl = `http://127.0.0.1:${(github.address() as AddressInfo).port}`;
  });

  after(() => github.close());

  beforeEach(() => {
    requests = [];
    draft = false;
    existingComments = [];
    work = mkdtempSync(join(tmpdir(), 'action-work-'));
    claudeLog = join(work, 'claude.log');
    writeFileSync(claudeLog, '');
    hermesLog = join(work, 'hermes.log');
    writeFileSync(hermesLog, '');
  });

  function runAction(review: object | undefined, extraEnv: Record<string, string> = {}) {
    const eventPath = join(work, 'event.json');
    writeFileSync(eventPath, JSON.stringify({ action: 'synchronize', pull_request: { number: 7 } }));
    const outputFile = join(work, 'output');
    const summaryFile = join(work, 'summary');
    writeFileSync(outputFile, '');
    writeFileSync(summaryFile, '');
    const env: NodeJS.ProcessEnv = {
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      GITHUB_ACTIONS: 'true',
      GITHUB_REPOSITORY: 'o/r',
      GITHUB_EVENT_NAME: 'pull_request',
      GITHUB_EVENT_PATH: eventPath,
      GITHUB_API_URL: githubUrl,
      GITHUB_SERVER_URL: 'https://github.com',
      GITHUB_RUN_ID: '55',
      GITHUB_OUTPUT: outputFile,
      GITHUB_STEP_SUMMARY: summaryFile,
      ACTIONS_RUNTIME_TOKEN: 'secret-runtime-token',
      RUNNER_TEMP: work,
      REVIEWER_GITHUB_TOKEN: TOKEN,
      REVIEWER_CLAUDE_BIN: FAKE_CLAUDE,
      REVIEWER_HERMES_BIN: FAKE_HERMES,
      ANTHROPIC_API_KEY: 'sk-test',
      CLAUDE_CODE_OAUTH_TOKEN: '',
      FAKE_CLAUDE_LOG: claudeLog,
      FAKE_HERMES_LOG: hermesLog,
      ...(review ? { FAKE_CLAUDE_OUTPUT: JSON.stringify(review) } : {}),
      ...extraEnv,
    };
    return new Promise<{ code: number; stdout: string; outputs: string; summary: string }>((resolve) => {
      execFile('node', [join(ROOT, 'src', 'action.ts')], { env, cwd: work }, (error, stdout) => {
        resolve({
          code: error ? (typeof error.code === 'number' ? error.code : 1) : 0,
          stdout,
          outputs: readFileSync(outputFile, 'utf8'),
          summary: readFileSync(summaryFile, 'utf8'),
        });
      });
    });
  }

  const readLog = (file: string) =>
    readFileSync(file, 'utf8')
      .split('\n')
      .filter(Boolean)
      .map((line) => JSON.parse(line));
  const claudeCalls = () => readLog(claudeLog);
  const hermesCalls = () => readLog(hermesLog);
  const posted = (method: string, prefix: string) => requests.filter((r) => r.method === method && r.path.startsWith(prefix));

  it('passes a good PR, posts inline comments and a summary comment', async () => {
    const result = await runAction({
      rating: 5,
      verdict: 'approve',
      summary: 'Adds a second line.',
      comments: [{ path: 'hello.txt', line: 2, side: 'RIGHT', severity: 'nit', body: 'Maybe capitalize?' }],
    });
    assert.equal(result.code, 0, result.stdout);

    const [review] = posted('POST', '/repos/o/r/pulls/7/reviews');
    assert.equal(review!.body.event, 'COMMENT', 'never approves with the Actions token');
    assert.equal(review!.body.commit_id, headSha);
    assert.deepEqual(review!.body.comments.map((c: any) => c.line), [2]);

    const [summary] = posted('POST', '/repos/o/r/issues/7/comments');
    assert.match(summary!.body.body, /^<!-- simple-reviewer:summary -->/);
    assert.match(summary!.body.body, /★★★★★ \(5\/5\)/);
    assert.match(summary!.body.body, /Passed/);
    assert.match(summary!.body.body, /actions\/runs\/55/);
    assert.match(result.summary, /Passed/, 'job summary is written');
    assert.match(result.outputs, /^passed=true$/m);
    assert.match(result.outputs, /^rating=5$/m);

    const [call] = claudeCalls();
    assert.equal(call.checkedOut, true);
    assert.equal(call.sawGithubEnv, false, 'GITHUB_* variables are not passed to Claude');
    assert.ok(call.args.includes('--restricted'));
  });

  it('fails the job on blocking findings and edits the earlier summary in place', async () => {
    existingComments = [
      { id: 2, body: '<!-- simple-reviewer:summary --> by a human', html_url: 'x', user: { login: 'dev', type: 'User' } },
      { id: 3, body: '<!-- simple-reviewer:summary -->\nold', html_url: 'x', user: { login: 'github-actions[bot]', type: 'Bot' } },
    ];
    const result = await runAction({
      rating: 2,
      verdict: 'request_changes',
      summary: 'Has a bug.',
      comments: [{ path: 'hello.txt', line: 2, side: 'RIGHT', severity: 'major', body: 'This breaks parsing.' }],
    });
    assert.equal(result.code, 1);
    assert.match(result.stdout, /::error title=Claude Code%3A major,file=hello.txt,line=2::This breaks parsing\./);
    assert.match(result.stdout, /::error::Claude Code review: 1 critical\/major finding\(s\); rating 2\/5 is below the required 4\/5/);
    assert.equal(posted('POST', '/repos/o/r/issues/7/comments').length, 0);
    const [edit] = posted('PATCH', '/repos/o/r/issues/comments/');
    assert.equal(edit!.path, '/repos/o/r/issues/comments/3', 'only the bot’s own summary is edited');
    assert.match(edit!.body.body, /Blocking/);
    assert.match(result.outputs, /^passed=false$/m);
  });

  it('posts a new summary when the earlier one belongs to another bot', async () => {
    existingComments = [
      { id: 4, body: '<!-- simple-reviewer:summary -->\nold', html_url: 'x', user: { login: 'github-actions[bot]', type: 'Bot' } },
    ];
    const result = await runAction({ rating: 5, verdict: 'approve', summary: 'Good.', comments: [] });
    assert.equal(result.code, 0, result.stdout);
    assert.equal(posted('PATCH', '/repos/o/r/issues/comments/4').length, 1);
    assert.equal(posted('POST', '/repos/o/r/issues/7/comments').length, 1);
    assert.match(result.outputs, /^summary-url=https:\/\/c\/new$/m);
  });

  it('only warns when blocking is off', async () => {
    const result = await runAction(
      { rating: 3, verdict: 'comment', summary: 'Meh.', comments: [] },
      { REVIEWER_BLOCKING: 'false' },
    );
    assert.equal(result.code, 0);
    assert.match(result.stdout, /::warning::Claude Code review: rating 3\/5/);
    assert.equal(posted('POST', '/repos/o/r/pulls/7/reviews').length, 0, 'no review without inline comments');
  });

  it('respects min-rating', async () => {
    const result = await runAction({ rating: 3, verdict: 'comment', summary: 'OK.', comments: [] }, { REVIEWER_MIN_RATING: '3' });
    assert.equal(result.code, 0);
  });

  it('skips drafts without running Claude', async () => {
    draft = true;
    const result = await runAction({ rating: 1, verdict: 'request_changes', summary: '', comments: [] });
    assert.equal(result.code, 0);
    assert.match(result.stdout, /::notice::#7 is a draft/);
    assert.equal(claudeCalls().length, 0);
  });

  it('fails the job and says so on the PR when Claude Code fails', async () => {
    const result = await runAction(undefined, { FAKE_CLAUDE_FAIL: '1' });
    assert.equal(result.code, 1);
    assert.match(result.stdout, /::error::Claude Code review failed: .*simulated failure/);
    const [summary] = posted('POST', '/repos/o/r/issues/7/comments');
    assert.match(summary!.body.body, /could not run/);
  });

  describe('with agent hermes', () => {
    const hermesEnv = (answer: string, extra: Record<string, string> = {}) => ({
      REVIEWER_AGENT: 'hermes',
      OPENROUTER_API_KEY: 'sk-or-test-key',
      FAKE_HERMES_OUTPUT: answer,
      ...extra,
    });

    it('reviews with Hermes on OpenRouter and posts as Hermes', async () => {
      const review = {
        rating: 2,
        verdict: 'request_changes',
        summary: 'Leaks the token ghs_actions_token.',
        comments: [{ path: 'hello.txt', line: 2, side: 'RIGHT', severity: 'major', body: 'This breaks parsing.' }],
      };
      const result = await runAction(undefined, hermesEnv('Here is my review:\n```json\n' + JSON.stringify(review) + '\n```'));
      assert.equal(result.code, 1, result.stdout);
      assert.equal(claudeCalls().length, 0, 'Claude Code is not run');

      const [call] = hermesCalls();
      assert.equal(call.checkedOut, true);
      assert.equal(call.sawGithubEnv, false, 'GITHUB_* variables are not passed to Hermes');
      assert.equal(call.sawAnthropicKey, false, 'Anthropic credentials are not passed to Hermes');
      assert.equal(call.env.OPENROUTER_API_KEY, 'sk-or-test-key');
      assert.equal(call.env.HERMES_WRITE_SAFE_ROOT, call.cwd, 'writes are confined to the checkout');
      assert.equal(call.env.HERMES_HOME, call.env.HOME);
      assert.equal(call.args[call.args.indexOf('-m') + 1], 'anthropic/claude-opus-5.5');
      assert.equal(call.args[call.args.indexOf('-t') + 1], 'file');

      assert.match(result.stdout, /::error title=Hermes%3A major,file=hello.txt,line=2::This breaks parsing\./);
      const [summary] = posted('POST', '/repos/o/r/issues/7/comments');
      assert.match(summary!.body.body, /### Hermes review: ★★☆☆☆ \(2\/5\)/);
      assert.doesNotMatch(summary!.body.body, /ghs_actions_token/, 'the GitHub token is redacted');
      assert.match(summary!.body.body, /\[redacted\]/);
      assert.match(result.outputs, /^cost-usd=0\.17$/m);
    });

    it('passes the model input through', async () => {
      const answer = JSON.stringify({ rating: 5, verdict: 'approve', summary: 'Good.', comments: [] });
      const result = await runAction(undefined, hermesEnv(answer, { REVIEWER_MODEL: 'openai/gpt-5' }));
      assert.equal(result.code, 0, result.stdout);
      const [call] = hermesCalls();
      assert.equal(call.args[call.args.indexOf('-m') + 1], 'openai/gpt-5');
    });

    it('fails the job when the Hermes run fails, even though it exits 0', async () => {
      const result = await runAction(undefined, hermesEnv('', { FAKE_HERMES_FAIL: '1' }));
      assert.equal(result.code, 1);
      assert.match(result.stdout, /::error::Hermes review failed: .*simulated failure/);
      const [summary] = posted('POST', '/repos/o/r/issues/7/comments');
      assert.match(summary!.body.body, /### Hermes review[\s\S]*could not run/);
    });

    it('fails clearly without an OpenRouter key', async () => {
      const result = await runAction(undefined, hermesEnv('{}', { OPENROUTER_API_KEY: '' }));
      assert.equal(result.code, 1);
      assert.match(result.stdout, /No OpenRouter API key/);
      assert.equal(hermesCalls().length, 0);
    });
  });
});

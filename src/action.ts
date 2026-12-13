/**
 * GitHub Actions entry point. Runs inside the target repository's CI on a pull request:
 * reviews the PR head with Claude Code, posts inline comments plus one summary comment that is
 * updated in place on every push, and fails the job when the review finds blocking problems,
 * so a required status check keeps the PR from merging.
 *
 * Inputs arrive as REVIEWER_* environment variables set by action.yml.
 */
import { appendFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildPrompt, runClaude, type ClaudeComment, type ClaudeReview } from './claude.ts';
import { annotateDiff, indexDiff } from './diff.ts';
import { checkoutCommit } from './git.ts';
import { GitHubClient, GitHubError, type PullRequest } from './github.ts';
import { buildReviewBody, evaluateGate, placeComments, stars, type Gate } from './review.ts';

const MARKER = '<!-- simple-reviewer:summary -->';
const MAX_INLINE_DIFF_CHARS = 200_000;

interface ActionInputs {
  token: string;
  repo: string;
  apiUrl: string;
  runUrl: string | undefined;
  claudeBin: string;
  model: string | undefined;
  effort: string | undefined;
  maxBudgetUsd: string | undefined;
  timeoutMs: number;
  instructions: string | undefined;
  minRating: number;
  blocking: boolean;
  reviewDrafts: boolean;
  checkout: boolean;
  prNumber: number | undefined;
  workRoot: string;
}

function env(name: string): string | undefined {
  const value = process.env[name]?.trim();
  return value ? value : undefined;
}

function flag(name: string, fallback: boolean): boolean {
  const value = env(name);
  return value === undefined ? fallback : /^(1|true|yes|on)$/i.test(value);
}

function int(name: string, fallback: number): number {
  const value = env(name);
  if (value === undefined) return fallback;
  const parsed = Number.parseInt(value, 10);
  if (!Number.isFinite(parsed)) throw new Error(`${name} must be an integer, got "${value}"`);
  return parsed;
}

export function readInputs(): ActionInputs {
  const token = env('REVIEWER_GITHUB_TOKEN') ?? env('GITHUB_TOKEN');
  if (!token) throw new Error('No GitHub token: pass `github-token` (defaults to github.token)');
  const repo = env('GITHUB_REPOSITORY');
  if (!repo) throw new Error('GITHUB_REPOSITORY is not set; this entry point runs inside GitHub Actions');
  const minRating = int('REVIEWER_MIN_RATING', 4);
  if (minRating < 1 || minRating > 5) throw new Error('min-rating must be between 1 and 5');
  const server = env('GITHUB_SERVER_URL');
  const runId = env('GITHUB_RUN_ID');
  const prNumber = env('REVIEWER_PR_NUMBER');
  return {
    token,
    repo,
    apiUrl: (env('GITHUB_API_URL') ?? 'https://api.github.com').replace(/\/+$/, ''),
    runUrl: server && runId ? `${server}/${repo}/actions/runs/${runId}` : undefined,
    claudeBin: env('REVIEWER_CLAUDE_BIN') ?? 'claude',
    model: env('REVIEWER_MODEL') ?? 'claude-opus-5-5',
    effort: env('REVIEWER_EFFORT') ?? 'high',
    maxBudgetUsd: env('REVIEWER_MAX_BUDGET_USD'),
    timeoutMs: int('REVIEWER_TIMEOUT_MINUTES', 20) * 60_000,
    instructions: env('REVIEWER_INSTRUCTIONS'),
    minRating,
    blocking: flag('REVIEWER_BLOCKING', true),
    reviewDrafts: flag('REVIEWER_REVIEW_DRAFTS', false),
    checkout: flag('REVIEWER_CHECKOUT', true),
    prNumber: prNumber ? Number.parseInt(prNumber, 10) : undefined,
    workRoot: env('RUNNER_TEMP') ?? tmpdir(),
  };
}

/** The PR this run is about: from the pull_request event, or the `pr-number` input. */
async function findPrNumber(inputs: ActionInputs): Promise<number | undefined> {
  if (inputs.prNumber) return inputs.prNumber;
  const eventPath = env('GITHUB_EVENT_PATH');
  if (!eventPath) return undefined;
  const event = JSON.parse(await readFile(eventPath, 'utf8')) as { pull_request?: { number?: number } };
  return event.pull_request?.number;
}

// --- Workflow commands (https://docs.github.com/actions/reference/workflow-commands) ---

function escapeData(value: string): string {
  return value.replace(/%/g, '%25').replace(/\r/g, '%0D').replace(/\n/g, '%0A');
}

function escapeProperty(value: string): string {
  return escapeData(value).replace(/:/g, '%3A').replace(/,/g, '%2C');
}

function command(name: string, message: string, properties: Record<string, string | number> = {}): void {
  const props = Object.entries(properties)
    .map(([key, value]) => `${key}=${escapeProperty(String(value))}`)
    .join(',');
  process.stdout.write(`::${name}${props ? ` ${props}` : ''}::${escapeData(message)}\n`);
}

async function setOutputs(outputs: Record<string, string | number | boolean | undefined>): Promise<void> {
  const file = env('GITHUB_OUTPUT');
  if (!file) return;
  const lines = Object.entries(outputs)
    .filter(([, value]) => value !== undefined)
    .map(([key, value]) => `${key}=${String(value)}\n`);
  await appendFile(file, lines.join(''));
}

async function writeStepSummary(markdown: string): Promise<void> {
  const file = env('GITHUB_STEP_SUMMARY');
  if (file) await appendFile(file, `${markdown}\n`);
}

// --- Summary comment ---

export function gateStatus(gate: Gate, blocking: boolean): string {
  if (gate.passed) return '✅ **Passed**: no blocking issues found.';
  const why = gate.reasons.join('; ');
  return blocking ? `🛑 **Blocking**: ${why}. This check fails until it is fixed.` : `⚠️ **Issues found**: ${why}.`;
}

function summaryFooter(sha: string, runUrl: string | undefined): string {
  const run = runUrl ? ` · [workflow run](${runUrl})` : '';
  return `<sub>Claude Code review of ${sha.slice(0, 7)}${run}. Updated on every push; re-run the job to review again.</sub>`;
}

/** Create the summary comment, or edit the one an earlier run left. */
async function upsertSummary(gh: GitHubClient, repo: string, number: number, body: string): Promise<string> {
  const text = `${MARKER}\n${body}`;
  const comments = await gh.listIssueComments(repo, number);
  const existing = comments.findLast((c) => c.body?.includes(MARKER) && c.user?.type === 'Bot');
  if (existing) {
    try {
      return (await gh.updateIssueComment(repo, existing.id, text)).html_url;
    } catch (error) {
      // The earlier summary was posted by a different identity (e.g. github-actions before
      // switching to an App token), which this token can't edit: start a new one.
      if (!(error instanceof GitHubError && (error.status === 403 || error.status === 404))) throw error;
    }
  }
  return (await gh.createIssueComment(repo, number, text)).html_url;
}

async function tryUpsertSummary(gh: GitHubClient, repo: string, number: number, body: string): Promise<string | undefined> {
  try {
    return await upsertSummary(gh, repo, number, body);
  } catch (error) {
    command('warning', `Could not post the summary comment (${permissionHint(error)})`);
    return undefined;
  }
}

function permissionHint(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  if (error instanceof GitHubError && (error.status === 403 || error.status === 404)) {
    return `${message.slice(0, 200)}. The job needs \`permissions: pull-requests: write\`; PRs from forks get a read-only token`;
  }
  return message.slice(0, 500);
}

/** Error annotations for blocking findings, so they show on the check run and in "Files changed". */
function annotate(comments: ClaudeComment[]): void {
  for (const c of comments) {
    if (c.severity !== 'critical' && c.severity !== 'major') continue;
    const props: Record<string, string | number> = { title: `Claude Code: ${c.severity}`, file: c.path, line: c.line };
    if (c.start_line) {
      props.line = c.start_line;
      props.endLine = c.line;
    }
    command('error', c.body.trim().slice(0, 4000), props);
  }
}

// --- Main ---

async function review(inputs: ActionInputs, gh: GitHubClient, pr: PullRequest, workDir: string) {
  const { repo } = inputs;
  const diff = await gh.getPullDiff(repo, pr.number);
  if (!diff.trim()) return undefined;
  const annotated = annotateDiff(diff);

  const repoDir = join(workDir, 'repo');
  await mkdir(repoDir);
  let hasCheckout = false;
  if (inputs.checkout) {
    try {
      await checkoutCommit({
        dir: repoDir,
        cloneUrl: pr.base.repo.clone_url,
        sha: pr.head.sha,
        fallbackRef: `refs/pull/${pr.number}/head`,
        token: inputs.token,
      });
      hasCheckout = true;
    } catch (error) {
      command('warning', `Checkout failed, reviewing from the diff alone: ${(error as Error).message}`);
      await rm(repoDir, { recursive: true, force: true });
      await mkdir(repoDir);
    }
  }

  let diffFile: string | undefined;
  const addDirs: string[] = [];
  if (annotated.length > MAX_INLINE_DIFF_CHARS) {
    const metaDir = join(workDir, 'meta');
    await mkdir(metaDir);
    diffFile = join(metaDir, 'pr.diff');
    await writeFile(diffFile, annotated);
    addDirs.push(metaDir);
  }

  console.log(`Reviewing ${repo}#${pr.number} at ${pr.head.sha.slice(0, 7)} with Claude Code…`);
  const run = await runClaude({
    bin: inputs.claudeBin,
    cwd: repoDir,
    model: inputs.model,
    effort: inputs.effort,
    maxBudgetUsd: inputs.maxBudgetUsd,
    extraInstructions: inputs.instructions,
    timeoutMs: inputs.timeoutMs,
    addDirs,
    prompt: buildPrompt({
      repo,
      number: pr.number,
      title: pr.title,
      body: pr.body,
      author: pr.user?.login,
      baseRef: pr.base.ref,
      headRef: pr.head.ref,
      headSha: pr.head.sha,
      annotatedDiff: annotated,
      diffFile,
      hasCheckout,
    }),
  });
  return { run, diff };
}

async function publish(inputs: ActionInputs, gh: GitHubClient, pr: PullRequest, result: ClaudeReview, diff: string, gate: Gate) {
  const { repo } = inputs;
  const sha = pr.head.sha;
  const decision = { event: 'COMMENT' as const };
  const status = gateStatus(gate, inputs.blocking);
  const footer = summaryFooter(sha, inputs.runUrl);
  let { inline, unplaced } = placeComments(result.comments, indexDiff(diff));

  if (inline.length > 0) {
    const reviewBody = `**Claude Code** left ${inline.length} inline comment(s) on ${sha.slice(0, 7)}: ${stars(result.rating)} (${result.rating}/5). See the summary comment for the overall verdict.`;
    try {
      await gh.createReview(repo, pr.number, { commit_id: sha, event: 'COMMENT', body: reviewBody, comments: inline });
    } catch (error) {
      if (error instanceof GitHubError && error.status === 422) {
        // GitHub rejects the whole review if one comment can't be placed; keep them all in the summary.
        command('warning', `Inline comments rejected (${error.body.slice(0, 200)}); moving them to the summary`);
      } else {
        command('warning', `Could not post inline comments (${permissionHint(error)})`);
      }
      inline = [];
      unplaced = result.comments;
    }
  }

  const body = buildReviewBody(result, { decision, unplaced, headSha: sha, status, footer });
  await writeStepSummary(body);
  return tryUpsertSummary(gh, repo, pr.number, body);
}

export async function main(): Promise<number> {
  // An empty secret is passed through as an empty variable; don't let it shadow a stored login.
  for (const key of ['ANTHROPIC_API_KEY', 'CLAUDE_CODE_OAUTH_TOKEN']) {
    if (process.env[key] !== undefined && !process.env[key]!.trim()) delete process.env[key];
  }
  const inputs = readInputs();
  const number = await findPrNumber(inputs);
  if (!number) {
    command('notice', 'Not a pull request event and no `pr-number` given; nothing to review.');
    return 0;
  }

  const gh = new GitHubClient(inputs.apiUrl, async () => inputs.token);
  const pr = await gh.getPull(inputs.repo, number);
  if (pr.state !== 'open') {
    command('notice', `#${number} is ${pr.state}; skipping review.`);
    return 0;
  }
  if (pr.draft && !inputs.reviewDrafts) {
    command('notice', `#${number} is a draft; it will be reviewed when marked ready for review.`);
    return 0;
  }

  await mkdir(inputs.workRoot, { recursive: true });
  const workDir = await mkdtemp(join(inputs.workRoot, 'simple-reviewer-'));
  try {
    let outcome;
    try {
      outcome = await review(inputs, gh, pr, workDir);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      command('error', `Claude Code review failed: ${message}`);
      await tryUpsertSummary(
        gh,
        inputs.repo,
        number,
        `### Claude Code review\n\n❌ **The review could not run** on ${pr.head.sha.slice(0, 7)}. See the workflow log for details; re-run the job to try again.\n\n${summaryFooter(pr.head.sha, inputs.runUrl)}`,
      );
      return 1;
    }
    if (!outcome) {
      command('notice', `#${number} has no changes to review.`);
      return 0;
    }

    const { run, diff } = outcome;
    const gate = evaluateGate(run.review, inputs.minRating);
    annotate(run.review.comments);
    const summaryUrl = await publish(inputs, gh, pr, run.review, diff, gate);
    await setOutputs({
      rating: run.review.rating,
      verdict: run.review.verdict,
      passed: gate.passed,
      'cost-usd': run.costUsd,
      'summary-url': summaryUrl,
    });

    const cost = run.costUsd === undefined ? '' : ` ($${run.costUsd.toFixed(2)})`;
    console.log(`Rating ${run.review.rating}/5, verdict ${run.review.verdict}, ${run.review.comments.length} comment(s)${cost}.`);
    if (gate.passed) return 0;
    const reason = `Claude Code review: ${gate.reasons.join('; ')}`;
    if (!inputs.blocking) {
      command('warning', reason);
      return 0;
    }
    command('error', reason);
    return 1;
  } finally {
    await rm(workDir, { recursive: true, force: true }).catch(() => {});
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then(
    (code) => process.exit(code),
    (error: unknown) => {
      command('error', error instanceof Error ? error.message : String(error));
      process.exit(1);
    },
  );
}

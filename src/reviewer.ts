import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { buildPrompt, runClaude } from './claude.ts';
import type { Config } from './config.ts';
import { annotateDiff, indexDiff } from './diff.ts';
import { checkoutCommit } from './git.ts';
import { GitHubError, type GitHubApp, type InstallationClient, type ReviewEvent } from './github.ts';
import { log } from './log.ts';
import { KeyedQueue } from './queue.ts';
import { buildReviewBody, decideEvent, placeComments } from './review.ts';
import type { ReviewRequest } from './webhooks.ts';

/** Above this, the diff is handed to Claude as a file to read instead of inline in the prompt. */
const MAX_INLINE_DIFF_CHARS = 200_000;
const MAX_RECORDS = 100;

export interface ReviewRecord {
  id: string;
  repo: string;
  number: number;
  trigger: string;
  status: 'queued' | 'running' | 'posted' | 'skipped' | 'failed' | 'superseded';
  title?: string;
  url?: string;
  headSha?: string;
  rating?: number;
  event?: ReviewEvent;
  reviewUrl?: string;
  inlineComments?: number;
  costUsd?: number;
  detail?: string;
  queuedAt: string;
  startedAt?: string;
  finishedAt?: string;
}

interface Job {
  key: string;
  request: ReviewRequest;
  record: ReviewRecord;
}

export class Reviewer {
  /** Most recent first. */
  readonly records: ReviewRecord[] = [];
  readonly #config: Config;
  readonly #app: GitHubApp;
  readonly #queue: KeyedQueue<Job>;

  constructor(config: Config, app: GitHubApp) {
    this.#config = config;
    this.#app = app;
    this.#queue = new KeyedQueue<Job>(
      config.maxConcurrentReviews,
      (job) => this.#run(job),
      (replaced, by) => {
        replaced.record.status = 'superseded';
        replaced.record.detail = `replaced by a newer request (${by.request.trigger})`;
        replaced.record.finishedAt = new Date().toISOString();
      },
    );
  }

  submit(request: ReviewRequest): ReviewRecord {
    const record: ReviewRecord = {
      id: randomUUID(),
      repo: request.repo,
      number: request.number,
      trigger: request.trigger,
      status: 'queued',
      queuedAt: new Date().toISOString(),
    };
    this.records.unshift(record);
    this.records.length = Math.min(this.records.length, MAX_RECORDS);
    this.#queue.enqueue({ key: `${request.repo}#${request.number}`, request, record });
    return record;
  }

  idle(): Promise<void> {
    return this.#queue.idle();
  }

  get queueSize() {
    return this.#queue.size;
  }

  async #run({ request, record }: Job): Promise<void> {
    const { repo, number } = request;
    const label = `${repo}#${number}`;
    record.status = 'running';
    record.startedAt = new Date().toISOString();
    let workDir: string | undefined;
    const finish = (status: ReviewRecord['status'], detail?: string) => {
      record.status = status;
      record.detail = detail;
      record.finishedAt = new Date().toISOString();
    };

    try {
      const gh = this.#app.forInstallation(request.installationId);
      const pr = await gh.getPull(repo, number);
      record.title = pr.title;
      record.url = pr.html_url;
      record.headSha = pr.head.sha;
      if (pr.state !== 'open') return finish('skipped', 'pull request is no longer open');
      if (pr.draft && !this.#config.reviewDrafts && !request.manual) return finish('skipped', 'pull request is a draft');

      const diff = await gh.getPullDiff(repo, number);
      if (!diff.trim()) return finish('skipped', 'pull request has no changes');
      const annotated = annotateDiff(diff);

      await mkdir(this.#config.workDir, { recursive: true });
      workDir = await mkdtemp(join(this.#config.workDir, `${repo.replace('/', '-')}-${number}-`));
      const repoDir = join(workDir, 'repo');
      await mkdir(repoDir);

      let hasCheckout = false;
      if (this.#config.checkout) {
        try {
          await checkoutCommit({
            dir: repoDir,
            cloneUrl: pr.base.repo.clone_url,
            sha: pr.head.sha,
            fallbackRef: `refs/pull/${number}/head`,
            token: await gh.token(),
          });
          hasCheckout = true;
        } catch (error) {
          log.warn(`${label}: checkout failed, reviewing from the diff alone: ${errorMessage(error)}`);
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

      log.info(`${label}: reviewing ${pr.head.sha.slice(0, 7)} with Claude Code (${request.trigger})`);
      const run = await runClaude({
        bin: this.#config.claudeBin,
        cwd: repoDir,
        model: this.#config.claudeModel,
        effort: this.#config.claudeEffort,
        maxBudgetUsd: this.#config.claudeMaxBudgetUsd,
        extraInstructions: this.#config.reviewInstructions,
        timeoutMs: this.#config.claudeTimeoutMs,
        addDirs,
        prompt: buildPrompt({
          repo,
          number,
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
      record.costUsd = run.costUsd;

      const { review } = run;
      const decision = decideEvent(review, this.#config);
      const { inline, unplaced } = placeComments(review.comments, indexDiff(diff));
      let posted: { id: number; html_url: string };
      try {
        posted = await gh.createReview(repo, number, {
          commit_id: pr.head.sha,
          event: decision.event,
          body: buildReviewBody(review, { decision, unplaced, headSha: pr.head.sha }),
          comments: inline,
        });
      } catch (error) {
        // GitHub rejects the whole review if any inline comment can't be resolved; retry with
        // every comment in the body rather than losing the review.
        if (!(error instanceof GitHubError) || error.status !== 422 || inline.length === 0) throw error;
        log.warn(`${label}: inline comments rejected (${error.body.slice(0, 200)}); posting them in the review body`);
        posted = await gh.createReview(repo, number, {
          commit_id: pr.head.sha,
          event: decision.event,
          body: buildReviewBody(review, { decision, unplaced: review.comments, headSha: pr.head.sha }),
          comments: [],
        });
        record.inlineComments = 0;
      }
      record.inlineComments ??= inline.length;
      record.rating = review.rating;
      record.event = decision.event;
      record.reviewUrl = posted.html_url;

      if (decision.event !== 'APPROVE') await this.#dismissEarlierApprovals(gh, repo, number, posted.id, pr.head.sha);
      log.info(`${label}: posted ${decision.event} review, rating ${review.rating}/5 (${record.inlineComments} inline)`);
      finish('posted');
    } catch (error) {
      log.error(`${label}: review failed: ${errorMessage(error)}`);
      finish('failed', errorMessage(error));
    } finally {
      if (workDir) await rm(workDir, { recursive: true, force: true }).catch(() => {});
    }
  }

  /** An approval from an earlier commit shouldn't outlive a later review that didn't approve. */
  async #dismissEarlierApprovals(gh: InstallationClient, repo: string, number: number, keepId: number, sha: string) {
    try {
      const bot = await this.#app.botLogin();
      const reviews = await gh.listReviews(repo, number);
      for (const review of reviews) {
        if (review.id === keepId || review.state !== 'APPROVED' || review.user?.login !== bot) continue;
        await gh.dismissReview(repo, number, review.id, `Superseded by a newer automated review of ${sha.slice(0, 7)}.`);
        log.info(`${repo}#${number}: dismissed earlier approval ${review.id}`);
      }
    } catch (error) {
      log.warn(`${repo}#${number}: could not dismiss earlier approvals: ${errorMessage(error)}`);
    }
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

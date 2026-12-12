import { createHmac, timingSafeEqual } from 'node:crypto';

/** Check GitHub's X-Hub-Signature-256 header against the raw request body. */
export function verifySignature(secret: string, body: Buffer, header: string | undefined): boolean {
  if (!header?.startsWith('sha256=')) return false;
  const expected = Buffer.from(`sha256=${createHmac('sha256', secret).update(body).digest('hex')}`);
  const actual = Buffer.from(header);
  return expected.length === actual.length && timingSafeEqual(expected, actual);
}

export interface ReviewRequest {
  installationId: number;
  repo: string;
  number: number;
  trigger: string;
  /** Explicitly requested with /review: review even drafts. */
  manual: boolean;
}

export type Routed = { action: 'review'; request: ReviewRequest } | { action: 'ignore'; reason: string };

interface RoutingOptions {
  reviewDrafts: boolean;
  reviewOnPush: boolean;
}

/** People allowed to trigger a review with a /review comment. */
const TRUSTED_ASSOCIATIONS = new Set(['OWNER', 'MEMBER', 'COLLABORATOR']);
const REVIEW_COMMAND = /^\/review\b/i;

// Minimal shapes of the webhook payloads we read.
interface Payload {
  action?: string;
  installation?: { id: number };
  repository?: { full_name: string };
  pull_request?: { number: number; draft?: boolean; state: string };
  issue?: { number: number; state: string; pull_request?: object };
  comment?: { body: string; author_association: string; user: { login: string; type: string } | null };
}

export function routeEvent(event: string, payload: Payload, options: RoutingOptions): Routed {
  const ignore = (reason: string): Routed => ({ action: 'ignore', reason });
  const installationId = payload.installation?.id;
  const repo = payload.repository?.full_name;

  if (event === 'pull_request') {
    const pr = payload.pull_request;
    if (!pr || !repo || installationId === undefined) return ignore('malformed pull_request payload');
    const action = payload.action ?? '';
    const triggers = ['opened', 'reopened', 'ready_for_review', ...(options.reviewOnPush ? ['synchronize'] : [])];
    if (!triggers.includes(action)) return ignore(`pull_request.${action} does not trigger a review`);
    if (pr.state !== 'open') return ignore('pull request is not open');
    if (pr.draft && !options.reviewDrafts) return ignore('pull request is a draft');
    return {
      action: 'review',
      request: { installationId, repo, number: pr.number, trigger: `pull_request.${action}`, manual: false },
    };
  }

  if (event === 'issue_comment') {
    const { issue, comment } = payload;
    if (payload.action !== 'created') return ignore(`issue_comment.${payload.action} is ignored`);
    if (!issue || !comment || !repo || installationId === undefined) return ignore('malformed issue_comment payload');
    if (!issue.pull_request) return ignore('comment is not on a pull request');
    if (!REVIEW_COMMAND.test(comment.body.trim())) return ignore('comment is not a /review command');
    if (comment.user?.type === 'Bot') return ignore('comment was written by a bot');
    if (!TRUSTED_ASSOCIATIONS.has(comment.author_association)) {
      return ignore(`/review from ${comment.user?.login} (${comment.author_association}) is not allowed`);
    }
    if (issue.state !== 'open') return ignore('pull request is not open');
    return {
      action: 'review',
      request: { installationId, repo, number: issue.number, trigger: `/review by ${comment.user?.login}`, manual: true },
    };
  }

  return ignore(`event "${event}" is not handled`);
}

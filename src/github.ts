import { sign } from 'node:crypto';

export class GitHubError extends Error {
  readonly status: number;
  readonly body: string;
  constructor(method: string, path: string, status: number, body: string) {
    super(`GitHub ${method} ${path} failed with ${status}: ${body.slice(0, 500)}`);
    this.status = status;
    this.body = body;
  }
}

/** A JWT that authenticates as the GitHub App itself (valid ~10 minutes). */
export function createAppJwt(appId: string, privateKey: string, nowSeconds = Math.floor(Date.now() / 1000)): string {
  const encode = (value: object) => Buffer.from(JSON.stringify(value)).toString('base64url');
  // Backdate iat to tolerate clock drift; GitHub rejects exp more than 10 minutes out.
  const unsigned = `${encode({ alg: 'RS256', typ: 'JWT' })}.${encode({ iat: nowSeconds - 60, exp: nowSeconds + 540, iss: appId })}`;
  const signature = sign('sha256', Buffer.from(unsigned), privateKey).toString('base64url');
  return `${unsigned}.${signature}`;
}

export interface PullRequest {
  number: number;
  title: string;
  body: string | null;
  state: string;
  draft?: boolean;
  html_url: string;
  user: { login: string } | null;
  head: { sha: string; ref: string };
  base: { sha: string; ref: string; repo: { full_name: string; clone_url: string } };
}

export interface ReviewComment {
  path: string;
  line: number;
  side: 'LEFT' | 'RIGHT';
  start_line?: number;
  start_side?: 'LEFT' | 'RIGHT';
  body: string;
}

export type ReviewEvent = 'APPROVE' | 'COMMENT' | 'REQUEST_CHANGES';

interface PullFile {
  filename: string;
  previous_filename?: string;
  status: string;
  patch?: string;
}

interface Review {
  id: number;
  state: string;
  user: { login: string } | null;
}

export interface IssueComment {
  id: number;
  body?: string;
  html_url: string;
  user: { login: string; type?: string } | null;
}

interface RequestOptions {
  body?: unknown;
  accept?: string;
  token: string;
  scheme?: 'token' | 'Bearer';
}

async function githubRequest(apiUrl: string, method: string, path: string, options: RequestOptions): Promise<Response> {
  const headers: Record<string, string> = {
    accept: options.accept ?? 'application/vnd.github+json',
    authorization: `${options.scheme ?? 'token'} ${options.token}`,
    'user-agent': 'simple-reviewer',
    'x-github-api-version': '2022-11-28',
  };
  let body: string | undefined;
  if (options.body !== undefined) {
    headers['content-type'] = 'application/json';
    body = JSON.stringify(options.body);
  }
  const response = await fetch(`${apiUrl}${path}`, { method, headers, body });
  if (!response.ok) throw new GitHubError(method, path, response.status, await response.text());
  return response;
}

export class GitHubApp {
  readonly #apiUrl: string;
  readonly #appId: string;
  readonly #privateKey: string;
  readonly #tokens = new Map<number, { token: string; expiresAt: number }>();
  #slug: string | undefined;

  constructor(apiUrl: string, appId: string, privateKey: string) {
    this.#apiUrl = apiUrl;
    this.#appId = appId;
    this.#privateKey = privateKey;
  }

  async #json<T>(method: string, path: string, options: RequestOptions): Promise<T> {
    const response = await githubRequest(this.#apiUrl, method, path, options);
    return (await response.json()) as T;
  }

  /** The app's slug; its bot user is `${slug}[bot]`. */
  async slug(): Promise<string> {
    if (!this.#slug) {
      const jwt = createAppJwt(this.#appId, this.#privateKey);
      const app = await this.#json<{ slug: string }>('GET', '/app', { token: jwt, scheme: 'Bearer' });
      this.#slug = app.slug;
    }
    return this.#slug;
  }

  async botLogin(): Promise<string> {
    return `${await this.slug()}[bot]`;
  }

  /** Installation access token, cached until five minutes before it expires. */
  async installationToken(installationId: number): Promise<string> {
    const cached = this.#tokens.get(installationId);
    if (cached && cached.expiresAt - Date.now() > 5 * 60_000) return cached.token;
    const jwt = createAppJwt(this.#appId, this.#privateKey);
    const result = await this.#json<{ token: string; expires_at: string }>(
      'POST',
      `/app/installations/${installationId}/access_tokens`,
      { token: jwt, scheme: 'Bearer' },
    );
    this.#tokens.set(installationId, { token: result.token, expiresAt: Date.parse(result.expires_at) });
    return result.token;
  }

  forInstallation(installationId: number): InstallationClient {
    return new GitHubClient(this.#apiUrl, () => this.installationToken(installationId));
  }
}

/** REST calls against one repository's pull requests, authenticated by any token source. */
export class GitHubClient {
  readonly #apiUrl: string;
  readonly token: () => Promise<string>;

  constructor(apiUrl: string, token: () => Promise<string>) {
    this.#apiUrl = apiUrl;
    this.token = token;
  }

  async #request(method: string, path: string, options: Omit<RequestOptions, 'token'> = {}): Promise<Response> {
    return githubRequest(this.#apiUrl, method, path, { ...options, token: await this.token() });
  }

  async #json<T>(method: string, path: string, body?: unknown): Promise<T> {
    const response = await this.#request(method, path, { body });
    return (await response.json()) as T;
  }

  getPull(repo: string, number: number): Promise<PullRequest> {
    return this.#json('GET', `/repos/${repo}/pulls/${number}`);
  }

  /**
   * The PR's unified diff. GitHub refuses to render very large diffs (406), in which case
   * the diff is rebuilt from the per-file patches (which GitHub may truncate for huge files).
   */
  async getPullDiff(repo: string, number: number): Promise<string> {
    try {
      const response = await this.#request('GET', `/repos/${repo}/pulls/${number}`, {
        accept: 'application/vnd.github.diff',
      });
      return await response.text();
    } catch (error) {
      if (!(error instanceof GitHubError) || error.status !== 406) throw error;
    }
    const parts: string[] = [];
    for (let page = 1; page <= 30; page++) {
      const files = await this.#json<PullFile[]>('GET', `/repos/${repo}/pulls/${number}/files?per_page=100&page=${page}`);
      for (const file of files) {
        const oldPath = file.status === 'added' ? '/dev/null' : `a/${file.previous_filename ?? file.filename}`;
        const newPath = file.status === 'removed' ? '/dev/null' : `b/${file.filename}`;
        parts.push(`diff --git a/${file.previous_filename ?? file.filename} b/${file.filename}`);
        parts.push(`--- ${oldPath}`, `+++ ${newPath}`);
        parts.push(file.patch ?? '(no textual diff available: binary or too large)');
      }
      if (files.length < 100) break;
    }
    return `${parts.join('\n')}\n`;
  }

  createReview(
    repo: string,
    number: number,
    review: { commit_id: string; body: string; event: ReviewEvent; comments: ReviewComment[] },
  ): Promise<{ id: number; html_url: string }> {
    return this.#json('POST', `/repos/${repo}/pulls/${number}/reviews`, review);
  }

  async listReviews(repo: string, number: number): Promise<Review[]> {
    const reviews: Review[] = [];
    for (let page = 1; page <= 10; page++) {
      const batch = await this.#json<Review[]>('GET', `/repos/${repo}/pulls/${number}/reviews?per_page=100&page=${page}`);
      reviews.push(...batch);
      if (batch.length < 100) break;
    }
    return reviews;
  }

  dismissReview(repo: string, number: number, reviewId: number, message: string): Promise<unknown> {
    return this.#json('PUT', `/repos/${repo}/pulls/${number}/reviews/${reviewId}/dismissals`, {
      message,
      event: 'DISMISS',
    });
  }

  async listIssueComments(repo: string, number: number): Promise<IssueComment[]> {
    const comments: IssueComment[] = [];
    for (let page = 1; page <= 30; page++) {
      const batch = await this.#json<IssueComment[]>('GET', `/repos/${repo}/issues/${number}/comments?per_page=100&page=${page}`);
      comments.push(...batch);
      if (batch.length < 100) break;
    }
    return comments;
  }

  createIssueComment(repo: string, number: number, body: string): Promise<IssueComment> {
    return this.#json('POST', `/repos/${repo}/issues/${number}/comments`, { body });
  }

  updateIssueComment(repo: string, id: number, body: string): Promise<IssueComment> {
    return this.#json('PATCH', `/repos/${repo}/issues/comments/${id}`, { body });
  }
}

/** A client acting as one installation of the GitHub App. */
export type InstallationClient = GitHubClient;

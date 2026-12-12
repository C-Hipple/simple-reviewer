import { createHash, createHmac, timingSafeEqual } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import { escapeHtml, page } from './html.ts';

export const SESSION_COOKIE = 'reviewer_session';
export const SESSION_DAYS = 30;
const SESSION_MS = SESSION_DAYS * 24 * 60 * 60 * 1000;

const MAX_FAILURES = 10;
const FAILURE_WINDOW_MS = 15 * 60_000;

function digest(value: string): Buffer {
  return createHash('sha256').update(value).digest();
}

/** Constant-time string comparison (hashing first hides the length too). */
function safeEqual(a: string, b: string): boolean {
  return timingSafeEqual(digest(a), digest(b));
}

/**
 * Password login with a stateless session cookie: `<expiry>.<HMAC of expiry>`. Nothing is
 * stored server side, so sessions survive restarts, and changing the password signs
 * everyone out.
 */
export class Auth {
  private readonly password: string;
  private readonly now: () => number;
  private readonly key: Buffer;
  private readonly failures = new Map<string, number[]>();

  constructor(password: string, now: () => number = Date.now) {
    this.password = password;
    this.now = now;
    this.key = createHmac('sha256', password).update('simple-reviewer session v1').digest();
  }

  checkPassword(candidate: string): boolean {
    return safeEqual(candidate, this.password);
  }

  private sign(expiry: string): string {
    return createHmac('sha256', this.key).update(expiry).digest('base64url');
  }

  createSessionValue(): string {
    const expiry = String(this.now() + SESSION_MS);
    return `${expiry}.${this.sign(expiry)}`;
  }

  isAuthenticated(req: IncomingMessage): boolean {
    const value = parseCookies(req.headers.cookie)[SESSION_COOKIE];
    if (!value) return false;
    const dot = value.indexOf('.');
    if (dot < 1) return false;
    const expiry = value.slice(0, dot);
    if (!/^\d+$/.test(expiry) || Number(expiry) <= this.now()) return false;
    return safeEqual(value.slice(dot + 1), this.sign(expiry));
  }

  sessionCookie(req: IncomingMessage): string {
    return cookieHeader(this.createSessionValue(), SESSION_MS / 1000, isSecure(req));
  }

  clearCookie(req: IncomingMessage): string {
    return cookieHeader('', 0, isSecure(req));
  }

  /** Failed logins are limited per client so guessing the password is slow. */
  isThrottled(client: string): boolean {
    return this.recentFailures(client).length >= MAX_FAILURES;
  }

  recordFailure(client: string): void {
    this.failures.set(client, [...this.recentFailures(client), this.now()]);
  }

  clearFailures(client: string): void {
    this.failures.delete(client);
  }

  private recentFailures(client: string): number[] {
    const recent = (this.failures.get(client) ?? []).filter((at) => at > this.now() - FAILURE_WINDOW_MS);
    if (recent.length === 0) this.failures.delete(client);
    return recent;
  }
}

function cookieHeader(value: string, maxAgeSeconds: number, secure: boolean): string {
  // Lax (not Strict) so the cookie is still sent when GitHub redirects back to /setup/callback.
  return `${SESSION_COOKIE}=${value}; Path=/; Max-Age=${maxAgeSeconds}; HttpOnly; SameSite=Lax${secure ? '; Secure' : ''}`;
}

function isSecure(req: IncomingMessage): boolean {
  if ((req.socket as { encrypted?: boolean }).encrypted) return true;
  const proto = req.headers['x-forwarded-proto'];
  return String(Array.isArray(proto) ? proto[0] : (proto ?? ''))
    .split(',')[0]!
    .trim()
    .toLowerCase() === 'https';
}

export function parseCookies(header: string | undefined): Record<string, string> {
  const cookies: Record<string, string> = {};
  for (const part of (header ?? '').split(';')) {
    const eq = part.indexOf('=');
    if (eq < 1) continue;
    cookies[part.slice(0, eq).trim()] = part.slice(eq + 1).trim();
  }
  return cookies;
}

/** Identifies a client for rate limiting: the address the proxy saw, else the socket's. */
export function clientKey(req: IncomingMessage): string {
  const forwarded = req.headers['x-forwarded-for'];
  const chain = String(Array.isArray(forwarded) ? forwarded[0] : (forwarded ?? ''))
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
  // The last entry is the one our own proxy appended; earlier ones can be forged.
  return chain.at(-1) ?? req.socket.remoteAddress ?? 'unknown';
}

/** Only allow redirects to a path on this site. */
export function safeNext(next: string | null | undefined): string {
  if (next && next.startsWith('/') && !next.startsWith('//') && !next.startsWith('/\\')) return next;
  return '/';
}

export function loginPage(options: { next: string; error?: string }): string {
  return page(
    'Sign in',
    `<h1>Claude PR Reviewer</h1>
<form class="card" method="post" action="/login" style="max-width:360px">
<input type="hidden" name="next" value="${escapeHtml(options.next)}">
${options.error ? `<p class="bad">${escapeHtml(options.error)}</p>` : ''}
<label for="password">Password</label>
<input id="password" name="password" type="password" autocomplete="current-password" autofocus required>
<button type="submit">Sign in</button>
</form>`,
  );
}

import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { Auth, clientKey, loginPage, safeNext } from './auth.ts';
import { isConfigured, type Config } from './config.ts';
import { GitHubApp } from './github.ts';
import { escapeHtml, page } from './html.ts';
import { log } from './log.ts';
import { Reviewer, type ReviewRecord } from './reviewer.ts';
import { convertManifestCode, saveCredentials, setupPage } from './setup.ts';
import { routeEvent, verifySignature } from './webhooks.ts';

const MAX_WEBHOOK_BYTES = 25 * 1024 * 1024; // GitHub caps payloads at 25 MB.
const MAX_FORM_BYTES = 4096;

export interface AppServer {
  server: Server;
  /** Undefined until the GitHub App credentials are configured. */
  reviewer(): Reviewer | undefined;
}

class PayloadTooLarge extends Error {}

function readBody(req: IncomingMessage, limit: number): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let size = 0;
    req.on('data', (chunk: Buffer) => {
      size += chunk.length;
      if (size > limit) {
        reject(new PayloadTooLarge());
        req.destroy();
      } else {
        chunks.push(chunk);
      }
    });
    req.on('end', () => resolve(Buffer.concat(chunks)));
    req.on('error', reject);
  });
}

function redirect(res: ServerResponse, location: string, headers: Record<string, string> = {}): void {
  res.writeHead(303, { location, ...headers });
  res.end();
}

function send(res: ServerResponse, status: number, body: string | object, type?: string): void {
  const text = typeof body === 'string' ? body : JSON.stringify(body);
  res.writeHead(status, { 'content-type': type ?? (typeof body === 'string' ? 'text/plain; charset=utf-8' : 'application/json') });
  res.end(text);
}

/**
 * The dashboard and setup pages are only served to requests made directly from this
 * machine, not ones relayed through a tunnel (which add forwarding headers).
 */
function isLocalRequest(req: IncomingMessage): boolean {
  const address = req.socket.remoteAddress ?? '';
  const loopback = address === '127.0.0.1' || address === '::1' || address === '::ffff:127.0.0.1';
  const proxied = ['x-forwarded-for', 'forwarded', 'x-real-ip', 'cf-connecting-ip', 'true-client-ip'].some(
    (header) => req.headers[header] !== undefined,
  );
  return loopback && !proxied;
}

function statusPill(record: ReviewRecord): string {
  const cls = record.status === 'posted' ? 'ok' : record.status === 'failed' ? 'bad' : '';
  return `<span class="pill ${cls}">${escapeHtml(record.status)}</span>`;
}

function dashboard(config: Config, reviewer: Reviewer | undefined, slug: string | undefined, loggedIn: boolean): string {
  const signOut = loggedIn
    ? '<form method="post" action="/logout" style="float:right"><button type="submit" style="margin:0;background:var(--card);color:var(--fg);border:1px solid var(--line)">Sign out</button></form>'
    : '';
  if (!reviewer) {
    return page(
      'Claude PR Reviewer',
      `${signOut}<h1>Claude PR Reviewer</h1>
<div class="card"><strong>Not configured yet.</strong> <a href="/setup">Create the GitHub App</a>, or set
<code>GITHUB_APP_ID</code>, <code>GITHUB_PRIVATE_KEY_PATH</code> and <code>GITHUB_WEBHOOK_SECRET</code> in <code>.env</code> and restart.</div>`,
    );
  }
  const { pending, running } = reviewer.queueSize;
  const rows = reviewer.records
    .map((r) => {
      const pr = r.url ? `<a href="${escapeHtml(r.url)}">${escapeHtml(r.repo)}#${r.number}</a>` : `${escapeHtml(r.repo)}#${r.number}`;
      const result =
        r.rating !== undefined
          ? `${'★'.repeat(r.rating)}${'☆'.repeat(5 - r.rating)} ${escapeHtml(r.event)}${r.reviewUrl ? ` · <a href="${escapeHtml(r.reviewUrl)}">review</a>` : ''}`
          : '';
      const cost = r.costUsd !== undefined ? `$${r.costUsd.toFixed(2)}` : '';
      return `<tr><td>${statusPill(r)}</td><td>${pr}<div class="muted">${escapeHtml(r.title ?? '')}</div></td>
<td>${escapeHtml(r.trigger)}</td><td>${result}<div class="muted">${escapeHtml(r.detail ?? '')}</div></td>
<td class="muted">${escapeHtml(cost)}</td><td class="muted">${escapeHtml(new Date(r.queuedAt).toLocaleString())}</td></tr>`;
    })
    .join('');
  const appLink = slug ? `<a href="https://github.com/apps/${escapeHtml(slug)}/installations/new">choose repositories</a>` : '';
  return page(
    'Claude PR Reviewer',
    `${signOut}<h1>Claude PR Reviewer</h1>
<p class="muted">GitHub App ${escapeHtml(slug ?? config.appId)} · ${running} running, ${pending} queued · auto-approve ${config.autoApprove ? `at ${config.approveMinRating}/5 or higher` : 'off'} ${appLink ? `· ${appLink}` : ''}</p>
<h2>Recent reviews</h2>
${rows ? `<div class="table-wrap"><table><thead><tr><th>Status</th><th>Pull request</th><th>Trigger</th><th>Result</th><th>Cost</th><th>Queued</th></tr></thead><tbody>${rows}</tbody></table></div>` : '<p class="muted">No reviews yet. Open a pull request in a repository the app is installed on.</p>'}`,
    { refreshSeconds: 10 },
  );
}

export function createAppServer(config: Config): AppServer {
  const setupState = randomBytes(16).toString('hex');
  const auth = config.dashboardPassword ? new Auth(config.dashboardPassword) : undefined;
  let app: GitHubApp | undefined;
  let reviewer: Reviewer | undefined;
  let slug: string | undefined;

  const configure = () => {
    if (!isConfigured(config)) return;
    app = new GitHubApp(config.githubApiUrl, config.appId!, config.privateKey!);
    reviewer = new Reviewer(config, app);
    app.slug().then(
      (s) => {
        slug = s;
        log.info(`authenticated as GitHub App "${s}"`);
      },
      (error) => log.error(`could not authenticate as GitHub App ${config.appId}: ${error.message}`),
    );
  };
  configure();

  async function handleWebhook(req: IncomingMessage, res: ServerResponse): Promise<void> {
    if (!reviewer || !config.webhookSecret) return send(res, 503, { error: 'GitHub App is not configured yet' });
    const body = await readBody(req, MAX_WEBHOOK_BYTES);
    const signature = req.headers['x-hub-signature-256'];
    if (!verifySignature(config.webhookSecret, body, typeof signature === 'string' ? signature : undefined)) {
      log.warn('rejected webhook with a missing or invalid signature');
      return send(res, 401, { error: 'invalid signature' });
    }
    const event = String(req.headers['x-github-event'] ?? '');
    const delivery = String(req.headers['x-github-delivery'] ?? '');
    if (event === 'ping') return send(res, 200, { ok: true, pong: true });

    const routed = routeEvent(event, JSON.parse(body.toString('utf8')), config);
    if (routed.action === 'ignore') {
      log.info(`webhook ${event} ${delivery}: ignored (${routed.reason})`);
      return send(res, 200, { ignored: routed.reason });
    }
    const record = reviewer.submit(routed.request);
    log.info(`webhook ${event} ${delivery}: queued review of ${record.repo}#${record.number} (${record.trigger})`);
    send(res, 202, { queued: record.id });
  }

  async function handleLogin(req: IncomingMessage, res: ServerResponse, url: URL): Promise<void> {
    if (!auth) return send(res, 404, 'Not found');
    const html = 'text/html; charset=utf-8';
    if (req.method === 'GET') {
      if (auth.isAuthenticated(req)) return redirect(res, safeNext(url.searchParams.get('next')));
      return send(res, 200, loginPage({ next: safeNext(url.searchParams.get('next')) }), html);
    }
    const form = new URLSearchParams((await readBody(req, MAX_FORM_BYTES)).toString('utf8'));
    const next = safeNext(form.get('next'));
    const client = clientKey(req);
    if (auth.isThrottled(client)) {
      log.warn('login rejected: too many failed attempts');
      return send(res, 429, loginPage({ next, error: 'Too many failed attempts. Try again in a few minutes.' }), html);
    }
    if (!auth.checkPassword(form.get('password') ?? '')) {
      auth.recordFailure(client);
      log.warn('login failed: wrong password');
      return send(res, 401, loginPage({ next, error: 'Wrong password.' }), html);
    }
    auth.clearFailures(client);
    redirect(res, next, { 'set-cookie': auth.sessionCookie(req) });
  }

  async function handleSetupCallback(url: URL, res: ServerResponse): Promise<void> {
    if (url.searchParams.get('state') !== setupState) return send(res, 400, 'Invalid or expired setup state. Start again at /setup.');
    const code = url.searchParams.get('code');
    if (!code) return send(res, 400, 'Missing code');
    const created = await convertManifestCode(config.githubApiUrl, code);
    const keyPath = saveCredentials(config.envFile, created);
    config.appId = String(created.id);
    config.privateKey = readFileSync(keyPath, 'utf8');
    config.webhookSecret = created.webhook_secret;
    configure();
    log.info(`created GitHub App "${created.slug}" (id ${created.id}); credentials saved to ${config.envFile}`);
    send(
      res,
      200,
      page(
        'GitHub App created',
        `<h1>GitHub App created</h1>
<div class="card"><p>Created <a href="${escapeHtml(created.html_url)}">${escapeHtml(created.slug)}</a> and saved its credentials to <code>${escapeHtml(config.envFile)}</code>. The server is already using them.</p>
<p><strong>Next:</strong> <a href="${escapeHtml(created.html_url)}/installations/new">install the app and choose which repositories it reviews</a>.</p></div>
<p><a href="/">Go to the dashboard</a></p>`,
      ),
      'text/html; charset=utf-8',
    );
  }

  const server = createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://localhost');
    const route = `${req.method} ${url.pathname}`;
    const handle = async () => {
      if (route === 'POST /webhook') return handleWebhook(req, res);
      if (route === 'GET /healthz') return send(res, 200, { ok: true, configured: Boolean(reviewer) });
      if (auth) {
        if (url.pathname === '/login' && (req.method === 'GET' || req.method === 'POST')) return handleLogin(req, res, url);
        if (route === 'POST /logout') return redirect(res, '/login', { 'set-cookie': auth.clearCookie(req) });
        if (!auth.isAuthenticated(req)) {
          if (url.pathname.startsWith('/api/')) return send(res, 401, { error: 'not signed in' });
          return redirect(res, `/login?next=${encodeURIComponent(url.pathname + url.search)}`);
        }
      } else if (!isLocalRequest(req)) {
        return send(res, 404, 'Not found');
      }
      if (route === 'GET /') return send(res, 200, dashboard(config, reviewer, slug, Boolean(auth)), 'text/html; charset=utf-8');
      if (route === 'GET /api/reviews') return send(res, 200, reviewer?.records ?? []);
      if (route === 'GET /setup') {
        if (reviewer) return send(res, 200, page('Already configured', '<h1>Already configured</h1><p>This server already has GitHub App credentials. <a href="/">Dashboard</a></p>'), 'text/html; charset=utf-8');
        const webhookUrl = config.publicUrl ? `${config.publicUrl}/webhook` : undefined;
        return send(res, 200, setupPage({ state: setupState, webhookUrl }), 'text/html; charset=utf-8');
      }
      if (route === 'GET /setup/callback') return handleSetupCallback(url, res);
      send(res, 404, 'Not found');
    };
    handle().catch((error: unknown) => {
      if (error instanceof PayloadTooLarge) return send(res, 413, { error: 'payload too large' });
      log.error(`${route} failed: ${error instanceof Error ? error.stack : String(error)}`);
      if (!res.headersSent) send(res, error instanceof SyntaxError ? 400 : 500, { error: 'request failed' });
    });
  });

  return { server, reviewer: () => reviewer };
}

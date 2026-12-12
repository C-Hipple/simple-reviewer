import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { escapeHtml, page } from './html.ts';

/**
 * GitHub App manifest flow: one click on /setup creates a GitHub App with the right
 * permissions and events, and GitHub hands back its ID, private key and webhook secret.
 * https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest
 */

export const APP_PERMISSIONS = {
  contents: 'read',
  issues: 'read',
  metadata: 'read',
  pull_requests: 'write',
} as const;

export const APP_EVENTS = ['pull_request', 'issue_comment'] as const;

export function setupPage(options: { state: string; webhookUrl: string | undefined }): string {
  const defaultName = `claude-reviewer-${options.state.slice(0, 6)}`;
  return page(
    'Create GitHub App',
    `<h1>Create the GitHub App</h1>
<p class="muted">This registers a new GitHub App for this server. GitHub then sends you back here with its credentials, which are saved to your <code>.env</code>.</p>
<form class="card" id="form" method="post">
  <input type="hidden" name="manifest" id="manifest">
  <label for="name">App name</label>
  <input id="name" required value="${escapeHtml(defaultName)}">
  <label for="webhook">Public webhook URL</label>
  <input id="webhook" type="url" required placeholder="https://smee.io/your-channel or https://your-tunnel.example.com/webhook" value="${escapeHtml(options.webhookUrl ?? '')}">
  <p class="muted">The address GitHub can reach that forwards to <code>/webhook</code> on this server (a smee.io channel, cloudflared, ngrok…).</p>
  <label for="org">Organization (optional)</label>
  <input id="org" placeholder="Leave empty to create the app on your personal account">
  <button type="submit">Create GitHub App on GitHub</button>
</form>
<p class="muted">Permissions requested: pull requests (read &amp; write), contents (read), issues (read), metadata (read). Events: pull request, issue comment.</p>
<script>
  const state = ${JSON.stringify(options.state)};
  const permissions = ${JSON.stringify(APP_PERMISSIONS)};
  const events = ${JSON.stringify(APP_EVENTS)};
  document.getElementById('form').addEventListener('submit', () => {
    const webhook = document.getElementById('webhook').value.trim();
    const org = document.getElementById('org').value.trim();
    document.getElementById('manifest').value = JSON.stringify({
      name: document.getElementById('name').value.trim(),
      url: new URL(webhook).origin,
      hook_attributes: { url: webhook, active: true },
      redirect_url: location.origin + '/setup/callback',
      public: false,
      default_permissions: permissions,
      default_events: events,
    });
    const base = org ? 'https://github.com/organizations/' + encodeURIComponent(org) : 'https://github.com';
    document.getElementById('form').action = base + '/settings/apps/new?state=' + encodeURIComponent(state);
  });
</script>`,
  );
}

export interface CreatedApp {
  id: number;
  slug: string;
  html_url: string;
  pem: string;
  webhook_secret: string;
}

export async function convertManifestCode(apiUrl: string, code: string): Promise<CreatedApp> {
  const response = await fetch(`${apiUrl}/app-manifests/${encodeURIComponent(code)}/conversions`, {
    method: 'POST',
    headers: { accept: 'application/vnd.github+json', 'user-agent': 'simple-reviewer' },
  });
  if (!response.ok) throw new Error(`GitHub returned ${response.status}: ${await response.text()}`);
  return (await response.json()) as CreatedApp;
}

/** Set KEY=value lines in an env file, keeping everything else in it. */
export function upsertEnvFile(file: string, values: Record<string, string>): void {
  const lines = existsSync(file) ? readFileSync(file, 'utf8').split('\n') : [];
  for (const [key, value] of Object.entries(values)) {
    const line = `${key}=${value}`;
    const index = lines.findIndex((existing) => existing.startsWith(`${key}=`));
    if (index >= 0) lines[index] = line;
    else lines.splice(lines.at(-1) === '' ? lines.length - 1 : lines.length, 0, line);
  }
  if (lines.at(-1) !== '') lines.push('');
  writeFileSync(file, lines.join('\n'), { mode: 0o600 });
}

/** Persist a newly created app's credentials next to the env file. Returns the key path. */
export function saveCredentials(envFile: string, app: CreatedApp): string {
  const keyPath = join(dirname(envFile), 'github-app.private-key.pem');
  writeFileSync(keyPath, app.pem, { mode: 0o600 });
  upsertEnvFile(envFile, {
    GITHUB_APP_ID: String(app.id),
    GITHUB_PRIVATE_KEY_PATH: keyPath,
    GITHUB_WEBHOOK_SECRET: app.webhook_secret,
  });
  return keyPath;
}

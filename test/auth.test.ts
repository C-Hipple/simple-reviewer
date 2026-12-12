import assert from 'node:assert/strict';
import type { Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { after, before, describe, it } from 'node:test';
import { safeNext } from '../src/auth.ts';
import type { Config } from '../src/config.ts';
import { createAppServer } from '../src/server.ts';

const PASSWORD = 'correct horse';
const PROXIED = { 'x-forwarded-for': '203.0.113.9', 'x-forwarded-proto': 'https' };

function baseConfig(dashboardPassword: string | undefined): Config {
  return {
    port: 0,
    host: '127.0.0.1',
    publicUrl: undefined,
    dashboardPassword,
    githubApiUrl: 'http://127.0.0.1:1',
    appId: undefined,
    privateKey: undefined,
    webhookSecret: undefined,
    claudeBin: 'claude',
    claudeModel: undefined,
    claudeEffort: undefined,
    claudeMaxBudgetUsd: undefined,
    claudeTimeoutMs: 1000,
    reviewInstructions: undefined,
    checkout: false,
    workDir: '/tmp',
    maxConcurrentReviews: 1,
    autoApprove: true,
    approveMinRating: 4,
    reviewDrafts: false,
    reviewOnPush: true,
    envFile: '/tmp/.env-unused',
  };
}

async function start(config: Config): Promise<{ server: Server; url: string }> {
  const { server } = createAppServer(config);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { server, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}` };
}

function login(url: string, password: string, extra: Record<string, string> = {}, headers: Record<string, string> = {}) {
  return fetch(`${url}/login`, {
    method: 'POST',
    redirect: 'manual',
    headers: { 'content-type': 'application/x-www-form-urlencoded', ...headers },
    body: new URLSearchParams({ password, ...extra }),
  });
}

describe('password login', () => {
  let server: Server;
  let url: string;
  before(async () => ({ server, url } = await start(baseConfig(PASSWORD))));
  after(() => server.close());

  it('redirects signed-out requests to the login page, even through a proxy', async () => {
    const res = await fetch(`${url}/`, { redirect: 'manual', headers: PROXIED });
    assert.equal(res.status, 303);
    assert.equal(res.headers.get('location'), '/login?next=%2F');
    const api = await fetch(`${url}/api/reviews`, { headers: PROXIED });
    assert.equal(api.status, 401);
  });

  it('keeps the webhook and health check outside the login', async () => {
    assert.equal((await fetch(`${url}/healthz`, { headers: PROXIED })).status, 200);
    assert.equal((await fetch(`${url}/webhook`, { method: 'POST', headers: PROXIED })).status, 503);
  });

  it('rejects a wrong password without setting a cookie', async () => {
    const res = await login(url, 'nope');
    assert.equal(res.status, 401);
    assert.equal(res.headers.get('set-cookie'), null);
    assert.match(await res.text(), /Wrong password/);
  });

  it('sets a long-lived HttpOnly session cookie that unlocks the dashboard', async () => {
    const res = await login(url, PASSWORD, { next: '/api/reviews' }, PROXIED);
    assert.equal(res.status, 303);
    assert.equal(res.headers.get('location'), '/api/reviews');
    const setCookie = res.headers.get('set-cookie')!;
    assert.match(setCookie, /HttpOnly/);
    assert.match(setCookie, /SameSite=Lax/);
    assert.match(setCookie, /Secure/); // the proxy said the client used https
    assert.match(setCookie, /Max-Age=2592000/);
    const cookie = setCookie.split(';')[0]!;

    const home = await fetch(`${url}/`, { headers: { ...PROXIED, cookie } });
    assert.equal(home.status, 200);
    assert.match(await home.text(), /Sign out/);
    assert.equal((await fetch(`${url}/api/reviews`, { headers: { ...PROXIED, cookie } })).status, 200);
  });

  it('rejects forged and expired cookies', async () => {
    const good = (await login(url, PASSWORD)).headers.get('set-cookie')!.split(';')[0]!;
    const [name, value] = good.split('=') as [string, string];
    const [expiry] = value.split('.') as [string];
    const forged = `${name}=${Number(expiry) + 1000}.${value.split('.')[1]}`;
    const expired = `${name}=${Date.now() - 1000}.${value.split('.')[1]}`;
    for (const cookie of [forged, expired, `${name}=garbage`]) {
      assert.equal((await fetch(`${url}/api/reviews`, { headers: { cookie } })).status, 401);
    }
  });

  it('signs out by clearing the cookie', async () => {
    const res = await fetch(`${url}/logout`, { method: 'POST', redirect: 'manual' });
    assert.equal(res.status, 303);
    assert.match(res.headers.get('set-cookie')!, /Max-Age=0/);
  });

  it('only redirects to paths on this site', () => {
    assert.equal(safeNext('/setup'), '/setup');
    assert.equal(safeNext('//evil.example'), '/');
    assert.equal(safeNext('https://evil.example'), '/');
    assert.equal(safeNext('/\\evil.example'), '/');
    assert.equal(safeNext(null), '/');
  });

  it('throttles repeated wrong passwords from one client', async () => {
    const headers = { 'x-forwarded-for': '198.51.100.7' };
    for (let i = 0; i < 10; i++) assert.equal((await login(url, 'bad', {}, headers)).status, 401);
    assert.equal((await login(url, PASSWORD, {}, headers)).status, 429);
    // Other clients are unaffected.
    assert.equal((await login(url, PASSWORD, {}, { 'x-forwarded-for': '198.51.100.8' })).status, 303);
  });
});

describe('without a password', () => {
  it('has no login page and stays local-only', async () => {
    const { server, url } = await start(baseConfig(undefined));
    try {
      assert.equal((await fetch(`${url}/login`)).status, 404);
      assert.equal((await fetch(`${url}/`)).status, 200);
      assert.equal((await fetch(`${url}/`, { headers: PROXIED })).status, 404);
    } finally {
      server.close();
    }
  });
});

import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, it } from 'node:test';
import { saveCredentials, upsertEnvFile } from '../src/setup.ts';

describe('upsertEnvFile', () => {
  it('replaces existing keys, appends new ones and keeps other lines', () => {
    const file = join(mkdtempSync(join(tmpdir(), 'env-')), '.env');
    writeFileSync(file, '# comment\nPORT=4000\nGITHUB_APP_ID=1\n');
    upsertEnvFile(file, { GITHUB_APP_ID: '99', GITHUB_WEBHOOK_SECRET: 'abc' });
    assert.equal(readFileSync(file, 'utf8'), '# comment\nPORT=4000\nGITHUB_APP_ID=99\nGITHUB_WEBHOOK_SECRET=abc\n');
  });

  it('creates the file when missing', () => {
    const file = join(mkdtempSync(join(tmpdir(), 'env-')), '.env');
    upsertEnvFile(file, { A: '1' });
    assert.equal(readFileSync(file, 'utf8'), 'A=1\n');
  });
});

describe('saveCredentials', () => {
  it('writes the private key with owner-only permissions and records its path', () => {
    const dir = mkdtempSync(join(tmpdir(), 'env-'));
    const envFile = join(dir, '.env');
    const keyPath = saveCredentials(envFile, { id: 123, slug: 's', html_url: 'u', pem: 'PEM', webhook_secret: 'whs' });
    assert.equal(readFileSync(keyPath, 'utf8'), 'PEM');
    assert.equal(statSync(keyPath).mode & 0o777, 0o600);
    const env = readFileSync(envFile, 'utf8');
    assert.match(env, /^GITHUB_APP_ID=123$/m);
    assert.match(env, new RegExp(`^GITHUB_PRIVATE_KEY_PATH=${keyPath}$`, 'm'));
    assert.match(env, /^GITHUB_WEBHOOK_SECRET=whs$/m);
  });
});

import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

const run = promisify(execFile);

/**
 * Fetch a single commit into `dir` and check it out, authenticating with an installation
 * token. The checkout is untrusted code, so it is isolated from the user's git config
 * (no global filters, credential helpers or hooks), LFS smudging is skipped, and symlinks
 * are checked out as plain files so they can't point Claude at files outside the checkout.
 */
export async function checkoutCommit(options: {
  dir: string;
  cloneUrl: string;
  sha: string;
  fallbackRef: string;
  token: string;
}): Promise<void> {
  const basicAuth = Buffer.from(`x-access-token:${options.token}`).toString('base64');
  const env: NodeJS.ProcessEnv = {
    PATH: process.env.PATH,
    HOME: process.env.HOME,
    GIT_TERMINAL_PROMPT: '0',
    GIT_LFS_SKIP_SMUDGE: '1',
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: '/dev/null',
    // Passed via env rather than argv so the token doesn't show up in `ps`.
    GIT_CONFIG_COUNT: '1',
    GIT_CONFIG_KEY_0: 'http.extraHeader',
    GIT_CONFIG_VALUE_0: `Authorization: Basic ${basicAuth}`,
  };
  const git = (...args: string[]) =>
    run('git', ['-c', 'core.symlinks=false', '-c', 'core.hooksPath=/dev/null', ...args], {
      cwd: options.dir,
      env,
      timeout: 10 * 60_000,
      maxBuffer: 16 * 1024 * 1024,
    });

  await git('init', '-q');
  try {
    await git('fetch', '-q', '--depth=1', '--no-tags', options.cloneUrl, options.sha);
  } catch {
    // Some servers refuse fetching by SHA; the PR ref points at the same (or a newer) commit.
    await git('fetch', '-q', '--depth=1', '--no-tags', options.cloneUrl, options.fallbackRef);
  }
  await git('checkout', '-q', '--detach', 'FETCH_HEAD');
}

#!/usr/bin/env node
// Stand-in for the `hermes` CLI in tests: records how it was invoked, writes a --usage-file
// report and prints FAKE_HERMES_OUTPUT (the model's final answer) the way `hermes -z` does.
import { appendFileSync, existsSync, writeFileSync } from 'node:fs';

const args = process.argv.slice(2);
const usageFile = args[args.indexOf('--usage-file') + 1];
if (process.env.FAKE_HERMES_LOG) {
  appendFileSync(
    process.env.FAKE_HERMES_LOG,
    JSON.stringify({
      args,
      cwd: process.cwd(),
      checkedOut: existsSync('hello.txt'),
      env: {
        HOME: process.env.HOME,
        HERMES_HOME: process.env.HERMES_HOME,
        HERMES_WRITE_SAFE_ROOT: process.env.HERMES_WRITE_SAFE_ROOT,
        OPENROUTER_API_KEY: process.env.OPENROUTER_API_KEY,
      },
      sawGithubEnv: Object.keys(process.env).some((key) => key.startsWith('GITHUB_')),
      sawAnthropicKey: 'ANTHROPIC_API_KEY' in process.env,
    }) + '\n',
  );
}
const failed = Boolean(process.env.FAKE_HERMES_FAIL);
writeFileSync(
  usageFile,
  JSON.stringify({ estimated_cost_usd: 0.17, cost_status: 'estimated', api_calls: 4, completed: !failed, failed }),
);
if (failed) {
  // Hermes prints the error and still exits 0.
  process.stderr.write('API call failed after 3 retries: simulated failure\n');
  process.exit(0);
}
process.stdout.write(process.env.FAKE_HERMES_OUTPUT ?? '');

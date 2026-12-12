#!/usr/bin/env node
// Stand-in for the `claude` CLI in tests: records how it was invoked and prints the
// JSON result given in FAKE_CLAUDE_OUTPUT (a structured review object).
import { appendFileSync, existsSync, lstatSync, readFileSync } from 'node:fs';

const prompt = readFileSync(0, 'utf8');
if (process.env.FAKE_CLAUDE_LOG) {
  appendFileSync(
    process.env.FAKE_CLAUDE_LOG,
    JSON.stringify({
      args: process.argv.slice(2),
      cwd: process.cwd(),
      prompt,
      checkedOut: existsSync('hello.txt'),
      linkIsSymlink: existsSync('link') ? lstatSync('link').isSymbolicLink() : null,
      sawGithubEnv: Object.keys(process.env).some((key) => key.startsWith('GITHUB_')),
    }) + '\n',
  );
}
if (process.env.FAKE_CLAUDE_FAIL) {
  process.stderr.write('simulated failure\n');
  process.exit(1);
}
const review = JSON.parse(process.env.FAKE_CLAUDE_OUTPUT ?? '{}');
process.stdout.write(
  JSON.stringify({
    type: 'result',
    subtype: 'success',
    is_error: false,
    result: JSON.stringify(review),
    structured_output: review,
    total_cost_usd: 0.42,
    duration_ms: 1234,
    num_turns: 3,
  }),
);

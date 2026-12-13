/**
 * Runs the review with Hermes Agent (https://github.com/NousResearch/hermes-agent) against a
 * model on OpenRouter, as an alternative to Claude Code.
 *
 * Hermes has no structured-output mode, so the review schema goes in the prompt and the JSON is
 * pulled out of the final answer. Its one-shot mode exits 0 even when the model call fails, so
 * success is read from the --usage-file report instead.
 */
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ClaudeError, REVIEW_SCHEMA, SYSTEM_PROMPT, childEnv, runProcess, validateReview, type ClaudeRun } from './claude.ts';

export const DEFAULT_HERMES_MODEL = 'anthropic/claude-opus-5.5';

/**
 * The prompt goes on the command line (`-z`), and Linux caps one argument at 128 KiB; diffs
 * larger than this are written to a file the agent reads instead.
 */
export const MAX_HERMES_INLINE_DIFF_BYTES = 80_000;

export interface HermesOptions {
  bin: string;
  cwd: string;
  prompt: string;
  model?: string;
  effort?: string;
  extraInstructions?: string;
  timeoutMs: number;
  /** Where Hermes keeps its config, sessions and logs for this run; a fresh temp dir if unset. */
  homeDir?: string;
}

const OUTPUT_INSTRUCTIONS = `Output format: your final answer must be a single JSON object matching this JSON Schema, and nothing else (no prose before or after it; a \`\`\`json fence is fine):
${JSON.stringify(REVIEW_SCHEMA)}`;

export function buildHermesPrompt(prompt: string, extraInstructions?: string): string {
  const system = SYSTEM_PROMPT.replace(
    'use Read, Grep and Glob to look at',
    'use the read_file and search_files tools to look at',
  ).replace('You cannot run code.', 'You cannot run code. Do not create, edit or delete any files.');
  const parts = [system];
  if (extraInstructions) parts.push(`Additional review instructions from the repository owner:\n${extraInstructions}`);
  parts.push(OUTPUT_INSTRUCTIONS, '---', prompt);
  return parts.join('\n\n');
}

export function buildHermesArgs(options: HermesOptions, usageFile: string): string[] {
  return [
    '-z', buildHermesPrompt(options.prompt, options.extraInstructions),
    '--usage-file', usageFile,
    '--provider', 'openrouter',
    '-m', options.model || DEFAULT_HERMES_MODEL,
    // File tools only: no terminal, web, browser, code execution or delegation.
    '-t', 'file',
    // Don't load AGENTS.md, SOUL.md, .cursorrules etc. from the PR's checkout into the prompt.
    '--ignore-rules',
  ];
}

/** Hermes config for the run; the home dir is fresh, so nothing else is loaded. */
export function hermesConfig(effort: string | undefined): string {
  const lines = ['agent:', '  max_turns: 60'];
  if (effort) lines.push(`  reasoning_effort: ${JSON.stringify(effort)}`);
  return `${lines.join('\n')}\n`;
}

export async function runHermes(options: HermesOptions): Promise<ClaudeRun> {
  if (!process.env.OPENROUTER_API_KEY) {
    throw new ClaudeError('No OpenRouter API key: pass `openrouter-api-key` when `agent` is hermes');
  }
  const home = options.homeDir ?? (await mkdtemp(join(tmpdir(), 'hermes-home-')));
  try {
    await writeFile(join(home, 'config.yaml'), hermesConfig(options.effort));
    const usageFile = join(home, 'usage.json');
    const env = childEnv();
    for (const key of Object.keys(env)) {
      if (/^(ANTHROPIC_|CLAUDE_CODE_|HERMES_)/.test(key)) delete env[key];
    }
    // A throwaway home (no user config, memory, skills, plugins or MCP servers), and file writes
    // confined to the checkout, which is discarded after the run.
    env.HOME = home;
    env.HERMES_HOME = home;
    env.HERMES_WRITE_SAFE_ROOT = options.cwd;

    const { stdout, stderr, exitCode } = await runProcess({
      bin: options.bin,
      args: buildHermesArgs(options, usageFile),
      cwd: options.cwd,
      env,
      stdin: '',
      timeoutMs: options.timeoutMs,
      name: 'Hermes',
    });
    const usage = await readFile(usageFile, 'utf8').then(JSON.parse, () => undefined);
    return parseHermesOutput(stdout, exitCode, stderr, usage);
  } finally {
    if (!options.homeDir) await rm(home, { recursive: true, force: true }).catch(() => {});
  }
}

/** The JSON object in the model's answer: the whole text, a fenced block, or the outermost braces. */
export function extractJson(text: string): unknown {
  const candidates = [text.trim()];
  for (const match of text.matchAll(/```(?:json)?\s*\n([\s\S]*?)\n\s*```/g)) candidates.push(match[1]!.trim());
  const first = text.indexOf('{');
  const last = text.lastIndexOf('}');
  if (first !== -1 && last > first) candidates.push(text.slice(first, last + 1));
  for (const candidate of candidates) {
    try {
      const value = JSON.parse(candidate);
      if (typeof value === 'object' && value !== null) return value;
    } catch {
      // try the next candidate
    }
  }
  return undefined;
}

export function parseHermesOutput(
  stdout: string,
  exitCode: number | null,
  stderr: string,
  usage: Record<string, unknown> | undefined,
): ClaudeRun {
  const tail = `stderr: ${stderr.slice(-1000) || '(empty)'} stdout: ${stdout.slice(0, 1000) || '(empty)'}`;
  if (exitCode !== 0 || usage?.failed === true) {
    throw new ClaudeError(`Hermes failed (exit ${exitCode}${usage?.failed ? ', run reported failed' : ''}). ${tail}`);
  }
  const structured = extractJson(stdout);
  if (structured === undefined) throw new ClaudeError(`Hermes returned no JSON review. ${tail}`);
  const cost = usage?.estimated_cost_usd;
  const calls = usage?.api_calls;
  return {
    review: validateReview(structured),
    costUsd: typeof cost === 'number' && usage?.cost_status !== 'unknown' ? cost : undefined,
    durationMs: undefined,
    numTurns: typeof calls === 'number' ? calls : undefined,
  };
}

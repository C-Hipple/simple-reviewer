import { readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

export interface Config {
  port: number;
  host: string;
  /** Public base URL GitHub can reach (used only to prefill the setup page). */
  publicUrl: string | undefined;
  /**
   * When set, the dashboard and setup pages sit behind a password login (and can be reached
   * through a tunnel or proxy). When unset they are only served to requests from this machine.
   */
  dashboardPassword: string | undefined;

  githubApiUrl: string;
  appId: string | undefined;
  privateKey: string | undefined;
  webhookSecret: string | undefined;

  claudeBin: string;
  claudeModel: string | undefined;
  claudeEffort: string | undefined;
  claudeMaxBudgetUsd: string | undefined;
  claudeTimeoutMs: number;
  /** Extra reviewer instructions appended to the system prompt. */
  reviewInstructions: string | undefined;

  /** Check the PR head out locally so Claude can read surrounding code. */
  checkout: boolean;
  workDir: string;
  maxConcurrentReviews: number;

  autoApprove: boolean;
  approveMinRating: number;
  reviewDrafts: boolean;
  reviewOnPush: boolean;

  /** Where the setup page writes credentials. */
  envFile: string;
}

function bool(name: string, fallback: boolean): boolean {
  const raw = process.env[name];
  if (raw === undefined || raw.trim() === '') return fallback;
  return /^(1|true|yes|on)$/i.test(raw.trim());
}

function int(name: string, fallback: number): number {
  const raw = process.env[name];
  if (raw === undefined || raw.trim() === '') return fallback;
  const value = Number.parseInt(raw, 10);
  if (!Number.isFinite(value)) throw new Error(`${name} must be an integer, got "${raw}"`);
  return value;
}

function str(name: string): string | undefined {
  const raw = process.env[name]?.trim();
  return raw ? raw : undefined;
}

function loadPrivateKey(): string | undefined {
  const path = str('GITHUB_PRIVATE_KEY_PATH');
  if (path) return readFileSync(resolve(path), 'utf8');
  const inline = str('GITHUB_PRIVATE_KEY');
  // Allow the PEM to be stored on one line with literal "\n" sequences.
  return inline?.replace(/\\n/g, '\n');
}

export function loadConfig(): Config {
  const approveMinRating = int('APPROVE_MIN_RATING', 4);
  if (approveMinRating < 1 || approveMinRating > 5) {
    throw new Error('APPROVE_MIN_RATING must be between 1 and 5');
  }
  return {
    port: int('PORT', 3000),
    host: str('HOST') ?? '127.0.0.1',
    publicUrl: str('PUBLIC_URL')?.replace(/\/+$/, ''),
    dashboardPassword: process.env.DASHBOARD_PASSWORD || undefined,

    githubApiUrl: (str('GITHUB_API_URL') ?? 'https://api.github.com').replace(/\/+$/, ''),
    appId: str('GITHUB_APP_ID'),
    privateKey: loadPrivateKey(),
    webhookSecret: str('GITHUB_WEBHOOK_SECRET'),

    claudeBin: str('CLAUDE_BIN') ?? 'claude',
    claudeModel: str('CLAUDE_MODEL') ?? 'claude-opus-5-5',
    claudeEffort: str('CLAUDE_EFFORT') ?? 'high',
    claudeMaxBudgetUsd: str('CLAUDE_MAX_BUDGET_USD'),
    claudeTimeoutMs: int('CLAUDE_TIMEOUT_MINUTES', 20) * 60_000,
    reviewInstructions: str('REVIEW_INSTRUCTIONS'),

    checkout: bool('REVIEW_CHECKOUT', true),
    workDir: resolve(str('WORK_DIR') ?? join(tmpdir(), 'simple-reviewer')),
    maxConcurrentReviews: Math.max(1, int('MAX_CONCURRENT_REVIEWS', 1)),

    autoApprove: bool('AUTO_APPROVE', true),
    approveMinRating,
    reviewDrafts: bool('REVIEW_DRAFTS', false),
    reviewOnPush: bool('REVIEW_ON_PUSH', true),

    envFile: resolve(str('ENV_FILE') ?? '.env'),
  };
}

export function isConfigured(config: Config): boolean {
  return Boolean(config.appId && config.privateKey && config.webhookSecret);
}

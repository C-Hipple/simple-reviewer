#!/usr/bin/env bash
# Push the GitHub App credentials that /setup saved to your local .env up to Fly as secrets.
# Usage: ANTHROPIC_API_KEY=sk-ant-... scripts/fly-secrets.sh [fly app name]
#    or: CLAUDE_CODE_OAUTH_TOKEN=... scripts/fly-secrets.sh   (token from `claude setup-token`)
set -euo pipefail

app_args=()
[ $# -ge 1 ] && app_args=(-a "$1")

env_file="${ENV_FILE:-.env}"
[ -f "$env_file" ] || { echo "$env_file not found. Run the local /setup flow first." >&2; exit 1; }

get() { grep -E "^$1=" "$env_file" | tail -n1 | cut -d= -f2-; }

app_id="$(get GITHUB_APP_ID)"
secret="$(get GITHUB_WEBHOOK_SECRET)"
key_path="$(get GITHUB_PRIVATE_KEY_PATH)"
key_path="${key_path:-./github-app.private-key.pem}"
[ -n "$app_id" ] && [ -n "$secret" ] && [ -f "$key_path" ] || {
  echo "Missing GITHUB_APP_ID, GITHUB_WEBHOOK_SECRET or private key file ($key_path)." >&2; exit 1; }

if [ -z "${ANTHROPIC_API_KEY:-}" ] && [ -z "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then
  echo "Set ANTHROPIC_API_KEY or CLAUDE_CODE_OAUTH_TOKEN so Claude Code can run on Fly." >&2; exit 1
fi

args=("GITHUB_APP_ID=$app_id" "GITHUB_WEBHOOK_SECRET=$secret" "GITHUB_PRIVATE_KEY=$(cat "$key_path")")
[ -n "${ANTHROPIC_API_KEY:-}" ] && args+=("ANTHROPIC_API_KEY=$ANTHROPIC_API_KEY")
[ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] && args+=("CLAUDE_CODE_OAUTH_TOKEN=$CLAUDE_CODE_OAUTH_TOKEN")

# --stage: store now, apply on the first deploy (works before the app has a machine).
fly secrets set --stage "${app_args[@]}" "${args[@]}"

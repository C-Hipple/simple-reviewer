#!/usr/bin/env bash
# Prints a SHA-256 over everything that goes into the simple-reviewer binary. The release workflow
# packs it next to each prebuilt binary, and install.sh only uses a prebuilt binary whose hash
# matches the action's own source.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if command -v sha256sum >/dev/null; then
  sha256() { sha256sum "$@"; }
else
  sha256() { shasum -a 256 "$@"; }
fi

find Cargo.toml Cargo.lock src -type f | LC_ALL=C sort | while IFS= read -r file; do
  sha256 "$file"
done | sha256 | cut -d ' ' -f 1

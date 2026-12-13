#!/usr/bin/env bash
# Puts the simple-reviewer binary for this runner on disk and writes its path to $GITHUB_OUTPUT as
# `bin` (outside Actions, prints it).
#
# The binary comes prebuilt from the GitHub release named after the version in Cargo.toml
# (v<version>, published by .github/workflows/release.yml). It is used only if that release was
# built from exactly this source (see source-hash.sh). Otherwise (a ref between releases, a fork
# with its own changes, or a platform with no prebuilt binary) it is built from source with cargo,
# after installing a Rust toolchain if the runner has none.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
repo=${ACTION_REPOSITORY:-C-Hipple/simple-reviewer}
releases_url=${SIMPLE_REVIEWER_RELEASES_URL:-https://github.com/$repo/releases/download}
version=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "$root/Cargo.toml" | head -n 1)
source_hash=$(bash "$root/scripts/source-hash.sh")
work=${RUNNER_TEMP:-${TMPDIR:-/tmp}}

case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) target=x86_64-unknown-linux-musl ;;
  Linux/aarch64 | Linux/arm64) target=aarch64-unknown-linux-musl ;;
  Darwin/x86_64) target=x86_64-apple-darwin ;;
  Darwin/arm64) target=aarch64-apple-darwin ;;
  *) target= ;;
esac

# The tool cache survives between jobs on self-hosted runners. Keyed by source hash, so a binary
# built from other source is never picked up.
cache_dir=${RUNNER_TOOL_CACHE:-$work}/simple-reviewer/$source_hash
bin=$cache_dir/simple-reviewer

finish() {
  "$bin" --version
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "bin=$bin" >>"$GITHUB_OUTPUT"
  else
    echo "$bin"
  fi
}

# Copy a binary into the cache with an atomic rename, since jobs on one runner may share it.
install_bin() {
  mkdir -p "$cache_dir" &&
    cp "$1" "$bin.tmp.$$" &&
    chmod +x "$bin.tmp.$$" &&
    mv -f "$bin.tmp.$$" "$bin"
}

# Runs without errexit (it is called as a condition), so every step checks for itself.
download() {
  if [ -z "$target" ]; then
    echo "No prebuilt simple-reviewer for $(uname -s)/$(uname -m)."
    return 1
  fi
  local url="$releases_url/v$version/simple-reviewer-$target.tar.gz" dir status=1
  dir=$(mktemp -d "$work/simple-reviewer-download.XXXXXX") || return 1
  echo "Downloading $url"
  if ! curl -fsSL --retry 3 --retry-connrefused -o "$dir/archive.tar.gz" "$url"; then
    echo "No prebuilt simple-reviewer v$version for $target."
  elif ! tar -xzf "$dir/archive.tar.gz" -C "$dir"; then
    echo "The downloaded archive is damaged."
  elif [ "$(cat "$dir/source-hash" 2>/dev/null)" != "$source_hash" ]; then
    echo "Release v$version was built from different source than this ref of the action."
  elif install_bin "$dir/simple-reviewer"; then
    status=0
  fi
  rm -rf "$dir"
  return "$status"
}

build() {
  echo "Building simple-reviewer $version from source."
  if ! command -v cargo >/dev/null; then
    if [ -x "${HOME:-}/.cargo/bin/cargo" ]; then
      PATH="$HOME/.cargo/bin:$PATH"
    else
      echo "Installing a Rust toolchain."
      export RUSTUP_HOME="$work/rustup" CARGO_HOME="$work/cargo"
      curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --quiet --profile minimal --no-modify-path
      PATH="$CARGO_HOME/bin:$PATH"
    fi
  fi
  local target_dir="$work/simple-reviewer-build"
  cargo build --release --locked --manifest-path "$root/Cargo.toml" --target-dir "$target_dir"
  install_bin "$target_dir/release/simple-reviewer"
}

if [ -x "$bin" ]; then
  echo "Using the cached simple-reviewer at $bin."
elif ! download; then
  build
fi
finish

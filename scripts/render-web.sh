#!/usr/bin/env bash
# Render always builds on site creation. Keep the editor out of that first deploy.
set -euo pipefail
cd "$(dirname "$0")/.."
export WEB_DIST=dist-web
if [[ "${FERROCODE_WEB_ENABLED:-}" != 1 ]]; then
  mkdir -p "$WEB_DIST"
  # Refuse to publish stale files if the build directory was reused.
  if [[ -n "$(ls -A "$WEB_DIST")" ]]; then
    echo "Expected an empty dist-web for the holding page" >&2
    exit 1
  fi
  printf '%s\n' '<!doctype html><html lang="en"><meta charset="utf-8"><title>Ferrocode</title><h1>Ferrocode</h1><p>The editor is coming soon.</p></html>' > "$WEB_DIST/index.html"
  exit 0
fi

rustup target add wasm32-unknown-unknown
if ! command -v trunk >/dev/null; then
  cargo install trunk --version 0.22.3 --locked
fi
node scripts/build-web.mjs --web-only

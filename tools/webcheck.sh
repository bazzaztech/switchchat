#!/bin/bash
# webcheck — the UI's regression check. jsdom lives in a scratch cache so the
# repo stays node_modules-free; run it against a live `switchchat serve`.
#
#   tools/webcheck.sh [http://localhost:8083/]
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")" && pwd)/webcheck.cjs"
CACHE="$HOME/.cache/switchchat-webcheck"
if [ ! -d "$CACHE/node_modules/jsdom" ]; then
  echo "webcheck: installing jsdom into $CACHE (once)…" >&2
  mkdir -p "$CACHE"
  cd "$CACHE"
  [ -f package.json ] || npm init -y >/dev/null 2>&1
  npm install jsdom --no-audit --no-fund >/dev/null 2>&1
fi

NODE_PATH="$CACHE/node_modules" exec node "$SCRIPT" "$@"
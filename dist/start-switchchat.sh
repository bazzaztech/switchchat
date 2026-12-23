#!/bin/sh
# switchchat start wrapper (design.md §8): PATH for Homebrew, resolve the
# config, exec the binary. The binary reads ./engines.json, then
# ~/.config/switchchat/engines.json; override with $SWITCHCHAT_CONFIG.
set -e
export PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:$PATH"
exec "$(dirname "$0")/switchchat" serve "$@"

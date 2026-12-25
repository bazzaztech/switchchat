#!/bin/sh
# switchchat start wrapper (design.md §8): PATH for Homebrew, resolve the
# config, exec the binary. Precedence: $SWITCHCHAT_CONFIG, then
# ~/.config/switchchat/engines.json, then ./engines.json (the repo example —
# last on purpose: the machine config wins over a checkout).
set -e
export PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:$PATH"
exec "$(dirname "$0")/switchchat" serve "$@"

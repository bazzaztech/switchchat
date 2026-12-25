#!/bin/sh
# copy-to-forgejo.sh — copy the release binaries to the Forgejo box, where
# the v* release gets cut (API or UI from there). Release binaries are
# assets, not git objects: they ride this copy, never a push — .gitignore
# keeps dist/switchchat-* out of the repo by design.
#
#   tools/copy-to-forgejo.sh [user@host] [ssh-port] [dest-dir]
#
# Defaults: ak@192.168.1.251, port 2222, dest ~/switchchat-binaries.
# Copies every dist/switchchat-<VERSION>-* binary except -host (the dev
# name for the aarch64 build) — linux/windows binaries join automatically
# once they land in dist/.
set -eu

cd "$(dirname "$0")/.."

HOST="${1:-ak@192.168.1.251}"
PORT="${2:-2222}"
DEST="${3:-~/switchchat-binaries}"
V="$(cat VERSION)"   # VERSION carries the v (v0.1.0) — describe-style already

FILES=""
for f in dist/switchchat-"$V"-*; do
	case "$f" in
	*-host) continue ;;
	esac
	[ -f "$f" ] || continue
	FILES="$FILES $f"
done
if [ -z "$FILES" ]; then
	echo "no dist/switchchat-$V-* binaries — run make release first" >&2
	exit 1
fi

ssh -p "$PORT" "$HOST" "mkdir -p '$DEST'"
# shellcheck disable=SC2086
scp -P "$PORT" $FILES "$HOST:$DEST/"
echo "copied to $HOST:$DEST"
ssh -p "$PORT" "$HOST" "ls -la '$DEST'"
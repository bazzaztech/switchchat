#!/bin/sh
# install.sh — macOS: build (or use dist/), install the binary + launchd
# job. Idempotent; re-run to upgrade. Linux/systemd lands with 4.4's
# follow-up once users demand it.
set -eu

cd "$(dirname "$0")"

if [ ! -x dist/switchchat ]; then
	echo "building release binary…"
	make release
	BIN=$(ls -t dist/switchchat-*-host | head -1)
	cp "$BIN" dist/switchchat
else
	BIN=dist/switchchat
fi

mkdir -p ~/Library/LaunchAgents ~/Library/Logs
sudo cp "$BIN" /usr/local/bin/switchchat
sudo cp dist/start-switchchat.sh /usr/local/bin/start-switchchat.sh
chmod +x /usr/local/bin/switchchat /usr/local/bin/start-switchchat.sh
cp dist/com.local.switchchat.plist ~/Library/LaunchAgents/com.local.switchchat.plist

# Seed the machine config from the repo example — the service resolves
# ~/.config/switchchat/engines.json, and a first run with nothing there is a
# respawn loop, not a teacher. An existing config is never touched.
if [ ! -f "$HOME/.config/switchchat/engines.json" ]; then
	mkdir -p "$HOME/.config/switchchat"
	cp engines.json "$HOME/.config/switchchat/engines.json"
	echo "seeded ~/.config/switchchat/engines.json from the example — edit it for your engines"
fi

launchctl unload ~/Library/LaunchAgents/com.local.switchchat.plist 2>/dev/null || true
launchctl load ~/Library/LaunchAgents/com.local.switchchat.plist
echo "switchchat installed — serve on 0.0.0.0:8083 (first run generates the token; see ~/Library/Logs/switchchat.log)"

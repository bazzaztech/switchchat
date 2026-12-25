#!/bin/sh
# install.sh — build (or use dist/), install the binary + the service:
# launchd on macOS, a systemd user unit on Linux. Idempotent; re-run to
# upgrade. GitHub Actions on v* tags are 4.4's deferred half — the
# clone-and-build path works today.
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

# Seed the machine config from the repo example — the service resolves
# ~/.config/switchchat/engines.json, and a first run with nothing there is a
# respawn loop, not a teacher. An existing config is never touched.
seed_config() {
	if [ ! -f "$HOME/.config/switchchat/engines.json" ]; then
		mkdir -p "$HOME/.config/switchchat"
		cp engines.json "$HOME/.config/switchchat/engines.json"
		echo "seeded ~/.config/switchchat/engines.json from the example — edit it for your engines"
	fi
}

case "$(uname -s)" in
Darwin)
	mkdir -p ~/Library/LaunchAgents ~/Library/Logs
	sudo cp "$BIN" /usr/local/bin/switchchat
	sudo cp dist/start-switchchat.sh /usr/local/bin/start-switchchat.sh
	chmod +x /usr/local/bin/switchchat /usr/local/bin/start-switchchat.sh
	cp dist/com.local.switchchat.plist ~/Library/LaunchAgents/com.local.switchchat.plist
	seed_config
	launchctl unload ~/Library/LaunchAgents/com.local.switchchat.plist 2>/dev/null || true
	launchctl load ~/Library/LaunchAgents/com.local.switchchat.plist
	echo "switchchat installed — serve on 0.0.0.0:8083 (first run generates the token; see ~/Library/Logs/switchchat.log)"
	;;
Linux)
	sudo cp "$BIN" /usr/local/bin/switchchat
	chmod +x /usr/local/bin/switchchat
	mkdir -p "$HOME/.config/systemd/user"
	cp dist/switchchat.service "$HOME/.config/systemd/user/switchchat.service"
	seed_config
	systemctl --user daemon-reload
	systemctl --user enable --now switchchat
	echo "switchchat installed — serve on 0.0.0.0:8083 (first run generates the token; journalctl --user -u switchchat -f)"
	;;
*)
	echo "unsupported platform: $(uname -s) — build and run 'switchchat serve' yourself" >&2
	exit 1
	;;
esac
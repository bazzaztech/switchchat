# <img src="web/switchchat.png" alt="" width="40" valign="middle"> Switchchat

One chat UI for every local inference engine.

A single small binary that chats with your local inference engines — llama.cpp,
oMLX, Splash, and anything else that speaks the OpenAI API — from one browser
page. One model picker, honest load state, streamed thinking, no accounts, no
plugins, no upsell.

- Engine + model picker with live load state — green `●` loaded, grey `○` cold
- One conversation, any engine — switch per message, A/B the same context
- Streamed reasoning in a collapsible block
- Token/sec and draft acceptance straight from the engine's own `timings`
- Sessions live in the browser; the API key never leaves the server
- Memories — context you keep, attached to a message as `[memory: title]`
- Runs on the inference server, chat from any browser on the LAN

---

> **Status:** Phases 0–3 and most of 4 are built (`serve`, `tui`, `status`,
> `ctl`, the web UI, the control endpoints, and the tools plane — two actors:
> the engine's plane, or switchchat); release packaging (4.4) is next.
> [`TODO.md`](TODO.md) is the status ledger; [`docs/design.md`](docs/design.md)
> is the specification.

![The web UI — engine picker, session, and a streamed reply with its thinking block](docs/screenshot-web.png)

![The TUI cockpit — engine and model state, and the operation log](docs/screenshot-tui.png)

## Install

```bash
cargo build --release
./target/release/switchchat serve   # binds 0.0.0.0:8083 from engines.json
```

On first run a shared token is generated at `~/.config/switchchat/token`
(printed to stdout); the browser asks for it once. `make release` builds the
host binary; see `TODO.md` 4.4.

## Setup — running as a service

`switchchat serve` in a terminal is the zero-setup path on any platform; the
service is only for keeping it alive. The config, the web UI, and the relay
are identical everywhere — what varies is persistence and engine controls.

### macOS

```bash
sudo ./install.sh
```

Builds (or reuses `dist/`), installs the binary, and loads a launchd job with
`KeepAlive`. Logs: `~/Library/Logs/switchchat.log`. Engine controls use the
`service.launchd` labels in `engines.json`.

### Linux

`sudo ./install.sh` — the same script as macOS: builds (or reuses `dist/`),
installs the binary, and loads a systemd **user** unit
(`dist/switchchat.service`). The manual path:

```bash
cargo build --release
sudo cp target/release/switchchat /usr/local/bin/
mkdir -p ~/.config/systemd/user
cp dist/switchchat.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now switchchat
journalctl --user -u switchchat -f
```

Engine controls for `service.systemd` labels run `systemctl --user` — the
same lifecycle verbs the macOS side speaks to launchctl. Chat, status, and
the relay are identical everywhere.

### Windows

Run `switchchat.exe serve` from a terminal (Task Scheduler or NSSM for
persistence). Chat, status, and the relay work in full; engine controls
don't — there's no launchd or systemd to drive. The token needs no
`/dev/urandom`: when it's missing, a clock-seeded fallback generates it, so
the gate is a real gate, not an accidental dev hatch.

## Configuration

One block per inference engine in `~/.config/switchchat/engines.json`. The
repo's `engines.json` is the minimal example — copy it and edit:

```bash
mkdir -p ~/.config/switchchat
cp engines.json ~/.config/switchchat/engines.json
```

Precedence: `--config` > `$SWITCHCHAT_CONFIG` > `~/.config/switchchat/engines.json`
> `./engines.json` — the machine config wins over a checkout's copy, so a clone
never shadows your engines.

| Field | Meaning |
|---|---|
| `name` / `short` | display name / picker abbreviation |
| `host` / `port` | engine address — `localhost` ⇒ start/stop controls on; a LAN host ⇒ chat + status only |
| `models` | `"api"` = discover via `/v1/models`; or `{file, current_key_file}` for a registry-driven engine |
| `state` | optional dialect overrides — `status_path` for the load-state report; `load`/`unload` path+body templates (`{model}` expands); absent ⇒ known shapes auto-probed |
| `service` | optional `launchd` / `systemd` unit labels for the controls — both declared ⇒ the host platform's manager wins |
| `log` | optional engine log path (surfaced in errors and status) |
| `post_swap` | optional commands run after a successful model swap |
| `api_key_file` | optional — first line is the engine API key (server-side) |
| `token_file` | optional — shared LAN token, generated on first run |

The model *list* is whatever `/v1/models` reports; the *state* (green/grey
dots) needs a dialect: the llama.cpp router's inline `status.value`, oMLX's
`/v1/models/status` report, or a registry source. An engine that speaks none
of these still lists — its models just stay cold. A `state` block lets any
engine declare its own.

**Tools** have two actors — the engine's plane, or switchchat. Search and
fetch are *capabilities*, and each has exactly one source per engine: the
user's choice. The settings drawer configures switchchat's side (a SearXNG
url — which enables `web_search` — and the fetch cap, riding on the tool
requests and winning over `engines.json`), and each engine card's capability
rows carry the per-engine decision: *engine | switchchat*, and the chat sees
the winner. The engine's remaining tools ride as they are (§4.10).

The full schema — tool planes, builtin search/fetch, remote engines — is in
[`docs/design.md`](docs/design.md) §3. An engine that's down, or a file that
doesn't exist, degrades: the engine shows `○ down`, the rest keeps working.

## License

MIT — see [LICENSE](LICENSE).

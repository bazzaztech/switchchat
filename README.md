# Switchchat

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
- Runs on the inference server, chat from any browser on the LAN

---

> **Status:** Phases 0–3 and most of 4 are built (`serve`, `tui`, `status`,
> `ctl`, the web UI, and the control endpoints); the tools plane (4.6/4.7)
> and release packaging (4.4) are next. [`TODO.md`](TODO.md) is the status
> ledger; [`docs/design.md`](docs/design.md) is the specification and
> [`docs/conversation.md`](docs/conversation.md) the design record.

## Install

```bash
cargo build --release
./target/release/switchchat serve   # binds 0.0.0.0:8083 from engines.json
```

On first run a shared token is generated at `~/.config/switchchat/token`
(printed to stdout); the browser asks for it once. `make release` builds the
host binary; see `TODO.md` 4.4.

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
| `service` | optional `launchd` / `systemd` unit labels for the controls (systemd adapter lands with 4.4) |
| `log` | optional engine log path (surfaced in errors and status) |
| `post_swap` | optional commands run after a successful model swap |
| `api_key_file` | optional — first line is the engine API key (server-side) |
| `token_file` | optional — shared LAN token, generated on first run |

The model *list* is whatever `/v1/models` reports; the *state* (green/grey
dots) needs a dialect: the llama.cpp router's inline `status.value`, oMLX's
`/v1/models/status` report, or a registry source. An engine that speaks none
of these still lists — its models just stay cold. A `state` block lets any
engine declare its own.

The full schema — tool planes, builtin search/fetch, remote engines — is in
[`docs/design.md`](docs/design.md) §3. An engine that's down, or a file that
doesn't exist, degrades: the engine shows `○ down`, the rest keeps working.

## License

MIT — see [LICENSE](LICENSE).

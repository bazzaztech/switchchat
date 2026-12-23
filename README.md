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
(printed to stdout); the browser asks for it once. Edit `engines.json` for
your engines. `make release` builds the host binary; see `TODO.md` 4.4.

## License

MIT — see [LICENSE](LICENSE).

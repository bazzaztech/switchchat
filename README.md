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

> **Status:** design phase — no code yet.
> [`docs/conversation.md`](docs/conversation.md) is the design conversation;
> [`docs/design.md`](docs/design.md) (in progress) is the specification.

## Install

*Coming with the first build.*

## License

MIT — see [LICENSE](LICENSE).

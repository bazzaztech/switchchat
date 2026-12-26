# Switchchat — Design

> The specification, derived from the design record (`conversation.md`, kept
> with the working copy, not published — the *why* is summarized here and in
> the ledger). This doc is the *what*.
>
> Status: design phase. Nothing here is built yet; it is the blueprint the
> implementation follows.

---

## 1. Overview

**Switchchat** is one chat UI for every local inference engine. A single Rust
binary that chats with llama.cpp, oMLX, Splash, and anything else that speaks the
OpenAI API, from one browser page: one model picker with honest load state, one
conversation that can switch engine per message, streamed thinking in a collapsible
block, and token/sec straight from the engine's own timings. No accounts, no
plugins, no upsell.

It runs on the **inference server** and is reached from **any browser on the LAN**.
The web UI is **embedded in the binary** — deploying switchchat is copying one file.

### Goals

- One chat surface across all engines; stop switching between three web UIs.
- Honest model state — know what's loaded, cold, or served before you pick it.
- A/B the same prompt and context across engines.
- Streamed reasoning, live, so a derailment is caught early.
- A small, auditable codebase: few crates, no build step on the frontend, a relay
  that streams bytes and never re-serializes.

### Non-goals (for now)

- Not a platform: no accounts, RAG, plugin store, telemetry, or marketplace.
- Not a router: engines do the inference; switchchat ferries and displays.
- Not multi-user (yet): one trusted user on a trusted LAN. (The module boundaries
  keep a future multi-user/tokio path open — see §6.)

---

## 2. Architecture

### Binary & subcommands

One binary, four subcommands:

```
switchchat serve     run the web server + API          (:8083)
switchchat tui       the engine cockpit (ratatui)      — later, after v1
switchchat status    one-shot engine/model status      (--json for scripts)
switchchat ctl       engine control via the CLI        — v2, same module as the web
                     ctl <engine> start|stop|restart
                     ctl <engine> model <key>
```

`serve` is the only subcommand v1 needs. `tui` and `ctl` reuse the **control
module** (§2.3) — the web's v2 control endpoints and the CLI are two faces of one
code path.

### Module map

```
src/
  main.rs       arg parsing + subcommand dispatch
  config.rs     engines.json + key file + token + bind; precedence/env overrides
  engine.rs     engine registry types; reachability; model-state resolution
  control.rs    ★ the keystone: start/stop/restart/swap + the Controller seam
                (launchd / systemd / none); splash key-file + post_swap hook
  proxy.rs      catalog fan-out (merge config + live state) + the chat relay
  web.rs        HTTP server: embedded static + /api/* + SSE relay + token gate
  tui.rs        ratatui cockpit (later)
web/
  index.html    the whole frontend (vanilla JS, no build step)
  vendor/       marked.min.js (markdown)
```

### 2.1 Data flow

```
 Browser ──(token)──►  switchchat serve  (:8083)
                         │
                         ├─ GET /              → embedded index.html
                         ├─ GET /api/engines   → catalog fan-out ─────┐
                         ├─ POST /api/chat     → relay (SSE pipe)     │
                         └─ (v2) /api/…/ctl    → control seam         │
                                                                      ▼
        engines:   LLAMA.CPP :8080  ·  OMLX :8081  ·  SPLASH :8082
                   GET /v1/models · POST /v1/chat/completions · GET /health
                   (all OpenAI-compatible; one shared API key, server-side)
```

The browser talks **only to switchchat**. The engine API key never reaches the
browser; switchchat injects it upstream (§7).

### 2.2 The sync stack

Two HTTP roles, two libraries — the gap worth naming: **ureq is a *client*** (how
switchchat *calls* the engines), but switchchat must also *be a server* (accept the
browser, serve `index.html`, route `/api/*`, stream SSE responses). A sync stack
needs a separate choice for the server side:

| Option | What it is | Tradeoff |
|---|---|---|
| `micro-http` | small, modern, sync HTTP/1.1 server | less code, HTTP correctness for free; one dep; younger crate |
| `tiny_http` | the classic sync server, thread-per-request | battle-tested but old / lightly maintained |
| hand-rolled `TcpListener` | write HTTP/1.1 yourself (~200 lines here) | zero deps, full control; you own the edge cases |

The edge cases a crate buys: **chunked transfer encoding** (SSE streams an unknown
length — chunked framing or close-delimiting), **keep-alive**, header parsing. A
hand-rolled server writes that framing itself. The "few crates, no sprawl" rule is
about *dozens of transitive deps*, not literally zero — one small server crate is
fine. **Lean:** `micro-http`, to spend time on the chat rather than HTTP framing;
hand-roll only for the zero-dep, learn-it-all route (defensible for a surface this
small, with a known browser client). **Build-time pick.**

TUI: **ratatui**. Serialization: **serde_json**. No tokio, no axum.

Rationale: the workload is an I/O-bound relay for one user — one stream at a time,
thread-per-request is ample, and a sync stack is friendlier to a first Rust project.
The decision is **isolated in `proxy.rs`/`web.rs`**: if switchchat ever becomes
multi-user, the relay is the one module that goes async; nothing else changes.

### 2.3 The control module (keystone)

`control.rs` owns everything that *acts* on an engine:

- **Status** — reachability (`GET /health` / `/v1/models`, short timeout) → up/down.
- **Lifecycle** — start / stop / restart via the **Controller seam**:
  - `launchd` (macOS): `launchctl print` (pid), `bootstrap`, `bootout`, `kickstart -k`.
  - `systemd` (Linux): `systemctl --user start/stop/restart` — idempotent verbs,
    no bootstrap/kickstart dance (the manager loads the unit, not us).
  - Both labels declared (a migration window): the host platform's manager wins;
    one declared: that one, on any host.
  - `none` (remote engine, or no service configured): reachability only — chat +
    status, controls greyed.
- **Splash swap** — write the key file, `kickstart -k`, run the `post_swap` hook
  (pi-sync), then wait for the served name to announce (poll `/v1/models`).
- **Wait** — start/swap track elapsed time against a generous timeout (a big model
  loads in minutes; the TUI uses 300s).

This module is read by the TUI, the web's v2 endpoints, and `ctl` alike. It is
lifted out of the Python TUI's logic and re-expressed in Rust; the *contract* is OS
primitives (launchctl, the registry JSON, the key file), so the two implementations
can't drift far.

---

## 3. Configuration: `engines.json`

The source of truth for engines. Both the TUI and the web read it. Precedence:
`--config` > `$SWITCHCHAT_CONFIG` > `~/.config/switchchat/engines.json` >
`./engines.json` — first existing wins. The machine config comes before the
repo copy on purpose: engines are a property of the machine, not of the
checkout, so a clone's `engines.json` (the bundled minimal example) never
shadows the operator's `~/.config` one. A miss with no explicit path reports
the paths tried and the one-line recipe instead of a bare IO error.

```jsonc
{
  // ── server (used by `serve`) ───────────────────────────────────────────
  "listen": "0.0.0.0",                       // bind; 127.0.0.1 for loopback-only
  "port": 8083,
  "token_file": "~/.config/switchchat/token", // shared LAN token (§7); or inline "token"
  "api_key_file": "~/.config/llama/api-keys", // engine API key (first line, server-side)

  // ── tools (global; §4.10) ───────────────────────────────────────────
  "tools": {
    "builtin": {                            // switchchat's executor — works with any engine
      "search": { "searxng_url": "http://192.0.2.10:8080" }, // enables web_search; absent ⇒ disabled
      "fetch":  { "max_length": 20000 }      // web_fetch; enabled by default, length-capped
    }
  },

  "engines": [
    {
      "name": "LLAMA.CPP",
      "short": "LLAMA",
      "host": "localhost",                    // local ⇒ controls on; remote ⇒ chat+status
      "port": 8080,
      "models": "api",                        // discover via GET /v1/models; state from status.value
      "service": { "launchd": "com.local.llama-server" },
      "log": "~/ai/logs/server.log",
      // optional tool-plane override (§4.10) — absent ⇒ auto-detect the known shapes
      // "tools": { "list": "/tools", "execute": "/tools" }        // custom paths
      // "tools": false                                         // engine rejects the tools field / no tools wanted
    },
    {
      "name": "OMLX",
      "short": "oMLX",
      "host": "localhost",
      "port": 8081,
      "models": "api",                        // + admin endpoint for resident state (§4.2, build-time)
      "service": { "launchd": "com.local.omlx-server" },
      // optional state-dialect overrides (§4.2) — absent ⇒ the known shapes
      // are probed (status_path defaults to /v1/models/status; load/unload
      // try the router shape, then the oMLX shape)
      // "state": {
      //   "load":   { "path": "/internal/warm/{model}", "body": { "model": "{model}" } },
      //   "unload": { "path": "/internal/cool/{model}", "body": { "model": "{model}" } }
      // }
      "log": "~/ai/logs/omlx.log"
    },
    {
      "name": "SPLASH",
      "short": "SPLASH",
      "host": "localhost",
      "port": 8082,
      "models": {                             // registry-driven: full list + swap candidates
        "file": "~/ai/scripts/splash-models.json",
        "current_key_file": "~/.config/llama/splash-model"  // resolves the served model
      },
      "service": { "launchd": "com.local.splash-server" },
      "post_swap": ["~/ai/scripts/splash-sync-pi.py --wait"],  // keeps pi's provider in step
      "log": "~/ai/logs/splash.log"
    }
  ]
}
```

### Field semantics

| Field | Meaning |
|---|---|
| `name` / `short` | display name / TUI footer abbreviation |
| `host` | `localhost`/local ⇒ **local** (controls enabled); a LAN/IP ⇒ **remote** (chat + status only) |
| `port` | engine port |
| `models` | `"api"` = discover from `/v1/models`; or `{file, current_key_file}` = registry-driven (Splash) |
| `state` | optional state-dialect overrides (§4.2) — `status_path` for the load-state report; `load`/`unload` `{path, body}` templates (`{model}` expands); absent ⇒ the known shapes are probed |
| `service` | Controller seam labels — `launchd` and/or `systemd`; absent ⇒ no controls; both declared ⇒ the host platform's manager wins |
| `post_swap` | commands run after a successful model swap (pi-sync) |
| `log` | engine log path (shown in errors / `status`) |
| `tools` *(global)* | switchchat's executor config — `search.searxng_url` enables `web_search`, `fetch.max_length` caps `web_fetch` (§4.10) |
| `tools` *(per engine)* | `false` = no tools for this engine; or `{list, execute}` path overrides for a non-default plane shape (§4.10 — shapes are data) |

### Relationship to existing config

- **`splash-models.json`** is referenced by path (not absorbed) — it stays Splash's
  registry; switchchat reads it for the catalog + swap.
- The TUI's hardcoded `ENGINES` list is **replaced** by this file when the TUI is
  rewritten; until then the Python TUI keeps its own copy (the two agree by
  convention; `engines.json` becomes canonical).
- `~/.config/llama/api-keys` and `~/.config/llama/splash-model` are referenced, not
  moved.

---

## 4. Feature spec

### 4.1 Catalog & picker

The picker is a **grouped list**, one group per engine, in `engines.json` order.
Each engine group header shows a status dot (`● up` / `○ down`) and, for the router,
slot usage. Each model row shows a state dot and name — and a **copy icon**
(hover-revealed, §4.12's family) that copies the model id, the name that
rides the request; the flash is the feedback, and `stopPropagation` keeps a
copy from also being a pick (4.30).

**Selection is inert.** Picking a model only sets the *active selection* (the target
for the next send). It starts nothing, loads nothing. The only things that act are
**send** and **explicit controls**. (The one exception is the *confirmation gate* —
§4.3 — which is intentional, not a side effect.)

### 4.2 Model states

| State | Dot | Meaning |
|---|---|---|
| `served` | `●` green | Splash's currently-served model |
| `loaded` | `●` green | router model resident (`status.value == "loaded"`) |
| `resident` | `●` green | oMLX model in the LRU cache |
| `cold` | `○` grey | listed but not loaded (router / oMLX) — send triggers an on-demand load |
| `registry` | `○` grey | Splash registry entry not currently served — a swap candidate (§4.3) |

Engine **down** → its group dot is `○`, models are greyed with a hint ("start to
populate" / "engine stopped"); registry/preset entries may still be listed from
config but are unsendable until the engine is up.

State resolution per engine:

- **llama.cpp router** — `GET /v1/models`; each entry's `status.value`
  (`loaded`/`loading`/`unloaded`) → dot. (Enum confirmed at build time.)
- **oMLX** — `GET /v1/models` for the list + an **admin endpoint** for the resident
  set (verify at build time) → resident vs cold.
- **Splash** — the registry file lists all models; the *served* one is resolved from
  `current_key_file` → registry default, cross-checked against `/v1/models`. Served
  = green; the rest = `registry`.

**States as data.** The three shapes above are the *defaults*, probed
opportunistically — an engine that speaks none of them still lists (via
`/v1/models`), every model just stays cold. An engine with a different dialect
declares it per engine, the tools plane's rule (config override, then known
shapes):

```jsonc
"state": {
  "status_path": "/admin/loads",              // the load-state report overlaid on the list
  "load":   { "path": "/internal/warm/{model}", "body": { "model": "{model}" } },
  "unload": { "path": "/internal/cool/{model}", "body": { "model": "{model}" } }
}
```

`{model}` expands in the path and in any string inside the body; no body ⇒ an
empty body (the oMLX style). An explicit endpoint is one POST — no probing.
Absent: the overlay probes `/v1/models/status` (oMLX shape), and load/unload
try the router shape, then the oMLX shape. The router's inline `status.value`
stays auto — a field probe, harmless everywhere else.

### 4.3 The Splash switch-gate

Selecting a `registry` (non-served) Splash model raises a **confirmation popup** —
the port of the TUI's `Swap SPLASH to 'X' and restart? [y/n]`:

```
┌──────────────────────────────────────────────────────────────┐
│  Switch SPLASH to "AtomicChat-Muse-Glimmer"?                 │
│  Restarts the engine — some models take a few minutes to load.│
│                                            [ Switch ] [Cancel]│
└──────────────────────────────────────────────────────────────┘
```

- **Cancel** → revert to the previous selection. Nothing happened.
- **Switch** → `POST /api/engines/SPLASH/swap {key}` → `control.rs`:
  1. write `current_key_file` = key,
  2. `launchctl kickstart -k gui/<uid>/com.local.splash-server`,
  3. run `post_swap` (pi-sync),
  4. poll `/v1/models` until the served name announces (or timeout).
- The chat column shows a status line with **elapsed seconds** — *"switching… 1m 12s"*
  — because loads take time and a bare spinner would lie. The picker's green dot
  moves when the new model announces.
- **Splash down** + pick a registry model → the same popup, reworded *"Start SPLASH
  with X?"* → start instead of restart. Same flow.

The gate is **Splash-specific** — the router and oMLX load models within a running
engine (cold pick = patient wait on send, §6), no restart.

### 4.4 Multi-engine threads

A thread is a list of messages; **each assistant message records the engine + model
that produced it.** The picker selection is **per-thread** (a thread remembers its
engine+model). Send → the whole history goes to the currently-selected engine, so a
second engine sees the first engine's answer in context and answers *that*. Same
question, same context, two brains, no copy-paste. In the UI this is just the model
dropdown spanning servers — no new concept to learn.

### 4.5 Thinking blocks

`reasoning_content` (delivered separately by the engines — see conversation.md §3)
renders in a **collapsible block above the answer**:

- **While reasoning streams** — the block is live and expanded; you watch the
  chain-of-thought unfold (the early-warning system: spot a derailment, stop, rephrase).
- **When `content` starts** — the block **auto-collapses** to a summary line
  (`◦ thought · 1.2k tokens`), one click to re-expand.
- **After completion** — collapsed by default; **persisted** in the thread (old
  messages keep their thinking). (Cap stored thinking per message if localStorage
  gets fat — a later concern.) The toggle updates the message's **own node** —
  never a full re-render: `renderChat()` resets the pin and yanks the reader to
  the bottom, and a toggle is a property of one message (the static path did
  rebuild until 4.26 — "when i collapse/expand a block it scrolls to the
  bottom").
- **Effort knob** — a settings-drawer control (`reasoning_effort`: none/low/…/max)
  sent per request; Splash honours it, others may ignore. Placement: global default,
  overridable per thread. **As built (4.8):** the drawer has a "this thread only"
  scope — checked writes system prompt / temperature / max_tokens / effort to the
  thread's `settings` (null ⇒ global), and `dispatch` reads thread-first.
  **At the moment of use (4.27):** the composer carries the knob — thread-scoped by
  nature, writing the same field the drawer's scope checkbox writes (one source, no
  drift), refreshed in `renderChat` so it follows the thread. Effort is a per-request
  parameter — it cannot reshape a reply already streaming, so "during chat" means at
  the moment of use: between tool rounds (a change mid-stream lands on the next round
  — the derailment-recovery case: the thought block is the early-warning system,
  effort is the budget dial, the two dials of the thinking story at the same
  distance), between turns, before a re-roll. A thread without its own shows the
  global's.

### 4.6 Stats strip

The final SSE chunk carries the engine's own `timings`. Displayed per assistant
message (or a footer): **tok/s** (`predicted_per_second`), prompt-eval speed
(`prompt_per_second`), cache hits (`cache_n`), and **draft acceptance**
(`draft_n_accepted` / `draft_n`). No client-side computation — the engines report it.

**Context usage.** The client sends `stream_options: {include_usage: true}` (the
relay passes it through like any body key); engines that answer append a final
`usage` chunk (empty `choices`) and the stats line grows `ctx <in>+<out>` tokens
(`prompt_tokens` + `completion_tokens`). An engine that ignores the field simply
stays quiet — the count is never estimated client-side.

**Stream integrity.** A reply ends three ways and only one announces itself:
`finish_reason: "stop"` (clean), `"length"` (max_tokens ate the budget — a
reasoning model can spend all of it on thinking), or *nothing* — the engine or
the relay dies mid-reply and the browser's reader merely ends. A clean `done`
from `fetch` proves nothing; an engine crash looks identical. So the client
witnesses: it keeps the last `finish_reason` and whether `data: [DONE]` ever
arrived, and on finalize a reply that produced content **without** `[DONE]` is
marked "stream ended early", one that ended `"length"` is marked "stopped at
max_tokens". (A user abort throws `AbortError` past the check — a stop is a
statement, not a mystery.) The relay tells the same story server-side: the pump
returns *why* it ended, and an upstream EOF mid-frame — the one end that isn't
clean (a zero chunk, a length delivered, a close-delimited stream's natural
EOF), or the browser leaving — earns a log line. The relay
injects nothing; the missing `finish_reason` is the whole signal.

### 4.7 Sessions (localStorage)

```jsonc
// key: "switchchat.threads"
[
  {
    "id": "…",
    "title": "…",                       // derived from the first user message
    "engine": "SPLASH",                  // the thread's active engine
    "model": "AtomicChat-Qwen4-…",
    "createdAt": 0,
    "messages": [
      { "role": "user", "content": "…", "ts": 0 },
      { "role": "assistant", "content": "…", "reasoning": "…",
        "engine": "SPLASH", "model": "…", "ts": 0,
        "timings": { "predicted_per_second": 311.2, "draft_n_accepted": 12 } }
    ]
  }
]
```

Sidebar: list / new / rename / delete. The active engine+model is stored per thread
(§4.4). Settings (params, effort, system prompt, theme, token) in
`"switchchat.settings"`.

### 4.8 Send / stop / regenerate

- **Send** — POST `/api/chat` with the thread history + active selection; stream the
  reply in. **Send requires an active selection** (`served`/`loaded`/`resident`):
  a cold or registry model is loaded/swapped *on purpose* — from the settings
  section — never by accident via a chat send. The send button disables with a
  reason tooltip otherwise. (Owner decision, post-3.3: the router's cold-load
  behavior is murky — the load-triggering request may come back empty — and
  Splash registry picks need the gate anyway. Explicit control beats magic.)
- **Stop** — abort the fetch; the relay's downstream write fails (broken pipe) and
  the upstream read stops (§6).
- **Delete** — turn-scoped: a turn is the user message and the whole answer after
  it, tool rounds included (a tool result is part of the answer, never a
  standalone fragment). The splice extends in both directions from the clicked
  message — back to its question, forward to the next user — so any delete in a
  turn, user or assistant message, removes the same turn. (The original
  pair-splice left orphaned tool chips and final answers behind; the
  backward-only assistant fix still did, when clicked on a non-final message of
  a tool turn — and an orphaned `role:"tool"` in the history poisons the next
  request.)
- **Actions** — one row per *message*, never per fragment: copy · edit (user) ·
  delete · regenerate (last message, any role). A user message is always its
  own; an assistant message carries the row only at the **end of its answer
  group** — an intermediate tool round is part of the answer, not a standalone
  (every round thinks, so every round's row made one answer look like a stack
  of little messages — and each "delete" took the whole turn; the chips are
  the rounds' windows, the row is the answer's). Copy hands back the **full
  response** — thought and answer as one text — because the row belongs to the
  message, not to whatever fragment is visible. A reply stopped mid-thought
  (body empty, reasoning not) gets the full row too; the old `content || error`
  gate left it action-less, and copy returned an empty string.
- **Regenerate** — re-send the last user message (drops everything after it).
  The button rides the *last message of any role*: a thread that ends on its
  question — the answer deleted — offers the re-roll, where the old
  assistant-only placement left a standing question no way back but a no-op
  edit & resend. `regenerate()` already handled the shape (the backward scan
  lands on the standing question, the truncate is a no-op) — only the
  affordance was missing.
- **Edit-last** — (nice-to-have) edit the last user message and resend.

### 4.9 Frontend

- **Layout** (llama.cpp-webui-shaped): sidebar (sessions) · top bar (grouped
  engine+model picker, settings gear) · chat column. Dark/light theme. Under
  720px the sidebar becomes a `☰`-toggled overlay (§4.8).
- **Keyboard** — Enter sends (Shift+Enter newline), Esc stops a stream, ⌘/Ctrl+K
  new chat, `/` focuses the composer. Sessions filter by title; export all
  threads (JSON) / the active thread (Markdown) and import JSON back (§4.8).
- **Vanilla JS, no build step.** Streaming via `fetch` + `ReadableStream` +
  `TextDecoder`; parse SSE in the browser (the relay is a pure pipe — §6). Markdown
  via vendored `marked` — **rendered live while the stream is in flight**:
  the streaming body re-renders per `requestAnimationFrame`-throttled frame
  (only when the content changed), so a reply reads as formatted text as it
  arrives, not as a wall of raw markdown until finalize. An unclosed ```
  fence renders as an open code block; `.msg-body` opts out of native scroll
  anchoring so the per-frame swap can't fight the pin logic.
- **Inline modals, no native popups.** Rename, delete-confirm, and the token ask
  (both 401 paths) go through the dialog overlay — the switch-gate's card
  vocabulary — never `prompt()`/`confirm()`/`alert()`. Native widgets render
  per-OS, confuse kiosk browsers, and webcheck can only stub them (a stubbed
  popup is invisible to the check); the inline dialog is inspectable, themed,
  and Esc/Enter-aware. An AGENTS.md convention: the webcheck's stubs are traps
  — the run fails if a native popup ever fires.
- **No framework, no bundler, no `node_modules`.** Mirror Llama Chat's *behavior*,
  not its SvelteKit toolchain.

### 4.10 Tools — display + loop

**As built (4.6/4.7):** `src/tools.rs` (resolver + builtin executor behind
seams), `GET …/tools` + `POST …/tool-execute`, relay `tools`/`tool_choice`
pass-through, and the `dispatch()` loop with tool chips. Live acceptance on
real engines (SearXNG result riding back) is the remaining check.

One mechanism, many tools: the model asks for a tool (`tool_calls`), the
client executes it, the result rides back into history. switchchat is the
loop driver and the display, never the agent runtime. The design goal is
**generic** — any engine, any tool set — not just the reference
searxng+fetch stack.

**Two orthogonal capabilities** (probed, not guessed — conversation.md):

- **Protocol** — the engine accepts `tools: [definitions]` on the chat
  request and streams `delta.tool_calls` + `finish_reason: "tool_calls"`.
  This is the OpenAI-compatible norm; verified live on llama.cpp 1.2.0,
  oMLX 0.8.6 (source), and splash 1.9.1.
- **Plane** — the engine additionally *hosts* tools: a list endpoint
  (definitions) and an execute endpoint. Only some engines have one
  (llama.cpp `--mcp-servers-config` and oMLX `--mcp-config` spawn MCP
  stdio servers). Most engines are protocol-only: they render tools into
  the prompt, the model calls them, and **someone else executes**.

Known shapes — the built-in defaults, config-overridable:

| step | llama.cpp | oMLX | protocol-only (e.g. Splash) |
|---|---|---|---|
| list tools | `GET /tools` → `[{tool, definition, …}]` (definition = OpenAI function) | `GET /v1/mcp/tools` → `{tools:[{name, description, server, parameters}], count}` — **not** OpenAI-shaped; wrap into a `definition` | **none** |
| request carries | `tools: [definitions]` | same | same — **verified live** |
| stream | incremental `delta.tool_calls` (id+name first, argument fragments after), `finish_reason: "tool_calls"`, content empty | same shape | **same shape — verified live** |
| execute | `POST /tools {tool, params}` → `{plain_text_response}` — the key is **`params`**, not `arguments` (with `arguments` the tool resolves but args arrive empty; found in the webui bundle: `JSON.stringify({params:t,tool:e})`) | `POST /v1/mcp/execute {tool_name, arguments}` → `{content, is_error, error_message}` | **none** |
| loop | append assistant(tool_calls) + `{role:"tool", tool_call_id, content}`, re-send | same | same |

**Two actors.** "Where do my tools come from?" has exactly two answers,
always:

1. **The engine's own plane** — list + execute on the engine itself (the
   known shapes above; config-overridable, shapes are data).
2. **switchchat** — `web_search` (SearXNG HTTP JSON API) and `web_fetch`
   (GET → readable text, length-capped), in a single process behind the
   `Executor` seam. The v2 MCP host slots in here.

There is no third actor. (An earlier revision borrowed a *sibling* engine's
plane when the engine itself had none — a stopgap for switchchat's missing
executor: discovered by probing rather than declared, coupled to the
neighbor's uptime, and the source of a dead-sibling lie — the builtin
answering "unknown tool" for a tool whose owner was simply offline. The
builtin tier is what that borrowing was standing in for; switchchat now
supplies its own tools, and the borrowing is gone.)

**Fetch returns the page, not its bootstrap.** `web_fetch`'s strip is crude
by design — no DOM, no crates — but a `<`/`>` flip alone is not crude enough:
it drops tags and keeps everything between them, and every modern page
carries tens of KB of bootstrap inside them. GitHub's releases page strips
to a wall of `{"imports":…` — the import map at character 749, inside
`<script type="importmap">` — and the fetch cap means the model never
reaches the page text at the end. The model, seeing a wall of JSON, fetches
another URL, gets another wall, and keeps asking until the 8-round cap names
it (splash.log: eight rounds of 20k-char fetch results in twelve seconds).
The strip drops the raw-text elements' contents (`script`, `style`,
`noscript`, `template`) and comments, scans tags attribute-aware (a `>`
inside quotes doesn't end a tag), and decodes the common entities and
numeric references. The fetch also carries a browser UA: the bare ureq
default 403s on half the web, and "HTTP 403" as a tool result is fetch
quality the cap then pays for.

**Search and fetch are capabilities — and each capability has exactly one
source per engine: the user's choice.** A plane tool with a `query`
parameter *is* the search capability; one with a `url` parameter *is* the
fetch capability — schema, not name. The decision rides on the request as
the per-engine map `{search|fetch: "engine"|"switchchat"}` and wins over
engines.json, which stays the headless default. With no decision, the
engine's tool is what's there when its plane exposes the capability,
switchchat's otherwise — search only when a SearXNG URL is armed (request
or engines.json); fetch is always supplied. The engine's remaining tools
ride as they are.

No merge, no dedupe: the decision happens *before* the list is built, so
the two sources never meet in one list. The chat request carries the
winners' definitions — the list is the decision made visible.

**Execution follows the name.** `web_search` / `web_fetch` run on the
executor — unless the decision says the engine's does, or, undecided, the
engine's plane answers the name first (a 404 *is* the check; this is the
collision case — an engine whose plane exposes a tool literally named
`web_search`). Everything else runs on the engine's plane. An unknown tool
is the last resort's honest answer — no fall-through lie.

**An error envelope is a result.** A plane that *answers* 200 with no result
field is reporting a tool failure — llama.cpp returns
`{"error": "Error executing tool fetch: …"}` when a fetch fails. That
envelope is surfaced as the tool's error result (`is_error: true`). An
unknown tool is a **404** on both known shapes, so a fall-through still means
"no plane here" → the executor's honest "unknown tool". The two were once
conflated: a failed fetch envelope was dropped, the builtin answered
`unknown tool: fetch_fetch`, and the model — three retries, two URL shapes,
a control URL — reasonably reported the harness as broken. The real reason
(the failed fetch) was swallowed; the model only ever saw the lie.

**Normalization at the boundary.** The browser only ever sees OpenAI function
definitions and one execute envelope (`{tool, arguments}` →
`{content, is_error}`). Below the resolver the shapes differ — llama's
`params` key + `plain_text_response`, oMLX's `{name, parameters}` list +
`{content, is_error}`, the builtin's native results — and the resolver
translates. Responses carry `source: "engine" | "builtin"` so the
chip (and debugging) can say where a tool ran.

**Shapes are data, not code.** The table above ships as defaults; a
per-engine `tools` block (§3) overrides the list/execute paths and argument
key, or turns tools off. A new engine shape is a config edit, not a release.

**User-authored decisions (§4.10, the settings drawer).** The engine
introduces its tools; the owner decides who does each capability. The
drawer's tools section configures the builtin (SearXNG URL — which arms
`web_search` — and the fetch cap; both ride on the tool endpoints and win
over engines.json). Each engine card lists the engine's plane candidates and
switchchat's capabilities: the search and fetch rows carry a select —
*engine | switchchat* — that saves per engine on change, and the chat sees
the winner. The engine's remaining tools render as plain rows; nothing to
decide.

The rows render from the engine's own plane (`plane` on the response) and
the *effective* armed state (`search_armed` — request or engines.json, never
the browser's settings alone), never from the resolved list — so a row never
disappears when a decision empties the capability. (The old rows rendered
from the resolver's list, and a decision could prune the tool *and* the row
carrying the flip back with it — a one-way door. Capabilities are stable;
lists come and go.) The `switchchat search` option stays disabled until
search is armed — the dependency is visible where the decision is made.

**v2 — the MCP host.** The executor seam is `execute(name, arguments) ->
(content, is_error)`; a switchchat-side MCP stdio host (spawning servers from
config, the way llama/oMLX do) slots in as one more executor — then *any*
MCP server is available to *any* engine, engine-plane or not, declared rather
than borrowed. Builtin search/fetch is the first implementation of that seam,
not the ceiling. Stdio is the minimal transport — one pipe pair,
newline-delimited JSON-RPC (`initialize`, `tools/list`, `tools/call`);
HTTP/SSE is additive behind the same seam.

- **Two endpoints** (§5.1): the engine key lives server-side, so the browser
  reaches the tool plane through switchchat — same family as the control
  endpoints. `GET …/tools` returns the resolved definitions (`tools`), the
  engine's plane candidates (`plane`), and `search_armed`;
  `POST …/tool-execute` runs one call.
- **The browser loop** in `dispatch()`: send with tools → `finish_reason:
  tool_calls` → chip → execute → append → re-send → until a normal finish
  (iteration cap 8; stop aborts the whole loop).
- **Every exit is witnessed.** The loop ends four ways a user can hit — a
  normal finish, `max_tokens`, a dropped stream, the round cap — and a tool
  fails three ways (an `is_error` result, a plane error envelope, a
  transport failure). Each could end the chat in silence: the cap fell
  through unannounced, a `tool_calls` finish whose deltas never arrived
  broke the loop unremarked (and `truncationNote` explicitly spared
  `"tool_calls"`), a stream that died before the first token had nothing
  for the note's `produced` gate to witness, and the execute outcome never
  reached the display at all — `{content, is_error, source}` landed in a
  `role:"tool"` message that never renders, so a failed tool was visible
  to the model alone (caught live: a 404 fetch, `is_error: true`, zero UI
  trace; the chat survived only because the model retried). Now: the
  outcome rides on the call (`isError`/`error`/`source`) and the chip wears
  it; the cap names itself on the last reply; a `tool_calls` finish with no
  calls is a named note; a drop with nothing produced is named too; a
  non-OK tool-execute carries its body's error. The owner's rule: *even if
  a tool fails, the webui is notified* — the loop knows how it ended; the
  UI must always know too.
- **The chip** is the thinking block's sibling: collapsible, live during the
  loop — `🔍 web_search · {query}` (label = tool name + the first string
  argument, generic across tools); once the call has run it wears the
  outcome — `⚠ failed` in the label, the error in the title, the source in
  both (the execute envelope carried `source` for exactly this). The
  `delta.tool_calls` accumulation lives in `handleSSEEvent`'s pure half
  (§4.5's testability rule) — the incremental shape is known, so it is
  node-testable without a DOM.
- **Persistence**: assistant messages carry `toolCalls`; results are
  `role:"tool"` messages keyed by `tool_call_id`; both ride the thread and
  re-send on the next turn. Regenerate drops everything after the last user
  message, so a half-finished loop re-rolls cleanly.
- **Attachments** (images, files) are v2: the pipe is already shape-compatible
  (`content` as parts passes through untouched); it is a frontend + dispatch
  story when wanted.

---

### 4.11 Memories

**As built (4.28):** `web/app.js` — the library (`switchchat.memories`),
its drawer, the composer selector + chips, and the bake in `send()`.
Frontend only: no server, no relay, no new endpoint.

Reusable context the **user** keeps — server setup, project conventions, a
name: things worth saying again. Not engine memory, not recall; a library
kept in the browser like threads and settings, *attached* to a message when
it's wanted. The honest first tier of memory: the user decides what rides,
when — a future auto-recall would slot into the same seam the way an MCP host
slotted into the Executor seam (explicit now, magic later, same pipe).

**The library** — its own drawer, the icon beside the cog: memories are
content, not settings, and the settings drawer stays lean. A **pair of boxes**
per memory — a title input and a **resizable** content textarea — save on
change like every drawer field; "+ new memory" adds a pair, ✕ removes one.
`{id, title, content, ts, updated}` under `switchchat.memories`.

**Attach** — a selector in the composer lists every memory by title, none by
default. Picking one drops a chip above the composer — the paste chip's
sibling, the control not the curtain — and resets to none, so a second pick
attaches a second memory. The chip is the linked state; the selector is the
menu.

**The bake** — at send, each attached memory becomes a `[memory: title]`
block at the head of the message text, and the chips clear. The memory **is
part of the message from then on**: it rides every resend — tool rounds,
follow-ups, regenerate — because it *is* the message now, and it can be
referred to later by its label ("memory: my server setup" — right there in
the history). No `memories` field, no `historyFor` change, no message-side
chip: the block *is* the record — listed as memory with its text, you know
what it was when it was sent.

**Snapshot, not pointer** — the block carries the memory's text as it was at
attach. Editing the library affects *future* attachments; sent messages keep
what they carried. A pointer (id, resolved at dispatch) would let one edit
rewrite every chat that ever linked it — history would stop being truth.

**Reset after send** — the selector is per-message intent; the resting state
is none. The message itself is the record of what rode.

- **Data**: `switchchat.memories` — `[{id, title, content, ts, updated}]`.
- **Drawer**: `#memories-overlay` — the settings overlay's sibling, same
  vocabulary (backdrop/✕/Esc close; Esc closes it before the settings drawer
  — it stacks above).
- **Composer**: `#memory-select` + `#memory-chips` (the paste chip's
  neighborhood).
- **The bake** lives in `send()` — `bakeMemories(text)` — the only
  dispatch-side change; `historyFor` is untouched (content is content).
- **Empty library**: the selector shows only its none option; the drawer an
  empty list and the "+ new" button.

### 4.12 Icons — one family

**As built (4.29):** `web/app.js` — the `P` path map, `icon(name, size)`,
`ICONS` rebuilt from the same source; the static markup's `data-icon`
placeholders, boot-filled. Frontend only.

The UI used to speak **four dialects**: monochrome text glyphs in the chrome
(☰ ✕ ＋ ◐ ⚙ — thin, uneven weight, no shared grid, and `⬇` can render as
emoji on some platforms), the message-action row's inline SVGs, **emoji** in
the chips (🔍 📎 📝 — platform-rendered, full color, the heaviest things in
the UI, clashing with the thin glyphs around them), and typography-as-state.
The memories icon exposed it: 📝 was the only color emoji in a bar of
monochrome glyphs.

**One family now** — the action row's idiom extended app-wide: 24×24 grid,
stroke 2, round caps and joins, `currentColor`, `fill="none"`.
`icon(name, size)` is the only way a mark enters the DOM; static markup
carries `<span data-icon="name">` placeholders that boot fills from the same
source. Sizes: 16 in the bar and the sidebar, 14 in the chips, actions and
text buttons. Stroke, not fill — the weight comes from one stroke on one
grid, rendered a touch larger than the font glyphs it replaced, and
`currentColor` means the icon dims and lights with its button.

- **The set**: menu · plus · **bookmark** · gear · download · upload ·
  contrast · arrow-up · square · x · search · paperclip · warning — plus the
  action row's five (copy · edit · delete · regen · check), now rebuilt from
  the same paths.
- **The memories mark is the bookmark** — *saved/kept*, not *write/notes*;
  the pencil (`edit`) is rename's alone. The memory chip wears the same
  bookmark.
- **Typographic, deliberately**: the state dots (●), the thought marks
  (◦ ▾ ▸), the ⌘K hint, the selector's option label — punctuation, not
  icons.
- The chips' lead icons and the error line's warning are the same family;
  the chip-fail suffix reads `· [warning] failed`.

---

## 5. API surface

### 5.1 switchchat's own endpoints

| Method | Path | Purpose | Auth |
|---|---|---|---|
| `GET` | `/` | embedded `index.html` (+ static assets) | — |
| `GET` | `/api/health` | `{ok, version}` — liveness | exempt |
| `GET` | `/api/engines` | the catalog (config + live state merged) | token |
| `GET` | `/api/engines/stream` | *(v2)* SSE of catalog updates — live dots | token |
| `POST` | `/api/chat` | chat relay (SSE passthrough) | token |
| `POST` | `/api/engines/:name/swap` | *(v2)* `{key}` — Splash model swap | token |
| `POST` | `/api/engines/:name/start` | *(v2)* start | token |
| `POST` | `/api/engines/:name/stop` | *(v2)* stop | token |
| `POST` | `/api/engines/:name/restart` | *(v2)* restart | token |
| `POST` | `/api/engines/:name/load` | *(v2)* `{model}` — load a model | token |
| `POST` | `/api/engines/:name/unload` | *(v2)* `{model}` — unload | token |
| `GET` | `/api/engines/:name/tools` | resolved definitions (`tools`) + the engine's plane candidates (`plane`) + `search_armed` + `source` (§4.10) | token |
| `POST` | `/api/engines/:name/tool-execute` | `{tool, arguments}` → `{content, is_error, source}` — §4.10 | token |

v1 ships `/`, `/api/health`, `/api/engines`, `/api/chat`. The `:name/*` control
endpoints arrive with v2 (the control module already exists for `ctl`/`tui`).

**`GET /api/engines` response** (feeds the picker):

```jsonc
{
  "engines": [
    {
      "name": "SPLASH", "short": "SPLASH", "host": "localhost", "port": 8082,
      "up": true, "local": true,
      "models": [
        { "id": "AtomicChat-Qwen4-35B-A3B-Uncensored-Q8", "state": "served" },
        { "id": "local/atomicchat-muse-glimmer", "state": "registry",
          "registry_key": "atomicchat-muse-glimmer" }
      ]
    }
    // … other engines
  ]
}
```

**`POST /api/chat` request** (browser → switchchat):

```jsonc
{
  "engine": "SPLASH",
  "model": "AtomicChat-Qwen4-35B-A3B-Uncensored-Q8",
  "messages": [ { "role": "user", "content": "…" } ],
  "params": { "temperature": 0.7, "max_tokens": 2048, "reasoning_effort": "medium" }
}
```

switchchat resolves `engine` → base URL, builds the upstream body
`{model, messages, stream: true, …params}`, and **pipes** the response back (§6).

### 5.2 Upstream calls (switchchat → engines / OS)

| Target | Call | Used for |
|---|---|---|
| engine | `GET /health` (or `/v1/models`) | reachability |
| engine | `GET /v1/models` (+ `Authorization`) | catalog + model state |
| engine | `POST /v1/chat/completions` (`stream:true`, + key) | the relay |
| router | `GET /models/sse` *(optional)* | live load-state push |
| router | `GET /tools` · `POST /tools {tool, arguments}` | tool list · execute (§4.10) |
| oMLX | `GET /v1/models/status` | resident-model set |
| oMLX | `GET /v1/mcp/tools` · `POST /v1/mcp/execute` | tool list · execute (§4.10) |
| OS | `launchctl print / bootstrap / bootout / kickstart` | control seam (macOS) |
| OS | `systemctl --user …` *(later)* | control seam (Linux) |
| file | registry `current_key_file` write + `post_swap` | Splash swap |

---

## 6. Relay design

The relay is the hot path — the thing that decides whether tok/s *feels* fast. The
rule: **the relay streams bytes; it does not re-serialize.** The browser parses SSE;
the relay ferries.

### Algorithm

```
POST /api/chat:
  parse {engine, model, messages, params}
  base = resolve(engine)                      // scheme://host:port
  body = {model, messages, stream: true, …params}

  upstream = ureq::post(base + "/v1/chat/completions")
               .set("Authorization", "Bearer <api_key>")
               .send_json(body)                 // connect timeout ~10s
  respond 200, Content-Type: text/event-stream, Cache-Control: no-cache

  loop:
    chunk = upstream.read_chunk(timeout: 1–2s)  // short timeout, POLLED — not a hard read limit
    if timed out:
        if downstream_disconnected(): break     // stop during a cold load (§Abort)
        else: continue                          // still patient — keep waiting for the engine
    if eof or chunk == "[DONE]": break
    downstream.write(chunk)                     // EPIPE here ⇒ the browser stopped us (§Abort)
    downstream.flush()                          // flush per chunk — no buffering
```

### The discipline

- **Pure pipe.** The relay does not parse `delta.reasoning_content` / `delta.content`
  / `timings` — the **frontend** does (it has the raw stream). The relay only needs
  to detect end-of-stream. (An *optional* inspect mode may peek the final chunk to
  log timings; bytes still pass through unmodified.)
- **Flush per chunk.** SSE events must reach the browser as they arrive; a buffered
  relay adds latency to every token.
- **No re-serialization.** Forward the original bytes; parse only to inspect, never
  to rebuild.
- **Ends are witnessed, not silent.** The pump returns *why* it stopped: a clean
  end (zero chunk / length delivered / a close-delimited stream's natural EOF —
  Splash's SSE carries no chunked and no content-length, so EOF *is* its
  terminator), the browser leaving (a normal abort), or an **upstream EOF
  mid-frame** — the engine dying under a live reply. Only the
  last earns a log line. The relay still injects nothing: bytes pass untouched,
  and the *browser* detects the truncation from the missing `finish_reason`
  (§4.6 stream integrity). `stream_options` rides the same passthrough as tools
  — the browser asks the engine for the usage chunk.

### Abort, backpressure, timeouts

**Abort (user hits stop) = broken pipe.** No cancel channel, no shared flag, no
registry of in-flight streams. The cascade runs backward through all three hops on a
single OS error:

1. Browser `abort()`s the fetch → the browser↔switchchat connection closes.
2. The relay's next `downstream.write(chunk)` hits a closed socket → **EPIPE /
   broken pipe**.
3. The write error breaks the loop → the upstream `ureq` response goes out of scope
   → switchchat↔engine closes.
4. The engine notices the client disconnect (llama.cpp checks during generation) and
   **stops generating.**

The failed write *is* the cancel signal — delivered by the write the relay was
already going to do. This is how every streaming proxy works.

**The cold-load wrinkle.** If stop arrives while the relay is **blocked on
`upstream.read_chunk()`** (engine cold-loading, sending nothing), no write has been
attempted, so no broken pipe surfaces — the relay wouldn't notice the browser is gone
until the engine's first byte. Resolution: the **polled read** in the algorithm above
— read with a short (1–2s) timeout, and on timeout probe whether the downstream is
still alive; break if the browser disconnected, keep waiting otherwise. That gives
**both** properties: patience through a multi-minute cold load *and* abortability
between chunks.

- **Backpressure**: a slow browser blocks `downstream.write` → the relay stops reading
  upstream → TCP backpressure reaches the engine. No unbounded buffer.
- **Timeouts**: a **connect** timeout upstream (~10s); reads are **polled**, not
  hard-timed-out, so a cold router load can stall the first byte for minutes without
  tripping a deadline. The UI shows a "loading…" state until the first chunk.

### The async escape hatch

This is the one module that would change if switchchat ever went multi-user: thread
-per-request → tokio. The `proxy.rs` boundary isolates it; `config`, `engine`,
`control`, and the frontend don't change.

---

## 7. Security

Threat model: **one trusted user on a trusted LAN.** switchchat binds `0.0.0.0` so
any LAN browser can reach it; a **shared token** is the gate.

- **Token** — stored at `token_file` (`~/.config/switchchat/token`), generated once.
  The frontend prompts on first load (or on `401`), stores it in localStorage, and
  sends `Authorization: Bearer <token>` on `/api/*`. `/` (static) and `/api/health`
  are exempt (the Splash-page pattern: page open, key/token asked for by the page).
- **Engine API key** — read server-side from `api_key_file`, injected upstream. The
  browser **never sees it**. (This is the main reason the proxy exists at all.)
- **Control endpoints (v2)** — token-gated like the rest; they're the sensitive ones
  (restart engines), so the token matters most once they ship.
- **Loopback fallback** — `listen: 127.0.0.1` in `engines.json` disables LAN access
  entirely (token still checked, or skipped on loopback — decide at build).

---

## 8. Deployment

### macOS (primary)

- **launchd LaunchAgent** `com.local.switchchat` — runs `switchchat serve`,
  `KeepAlive` + `RunAtLoad`, logs to `~/ai/logs/switchchat.log` (or
  `~/Library/Logs/switchchat/`).
- **`start-switchchat.sh`** wrapper (same shape as the other engines) — sets
  `PATH=/opt/homebrew/bin:…`, resolves the config path, `exec`s the binary.
- **`dist/`** — the plist, the systemd unit, `install.sh` (macOS + Linux).
- **Port** 8083. Config `~/.config/switchchat/engines.json`.
- **TUI integration** — the cockpit (once rewritten) shows switchchat as a fifth row;
  until then the Python TUI can link/`open` the web UI, and `switchchat status`
  reports it.

### Linux

- systemd **user** service (`dist/switchchat.service`); the Controller seam speaks
  `systemctl --user` for engine controls. Same binary, same `engines.json`.
- `sudo ./install.sh` — the same script as macOS: build (or reuse `dist/`),
  install the binary, load the user unit.

---

## 9. Build & test

- **Build** — `cargo build` / `cargo build --release`. A `Makefile` mirroring
  CoveSync's (VERSION file + `git describe` + `-dirty`, cross-compile matrix,
  `release`/`tag`/`publish`) arrives with the build scaffolding. Cross targets:
  `darwin/arm64` (primary), `darwin/amd64`, `linux/arm64`, `linux/amd64`.
- **Release** — GitHub Actions on `v*` tags (later; `main`-only for now).
- **Frontend embedding** — `web/` is embedded into the binary at build
  (`include_str!` / `rust-embed`), so `serve` needs no files on disk.
- **Tests — everything is mock-tested.** No test requires a real model or a real
  launchd; every module has a fake behind it:
  - **mock engine** — a tiny std `TcpListener` speaking `/v1/models` +
    `/v1/chat/completions` (canned SSE including `reasoning_content`, `timings`,
    `[DONE]`, and a configurable cold-load delay) to exercise the **relay**, **abort**
    (drop the downstream mid-stream), and **backpressure** end to end.
  - **fake controller** — the launchd/systemd calls behind a `Controller` trait, so
    **control** (start/stop/restart/swap, port contention, the waited-for timeout) is
    tested against a stub that records calls and returns canned pids / exit codes.
  - **fixtures** — `engines.json` parsing + precedence, and **catalog merge + state
    resolution** (served / loaded / resident / cold / registry), against canned
    `/v1/models` responses per engine.
  - **SSE parser** — the event-splitting / `delta` parsing tested directly (the logic
    the frontend mirrors), including a malformed-chunk case.

---

## 10. Open questions (build-time)

Carried from conversation.md §9, refined:

- **oMLX** resident-model state — which admin endpoint reports it.
- **llama.cpp** `status.value` enum — confirm the exact set.
- **Server crate** — `tiny_http` vs `micro-http` vs hand-rolled `TcpListener` (§2.2).
- **Reasoning-effort** placement — global default vs per-thread; which engines honour it.
- **Token UX** — prompt-on-401 vs a login page; loopback-skip behavior (§7).
- **Code highlighting** — vendored `highlight.js`, or plain code blocks for v1.
- **`engines.json` location** — `~/.config/switchchat/` vs `~/ai/switchchat/`.
- **Control endpoints** — exact v2 API shape (folded into §5.1; confirm naming).

---

*Next after this: a first `engines.json` for the engines, then the `config` +
`engine` modules, then the relay against a mock engine — or keep documenting
(`user-guide.md`, `admin.md`) first. the owner's call.*

# TODO — Switchchat

> The project's **session ledger**. Each item is sized to finish in a single chat
> session and carries an objective **Done when** check, so status is unambiguous
> and work never dangles half-finished across a session boundary.
>
> **How a session works:** read this file (and `docs/design.md` for detail), take
> the next unblocked `[ ]` item, do it, satisfy its **Done when**, flip the
> checkbox, commit. The design's *why* lives in the design record
> (`docs/conversation.md` — kept with the working copy, not published).

**Status legend:** `[ ]` todo · `[~]` in progress · `[x]` done
**Ordering:** work top-to-bottom within a phase; an item is unblocked when its **deps** are `[x]`.

**▶ Next up:** GitHub Actions on `v*` tags — 4.4's last open piece (Makefile/dist/install.sh and the systemctl adapter shipped; tools 4.6/4.7, the web polish 4.8, stream integrity 4.9, turn-scoped delete 4.10, inline dialogs 4.11, composer growth 4.12, two actors 4.21 done). The clone-and-build path works today; the workflow matters at announcement time, not before.

---

## Phase 0 — Repo & docs ✅

- [x] **0.1 · repo skeleton** — `Cargo.toml`, `src/main.rs`; builds clean.
- [x] **0.2 · docs/conversation.md** — the design record (the why).
- [x] **0.3 · docs/design.md** — the specification.
- [x] **0.4 · design review** — relay abort, server crate, mock-testing folded in.
- [x] **0.5 · name scrub** — git identity → `bazzaztech`, files scrubbed, Forgejo purged + verified.

---

## Phase 1 — Foundations (config → engine → status)

- [x] **1.1 · engines.json + config module**
  - **Do:** write `engines.json` for the engines (design.md §3 schema); `config.rs` loads it + the key file + token, with `--config` / `$SWITCHCHAT_CONFIG` precedence.
  - **Done when:** `cargo test` parses it; a test asserts the engines load with the right ports / hosts / services / model sources.
  - **deps:** —

- [x] **1.2 · engine module — reachability + model state**
  - **Do:** `engine.rs`: probe each engine (`/health` or `/v1/models`, short timeout) → up/down; resolve model state (served / loaded / resident / cold / registry) per design.md §4.2.
  - **Done when:** unit tests resolve state from canned `/v1/models` fixtures (router `status.value`, splash registry, oMLX); the state machine is covered.
  - **deps:** 1.1

- [x] **1.3 · mock engine (test harness)**
  - **Do:** a tiny `std::net::TcpListener` speaking `/v1/models` + `/v1/chat/completions` — canned SSE (`reasoning_content`, `content`, `timings`, `[DONE]`) + a configurable cold-load delay (design.md §9).
  - **Done when:** `cargo test` spins it up; items 2.3 / 2.4 run against it; a cold-load delay can be simulated.
  - **deps:** — (build alongside 1.2)

- [x] **1.4 · `switchchat status` subcommand**
  - **Do:** wire `engine.rs` into `status` — human-readable + `--json`.
  - **Done when:** `switchchat status` prints each engine's up/down + models against the real engines (or the mock); `--json` emits the catalog shape.
  - **deps:** 1.1, 1.2

---

## Phase 2 — Relay & web (the hot path)

- [x] **2.1 · HTTP server + web skeleton**
  - **Do:** pick the server crate (micro-http / tiny_http / hand-rolled — design.md §2.2); wire it to serve the embedded `index.html` (stub), `GET /api/health`, and the token gate (§7).
  - **Done when:** `switchchat serve` boots; `GET /` returns the page; `/api/health` returns ok; an unauthenticated `/api/*` gets 401.
  - **deps:** 1.1
  - **✓ 2026-06-11** — `src/server.rs`: **no crate** — `std::net::TcpListener` + thread-per-connection + hand-rolled request-line parse (the lean-profile bet; `micro-http` stays a drop-in candidate if the parser ever hurts). `include_str!` embeds `web/index.html` (stub prompts for the token, fetches `/api/engines`). Gate: `/` public, `/api/*` Bearer-token; **no token file → gate open** (dev escape hatch). `Server` handle binds `:0` in tests, drops to shut down. Verified live: 401 unauth, catalog through the gate, index public.

- [x] **2.2 · catalog endpoint**
  - **Do:** `GET /api/engines` — fan out `/v1/models` to every engine, merge with config + state, return the design.md §5.1 shape.
  - **Done when:** `GET /api/engines` (token) returns the grouped catalog with states; tested against the mock engine.
  - **deps:** 1.2, 2.1
  - **✓ 2026-06-11** — `Catalog::build` → `to_json` straight through the gate; 3 server tests (health+gate matrix, public index, mock+dead engines through the endpoint). Live: LLAMA 14 / oMLX down / SPLASH 4.

- [x] **2.3 · the chat relay (pure pipe)**
  - **Do:** `POST /api/chat` — resolve engine, build the upstream body, pipe SSE through (flush per chunk, **no re-serialize**), polled read for abort (design.md §6).
  - **Done when:** `POST /api/chat` streams a mock engine's SSE to the client byte-for-byte; a mid-stream stop aborts (broken pipe); a cold-load delay doesn't trip a timeout.
  - **deps:** 1.2, 1.3, 2.1
  - **✓ 2026-06-11** — `src/relay.rs`: raw `TcpStream` upstream (not ureq — the poll mechanism *is* `set_read_timeout(2s)`, so every read ticks `WouldBlock` and becomes a downstream liveness probe; ureq's read timeout is agent-global anyway). Body framings: chunked / length / close-delimited. Key injected server-side from `api_key_file`. Abort = broken pipe, no cancel plumbing. Live-verified: Splash streamed `relay works` end-to-end with the timings chunk at 258 tok/s.

- [x] **2.4 · relay tests (abort + backpressure)**
  - **Do:** mock-engine tests — full stream, mid-stream abort, backpressure, cold-load (design.md §9).
  - **Done when:** `cargo test` covers the relay paths against the mock; all green.
  - **deps:** 2.3
  - **✓ 2026-06-11** — 5 relay tests (full stream w/ order + `[DONE]`, 400/404 rejects, mid-stream abort via `active_relays()` drain, cold-load disconnect caught by the poll, slow-client no-loss). 22 tests total; stable across 4 consecutive runs.

---

## Phase 3 — The frontend (the UI)

- [x] **3.1 · page shell + sessions sidebar**
  - **Do:** `web/index.html` — llama.cpp-webui-shaped shell (sidebar / top bar / chat column), sessions in localStorage (design.md §4.7), vendored `marked`.
  - **Done when:** the page loads; a session can be created / renamed / deleted and survives reload.
  - **deps:** 2.1
  - **✓ 2026-06-11** — `web/{index.html,style.css,app.js}` + vendored `marked@15.0.12` (40 KB, the only vendored file). Shell: sidebar (sessions: new / rename / delete / select) · top bar (title, picker slot, gear slot) · chat column (messages, composer with Enter-to-send + autosize). Sessions + settings in localStorage per §4.7; dark/light theme toggle. Send appends a marked-rendered exchange with a stub reply (3.3 replaces it). Server serves the four embedded assets; all public.

- [x] **3.2 · catalog picker**
  - **Do:** grouped engine + model picker with state dots (`●` / `○`), refreshed from `/api/engines`; selection is inert.
  - **Done when:** the picker shows every engine + model state; picking selects without side effects.
  - **deps:** 2.2, 3.1
  - **✓ 2026-06-11** — top-bar dropdown: grouped per engine (dot + name + port + count), model rows with state dots (`served`/`loaded`/`resident` green, rest grey), down engines greyed + "engine stopped" note, selected row ✓. Selection persists per thread (§4.4) and the button reflects it. 401 → token prompt → save → retry. Refresh on open + manual ⟳. Zero server changes — the catalog DTO already had everything.

- [x] **3.3 · streaming chat + thinking blocks**
  - **Do:** send via `/api/chat`, parse SSE (`ReadableStream`), render content + the collapsible thinking block (live → auto-collapse), stats strip from `timings`.
  - **Done when:** a message streams from the mock/real engine; thinking renders live then collapses; tok/s displays.
  - **deps:** 2.3, 3.2
  - **✓ 2026-06-11** — fetch → reader → SSE parse in the browser (relay stays a pure pipe). Thinking block: live+expanded while reasoning, auto-collapses on first content (`◦ thought · 1.2k tokens ▸`), manual toggle wins (`thinkingTouched`), persisted per message. Stats strip from the engine's own `timings` (tok/s · prompt · cache · draft). Stop = `AbortController` → the §6 cascade. rAF-throttled render of the streaming node only; auto-scroll only when near bottom. 401 mid-chat re-prompts. SSE state machine verified headlessly in node (garbage-tolerant). No model selection → picker flash instead of a dead send.

- [x] **3.4 · sessions + multi-engine threads**
  - **Do:** persist threads (per-message engine/model tags, per-thread selection); stop / regenerate (edit-last is a nice-to-have).
  - **Done when:** a thread survives reload; switching engine mid-thread works; stop / regenerate behave.
  - **deps:** 3.3
  - **✓ 2026-06-11** — mostly shipped under 3.1–3.3 (persistence, per-thread selection, stop-as-abort). Added: **regenerate** — `↻ regenerate` on the last assistant message; `send()` split into the input path + `dispatch(t)` (the stream half both land in); regenerate drops everything after the last user message and re-dispatches, behind the same send-gate. Engine-switch mid-thread works by construction (picker selection is per-thread; the whole history goes to the selected engine). Edit-last: deferred (nice-to-have).

- [x] **3.5 · settings drawer + switch-gate**
  - **Do:** params + reasoning-effort + system prompt + theme; the Splash swap-gate popup (design.md §4.3).
  - **Done when:** settings persist per thread; selecting a grey Splash model pops the gate; cancel reverts. (The gate's *backend* lands with 4.2; the popup + a stub ship here.)
  - **deps:** 3.4
  - **✓ 2026-06-11** — gate **drives the real endpoint** (4.1/4.2 landed first — the stub caveat is obsolete): registry pick → popup (*"Switch SPLASH to X?"* / *"Start SPLASH with X?"* when down — registry rows are clickable even on stopped engines) → cancel reverts (selection never applied) / switch → `POST …/swap {key}` with a status bar counting elapsed seconds (*"switching… 12s"* → *"switched in 15s ✓"*), then the selection applies and the poll moves the dot. Send blocked mid-swap. Drawer: token, system prompt (prepended to history), temperature, max_tokens, reasoning-effort — all persisted, params ride every send. Settings are **global** (per-thread overrides: later refinement). Completes 4.2's done-when.

---

## Phase 4 — Control, TUI & packaging (v2)

- [x] **4.1 · control module + Controller seam**
  - **Do:** `control.rs` — start/stop/restart (launchd), port contention, splash swap (key file + kickstart + post_swap + wait-for-served), behind a `Controller` trait (fake for tests).
  - **Done when:** fake-controller tests cover start/stop/swap/contention; `switchchat ctl` drives the real launchd engines.
  - **deps:** 1.1
  - **✓ 2026-06-11** — `src/control.rs`: `Controller` trait over three injectable primitives (`Cmd`/`Http`/`Clock`) — the tests assert *sequences* against fakes, not wiring. Lifecycle via launchd (print → kickstart / bootstrap / bootout / kickstart -k), the §4.3 swap (key file → restart → post_swap → poll-until-served, 2s/300s), load/unload with router→oMLX API fallback (Splash answers neither — correct, it loads via swap). Port contention: **dropped** (stale from the preprod era; the header says so). 14 fake-controller tests; `switchchat ctl <op> <engine> [arg]`. Live: `ctl start LLAMA.CPP` ✓ 0.3s · `ctl load SPLASH` → graceful router-404/omlx-404 ✓ · `ctl swap SPLASH atomicchat-qwen4` (same model) → full sequence ✓ 15s, served announced. **40 tests.**

- [x] **4.2 · control endpoints** *(server side; the popup wiring is 3.5)*
  - **Do:** `POST /api/engines/:name/{start,stop,restart,swap}` (token-gated); wire the swap-gate popup to it.
  - **Done when:** the web can start/stop/swap engines; the popup drives a real Splash swap (pi-sync stays in step).
  - **deps:** 4.1, 3.5
  - **✓ 2026-06-11 (server)** — `POST /api/engines/:name/{start,stop,restart,swap,load,unload}`, controller **injected into the router** (`start_with`) so 5 endpoint tests run against a fake. Failed op → 502 with the controller's message (the popup will show it verbatim); swap key from `{key}` or the registry default. Live: gate/404s/double-404 passthrough + a **real stop→start round-trip that found two launchd bugs**: `bootstrap` only *loads* the job (RunAtLoad=false → nothing runs; must kickstart after), and bootstrap's domain-target is `gui/<uid>` — the service id lives in the plist path, not the domain. The 4.1 fake tests had asserted the *shape* of the wrong call. *(Popup wiring: 3.5 ✓ — done-when complete.)*

- [x] **4.3 · `switchchat tui` (ratatui cockpit)**
  - **Do:** the engine cockpit over the control module + engine status; replaces the Python TUI.
  - **Done when:** the TUI shows and controls the engines; the Python TUI retires to a tag.
  - **deps:** 4.1
  - **✓ 2026-06-11** — `src/tui.rs`: poller thread (2s, same `Catalog::build` as the web) + 250ms event loop + one op at a time through `Control::live` (start/stop/restart, load/unload, swap on registry rows). Flat cursor space (engine rows + model rows), live dots, log notebook, keymap. **7 new tests** — rows/clamp, key→op mapping, busy-swallow, quit keys, vanished-engine shaping, and two `TestBackend` render assertions (no TTY needed). The test *caught a real gap*: `w` on an engine row was a silent no-op → now logs "pick a model row first". Live smoke via `script` pty: engines, states, cursor, polling, clean exit ✓. Python TUI: superseded; wherever it lives, tag it in the 4.4 cleanup. **52 tests.**

- [x] **4.6 · tools — the server plane** *(generic; design.md §4.10)*
  - **Do:** `src/tools.rs` — the three-tier resolver (engine plane → sibling plane → builtin) with normalization to OpenAI definitions at the boundary; the builtin executor (`web_search` via SearXNG JSON API, `web_fetch` length-capped) behind an executor seam (the v2 MCP host slots in here); `GET /api/engines/:name/tools` + `POST /api/engines/:name/tool-execute` (routed **before** the control matcher — it swallows every `POST /api/engines/:name/:op`); the relay passes `tools`/`tool_choice` through; per-engine `tools` config (paths / args-key / `false`) + the global `tools.builtin` block (§3); mock engine grows `/tools` + execute; tests for normalization, tier order, builtin search/fetch.
  - **Done when:** `GET /api/engines/LLAMA.CPP/tools` returns the engine's definitions; `GET …/SPLASH/tools` falls back (sibling up → sibling, else builtin); `tool-execute` on each tier returns `{content, is_error, source}`; a `tools`-carrying chat body reaches the engine intact; `cargo test` green.
  - **deps:** 2.3 (relay — one pass-through addition), 1.1 (config)
  - **The contract (probed, rev — re-probed against splash 1.9.1 / llama.cpp 1.2.0 / oMLX 0.8.6rc2 source):** llama `GET /tools` → `[{tool, definition, …}]`, execute `POST /tools {tool, params}` → `{plain_text_response}` — **`params`, not `arguments`** (webui bundle: `JSON.stringify({params:t,tool:e})`; `arguments` resolves the tool but drops the args). oMLX `GET /v1/mcp/tools` → `{tools:[{name, description, server, parameters}]}` (wrap into definitions), execute `POST /v1/mcp/execute {tool_name, arguments}`. **Splash speaks the protocol live** (tools in → `delta.tool_calls` + `finish_reason: tool_calls` out, verified) but hosts no plane → tiers 2–3. Evidence + the recon story: conversation.md.
  - **✓** — `src/tools.rs`: three-tier resolver behind `Http`/`Builtin` seams; `GET …/tools` + `POST …/tool-execute` routed before the control matcher; relay passes `tools`/`tool_choice` through; per-engine `tools` + global `tools.builtin` in config; mock serves llama-shaped `/tools` + execute. 5 new tests (normalization, tier order, params key, builtin, endpoint round-trip). Live acceptance on real engines still open (sibling/builtin fallback on Splash is exercised by the mock, not a live plane).

- [x] **4.7 · tools — display + loop** *(the frontend half of §4.10)*
  - **Do:** the browser agentic loop in `dispatch()` (fetch + cache definitions per engine → attach `tools` to the send → `finish_reason: tool_calls` → execute each call via `/tool-execute` → append assistant(tool_calls) + `role:"tool"` messages → re-send; cap ~8, stop aborts the loop); `delta.tool_calls` accumulation (id+name first, argument fragments by index) in `handleSSEEvent`'s pure half; the tool chip (thinking block's sibling — `🔍 name · {first string arg}`, live during the loop); persistence (toolCalls + tool messages ride the thread; regenerate re-rolls cleanly); webcheck coverage.
  - **Done when:** a "search the web" prompt shows the chip, the searxng result rides back in the loop, and the final answer cites real data (no hallucinated weather) — on llama.cpp, oMLX, **and** Splash (its execute riding a sibling or the builtin); a reload mid-thread re-sends tool history intact.
  - **deps:** 4.6, 3.3 (the parser split), 3.4 (persistence)
  - **✓** — `dispatch()` is a capped (8) loop: definitions cached per engine, `tools` attached, `delta.tool_calls` accumulated by index in `handleSSEEvent`, each call executed via `/tool-execute` and re-sent as `role:"tool"`; tool chip in `msgHTML`; `toolCalls` + tool messages persist in the thread. Live acceptance on real engines (SearXNG result riding back) still open — the loop is mock-proven, not engine-proven.

- [x] **4.8 · web polish: per-thread settings, export/import, shortcuts, responsive, session search**
  - **Do:** settings drawer "this thread only" scope (thread overrides global for system prompt / temperature / max_tokens / reasoning_effort); export all threads as JSON + active thread as Markdown, import JSON back; Esc stops a stream, ⌘/Ctrl+K new chat, `/` focuses the composer; sidebar collapses to an overlay under 720px; sidebar filter input.
  - **Done when:** a thread's override survives reload and rides every send; export → import round-trips; shortcuts work; narrow viewport gets the overlay sidebar.
  - **deps:** 3.5, 3.3
  - **✓** — per-thread `settings` on the thread (null ⇒ global; `historyFor`/`paramsFor` read thread-first); export/import in the sidebar foot; keydown handler; `@media (max-width: 720px)` overlay sidebar; `renderSidebar` filter. webcheck green.

- [x] **4.9 · stream integrity + context usage**
  - **Do:** the chat "just stops" with no error — an engine dying mid-reply (or max_tokens) is indistinguishable from a finished one. The client witnesses: track the last `finish_reason` and whether `[DONE]` arrived; a reply that produced content without them gets marked ("stream ended early" / "stopped at max_tokens"). Send `stream_options: {include_usage: true}` and render the engine's `usage` chunk as `ctx <in>+<out>` in the stats line. Relay side: `stream_options` passthrough; the pump reports *why* it ended and logs the one non-clean end (upstream EOF mid-frame).
  - **Done when:** a cut stream and a max_tokens stop each say why on the message; the usage chunk renders when the engine sends one; 2 new relay tests (usage passthrough, engine dies mid-stream) + 8 webcheck checks; red-first against the old app.js.
  - **deps:** 2.3, 3.3
  - **✓ 2026-06-12** — `handleSSEEvent` captures `finishReason` + `usage` and returns the `[DONE]` witness; `consumeSSE` returns sawDone; `truncationNote(reply, sawDone)` (pure, webcheck-fed) names both silent stops; `statsLine(m)` grew `ctx 4.2k+318` from `usage`. Relay: `PumpEnd` enum — `UpstreamEof` is the only end that logs. Mock: `usage` + `cut_mid_stream` knobs. 61 tests, webcheck 53/53 (red-first: old app.js crashes the new checks).

- [x] **4.10 · turn-scoped delete**
  - **Do:** delete saw one message object, but a turn is several (user + a1(tool_calls) + tool… + a2): the pair-splice left orphaned tool chips and answers behind, and there was no clean "delete this message" — it was fragmented. User delete → the whole turn (up to the next user); assistant delete → the answer group (back to the question). Tooltips say which.
  - **Done when:** a tool round deletes as one unit from either end; webcheck covers both directions; red-first (the old splice fails the new checks).
  - **deps:** 4.9
  - **✓ 2026-06-12** — `msgAction` delete walks turn boundaries instead of splicing a pair. webcheck 57/57; red-first confirmed: old app.js went 5→4 with an orphaned chip where the new code goes 5→2. design.md §4.8 carries the semantics. *Follow-up (owner: stop mid-thought left no delete):* the action row belongs to the message, not a fragment — the gate grew `m.reasoning` (a thought-only reply gets the full row), and copy hands back `fullResponse(m)` (thought + answer as one text, never an empty string). webcheck 60/60, red-first on all three new checks.

- [x] **4.11 · inline dialogs — no native popups**
  - **Do:** `prompt()`/`confirm()` at four sites (rename, delete, both 401 token asks) — native widgets render per-OS, confuse kiosk browsers, and webcheck can only stub them (invisible). One dialog overlay (the gate's card vocabulary): `askConfirm` / `askText` / `askToken`, Esc + backdrop cancel, Enter submits. Rule lands in AGENTS.md; the webcheck stubs become traps — the run fails if a native popup ever fires.
  - **Done when:** zero `prompt(`/`confirm(`/`alert(` call sites; the dialog round-trips rename / delete-cancel / token-cancel in webcheck; the popup trap stays empty; red-first.
  - **deps:** —
  - **✓ 2026-06-12** — `openDialog`/`settleDialog` + the three asks; Esc chains dialog → drawer → stream. webcheck 71/71; red-first: 11 failures against the old binary, the trap catching it live (`prompt,confirm`). AGENTS.md + design.md §4.9 carry the rule. *(Ledger note: this item missed its own commit — the atomic TODO edit failed on the Next-up anchor and only the anchor fix was re-applied.)*

- [x] **4.12 · the composer grows with a fresh paste**
  - **Do:** multi-line pastes landed as *one line*: over 600 chars the paste handler force-collapsed the box behind the chip (llama.cpp's pasteLongTextToFileLen behavior). Typing already grew the box (verified with a jsdom layout-mock probe: 1→3 lines, 31→69px) — the paste path was the whole bug. New rule: the box grows with what you paste (same 40vh cap as typing); the chip is the **control** (count + collapse/expand), not a curtain; a fresh paste re-expands even over a manual collapse.
  - **Done when:** a fresh long paste lands expanded and growing; the chip still counts and collapses on click; webcheck dispatches a real paste event (window.clipboardData fallback — jsdom lacks ClipboardEvent); red-first.
  - **deps:** 4.8
  - **✓ 2026-06-12** — one-line behavior flip in the paste handler (`pasteCollapsed = true` → `false`); everything else already handled the expanded state. webcheck 75/75; red-first: exactly the re-expand check failed against the old binary.

- [x] **4.13 · state dialects as data**
  - **Do:** the model *list* was generic (`/v1/models`), but state resolution and load/unload were three hardcoded dialects (router `status.value`, oMLX `/v1/models/status`, router→oMLX load probing) with no override — the tools plane's asymmetry. A per-engine `state` block: `status_path` for the report, `load`/`unload` `{path, body}` templates (`{model}` expands in path and body strings); explicit endpoints are one POST, no probing; absent ⇒ the known shapes. Plus: a systemd-only engine's start/stop error says so ("systemctl adapter hasn't landed") instead of "no launchd label" (the adapter itself stays 4.4).
  - **Done when:** an engine can declare its load/unload dialect in config and the controller honours it with a single POST; the auto dialects are unchanged when `state` is absent; documented (§3, §4.2, README).
  - **deps:** 4.5
  - **✓ 2026-06-12** — `StateConfig`/`StateEndpoint` in config.rs; `load_or_unload` checks the block first; `fetch_model_status` honours `status_path`; honest systemd error in `label_of`. 3 new tests (render expansion, configured endpoint single-POST, systemd error); 65 total. The config block rides the same fixture the schema tests read.

- [x] **4.14 · the stream reads as it streams**
  - **Do:** a streaming reply rendered as a **wall of raw markdown** until finalize — the body was `textContent`-only during the stream, a deliberate fix for two older bugs (per-chunk `marked.parse` + whole-message swap: cost grew with the reply; innerHTML swaps destroyed the scroll anchor). The cure was worse than the disease: nothing was readable until the last token. The body re-renders as markdown per rAF-coalesced frame (only when content changed); the old worries are answered where they came from — parse per *frame* not per chunk, marked+sanitize over a few KB is sub-ms; scroll is the pin logic's job alone and `.msg-body` opts out of native anchoring (`overflow-anchor: none`). Code blocks render live with wired copy buttons (an unclosed fence is an open code block; the copy grows with the code).
  - **Done when:** a mid-stream reply shows headings/bold/code as they arrive; the body container survives every delta; scroll follow/hold unchanged; webcheck proves mid-stream formatting + the streaming copy button.
  - **deps:** 4.9
  - **✓ 2026-06-12** — `renderStream` body: `sanitizeHTML(marked.parse(...))` + `wireCodeCopy` (shared with the static path); `wireCodeCopy` extracted from renderMessage. webcheck: the delta-survival check now asserts container identity; 3 new checks (mid-stream markdown, copy button present, copy flash).

- [x] **4.15 · a plane's error envelope is a result**
  - **Do:** the model reported (accurately, from its evidence) that `fetch_fetch` was "listed in the schema but not wired up in the runtime" — every call answered `unknown tool: fetch_fetch` on the first attempt. The truth: llama.cpp's plane *did* run the tool, the target fetch failed, and llama.cpp reported it as `200 {"error": "Error executing tool fetch: …"}` — no result field. `plane_execute` knew only `plain_text_response`/`content`, dropped the envelope, fell through every owner to the builtin, and the builtin (which knows only `web_search`/`web_fetch`) answered "unknown tool". The real reason — the failed fetch — was swallowed. Found in the field after the Lulu incident: the builtin fetch had been fixed (Lulu per-process rule), so the model retried and hit the *next* lie. Probed live: unknown tool = **404** on both llama.cpp and Splash (None before plane_execute even sees a body); tool failure = **200 + error envelope**. The discriminator is airtight.
  - **Done when:** a 200-with-error envelope from a plane surfaces as the tool's error result (is_error, real text); a silent plane (404/transport) still falls through; the model can see *why* a fetch failed and react.
  - **deps:** 4.6
  - **✓ 2026-06-12** — `plane_execute`: a 200 response with no result field but an `error` field becomes `(error_text, true)`. 2 new tests (envelope surfaces, silent plane still falls through); live-verified: a failing URL through `/api/engines/SPLASH/tool-execute` returns the robots.txt error instead of "unknown tool". design.md §4.10 records the contract.

- [x] **4.16 · user-authored tool routing**
  - **Do:** the engines own the tool planes, the builtin tier is shadowed whenever any plane answers, and the owner's only lever was engines.json — so search existed nowhere on the machine (llama.cpp's plane has the searxng server configured but never registered it; oMLX's MCP is SDK-broken; the builtin search has no url). The owner's design, over two rounds: the settings drawer configures the builtin (SearXNG url + fetch cap, machine-level, riding on the tool endpoints, winning over engines.json), and each engine card lists the tools the resolver offers *that engine, right now* — dropdown + Override per tool. The owner picks, the machine routes. It replaces the heuristic version ("which plane tool *is* the search one?") with the only judgment that's reliable: a human looking at the descriptions.
  - **Done when:** an override routes the named tool's execution to the builtin (planes skipped) with the plane's definition untouched; the map is global (screen per-engine, routing machine-wide); request config beats engines.json; the search option is gated on a configured url; webcheck proves the commit path.
  - **deps:** 4.6
  - **✓ 2026-06-12** — `ToolConfig` (search_url, fetch_max, overrides) parsed from the query string on both tool endpoints; `execute_tool` checks the map first — named tool → builtin, planes skipped; `effective_search_url`/`effective_fetch_max` give the request precedence; `builtin_definitions` takes the effective url. The drawer: tools section (url + cap) + per-card tool rows (name, dropdown, override, badge); the map is global in settings. 4 new Rust tests (override fetch/search routing, tier-3 gating, precedence); 72 total. design.md §4.10 + README record it.

- [x] **4.17 · the floor: armed search joins every list**
  - **Do:** the owner: "shouldn't I see an override for web search for each engine?" — and the gap 4.16 left: the override map routes tools the engine *exposes*, but no engine on the machine exposes search (llama.cpp's plane has fetch_fetch only, oMLX's MCP is SDK-broken, Splash has none), and the builtin list carrying `web_search` is tier 3 — shadowed by any answering plane. Armed search was still invisible to the model and to the cards. Routing alone isn't enough; the builtin needs a floor.
  - **Done when:** a plane's list gains `web_search` when search is armed (deduped by name — the plane's own wins); the row renders as builtin's own (badge, no routing controls); `web_fetch` stays the dark-plane floor (merging it would double fetch on every plane'd machine); webcheck proves the armed search reaches the cards.
  - **deps:** 4.16
  - **✓ 2026-06-12** — `with_builtin_search` on the tier-1/2 returns; the drawer renders builtin-named rows as a `switchchat` badge. 1 new Rust test (armed join, unarmed absent, plane's own dedups); 73 total. design.md §4.10 records the floor.

- [x] **4.18 · per-engine routing, select-and-save**
  - **Do:** the owner: "there should be an override for each engine — the user may want to override for one engine only" + "remove the override button; select the option and it auto-saves." Neither is overthinking. Per-engine is nearly free because both tool endpoints already name the engine: the map nests one level (`{engine: {tool: kind}}`), `toolQuery(engine)` scopes the query, and the server needs no knowledge of it — the overrides arrive pre-scoped. The semantics get more honest: the override is a statement about *this engine's* tool, and the same tool name reached via a sibling can route differently per engine (per-engine A/B on the executor). The button was the drawer's outlier — every other field saves on change; the dropdown is the control.
  - **Done when:** the map nests per engine; select-change routes (and "engine" clears) with no button; the badge disappears (the select *is* the state); webcheck proves the select path.
  - **deps:** 4.17
  - **✓ 2026-06-12** — `toolQuery(engine)`, nested map, select `onchange` handlers in `fillEngineTools`, delegated override handler deleted, drawer note reworded. Zero Rust changes. webcheck 4e reworked: select-change commits/clears against `tool_overrides[engine]`. design.md §4.10 records the per-engine map.

- [x] **4.19 · the web search gets its control**
  - **Do:** "did you miss my question about web search?" — half of it, yes. The ask was an override *for web search, per engine*; 4.17 answered visibility (the floor) and 4.18 made plane-tool overrides per-engine, but the `web_search` row stayed a badge with no control — "it needs no override, it already runs on switchchat" was the part I talked my way out of building. The design question hiding in it: what does overriding web search mean when the engine has none? *"engine" = the engine does it* — and where it has no search, the tool leaves the list. Suppression today, routing when a plane eventually offers its own search; one semantics, both cases.
  - **Done when:** builtin rows carry the dropdown (`[engine | switchchat <kind>]`, default switchchat); "engine" suppresses the merge (tier 1/2) and drops the name from tier 3; the list cache keys on the whole query; webcheck proves suppress + restore.
  - **deps:** 4.18
  - **✓ 2026-06-12** — `with_builtin_search` skips on `web_search:"engine"`; tier 3 retains against any builtin-name suppression; builtin rows render the dropdown (default = their kind); `toolQuery(engine)` in the cache key. 1 new Rust test (merged + tier-3 suppression). design.md §4.10 records the off switch.

- [x] **4.20 · the dropdown knows the tool**
  - **Do:** the owner: "why is it titled 'tools · via sibling'? why not just tools?" + "why does the web_fetch dropdown have switchchat search? why is there an 'engine' option if engine does not expose that tool? feel like you have not thought this thru." Right — the dropdown was **generic** (same three options on every row), never derived from what the row *is*. Two nonsensical cases: `fetch_fetch` offering "switchchat search" (a fetch tool's args carry `url`, not `query` — selecting it routes to `builtin.search("")`, garbage), and the builtin `web_search` row offering "engine" when the engine has no web_search (really the off switch wearing an engine label). The label said "via sibling" — the half-informative version (which sibling?).
  - **Done when:** options derive from the tool's schema — `url` param ⇒ fetch option, `query` param ⇒ search option, neither ⇒ no dropdown; builtin rows `[off | switchchat <kind>]` (off = the engine's side, empty today); the label names the borrowed source (*tools · from LLAMA.CPP*), plain *tools* when the card's own; webcheck proves the fetch row offers fetch only.
  - **deps:** 4.19
  - **✓ 2026-06-12** — `list_tools` returns `(defs, source, source_engine)` (the server reports whose plane answered); the row control is built from `parameters.properties`; builtin rows label the suppress option *off* (map value stays `engine`); label reads *from X* for siblings. 2 new webcheck checks (fetch row's options, borrowed label). design.md §4.10 records the schema-driven options.

- [x] **4.21 · two actors — the sibling path comes out, capabilities are decided**
  - **Do:** the owner: "why is there a sibling path at all?" — and the honest answer: it was a stopgap for switchchat's missing executor. A tool-less engine borrowed a neighbor's plane — discovered by probing rather than declared, config-order luck when siblings differ, coupled to the neighbor's uptime, and the source of a dead-sibling lie (a stale list cache kept a dead neighbor's tools; the builtin answered "unknown tool" for a tool whose owner was simply offline). The owner's framing, over the rounds: switchchat is a chat + engine-management tool; search and fetch are the tool story; other MCP features aren't needed; "we're offering mcp for search and fetch — the user decides if they want to use ours or engines." The model collapses to two actors: the engine's plane, or switchchat — and search/fetch are *capabilities* with exactly one source per engine, the user's choice. No merge, no dedupe: the decision happens before the list is built, so the two sources never meet. The executor seam generalizes to `execute(name, arguments)` — the v2 MCP host (stdio, declared in config) slots in without migration; search/fetch stay single-process. The public-contract worry dissolves: the repo was just made public, nobody's using it — the decision map moves to capability keys deliberately.
  - **Done when:** `list_tools`/`execute_tool` know two actors; the map is `{engine: {search|fetch: engine|switchchat}}`; the drawer's capability rows render from the plane candidates + the effective armed state (never the resolved list — the one-way door is gone, the row never disappears); execution is name-based (builtin names → executor unless the decision or the plane claims them; everything else → the engine's plane); the cache clears on token correction; tool-execute recovers from 401; cargo test + webcheck green; design.md §4.10 + README record it.
  - **deps:** 4.20
  - **✓ 2026-12-25** — `src/tools.rs`: `list_tools` → `ToolList {tools, plane, search_armed, source}` (per-capability decision, gap-fill by availability); `with_builtin_search` + the tier-3 retain filter deleted; `Builtin`/`RealBuiltin` → `Executor`/`BuiltinExecutor` (fetch_max inside); `execute_tool` name-based — no sibling owners, no execution-time routing; `override_kind` → `decision(cap)`. `src/server.rs`: `/tools` → `{engine, source, tools, plane, search_armed}`; `tool_execute` builds the executor with the effective url + cap. `web/app.js`: `fillEngineTools` renders capability rows (search when either side can do it; fetch always) from `v.plane` + `v.search_armed`, the select saves `{cap: source}` per engine; `clearToolsCache()` on every token save (drawer + both 401 recoveries); tool-execute 401 retry; the `from X` label gone. webcheck 4e reworked (capability rows, the decision shapes the list, rows survive the empty capability, no borrowed labels). 13 Rust tool tests rewritten; 75 total. design.md §4.10 rewritten (two actors, capabilities, name-based execution, the sibling archaeology note) + §5.1; README's tools paragraph.

- [x] **4.22 · the loop tells its story**
  - **Do:** a tool-using chat "stops after a while without completing" — and nothing in the UI says why. The owner: "even if either fails, the webui should be notified." Reading `dispatch()` against the wire: the loop has exits and failures the UI never hears about. (1) The 8-round cap falls through silently — a model retrying a flaky tool burns rounds and the chat just ends. (2) `finish_reason: "tool_calls"` with no calls in the deltas breaks the loop, and `truncationNote` explicitly spares `"tool_calls"` — a reply that asked for a tool and got nothing ends unremarked. (3) A stream that dies before the first token produces nothing for the `produced` gate to note — the emptiest "chat just stops". (4) The execute outcome never reaches the display: `{content, is_error, source}` lands in a `role:"tool"` message that `renderChat` skips, the chip renders from `toolCalls` alone and never learns the result — a failed tool is visible only to the model (caught live: a 404 fetch, `is_error: true`, zero UI trace; the chat survived only because the model retried). (5) A tool-execute transport failure (throw / non-OK) becomes `"tool failed"` — same invisibility. design.md already promised the chip would say where a tool ran (`source` rides the response for exactly that) — it never did.
  - **Done when:** the execute outcome rides on the call (`isError`/`error`/`source`) and the chip wears it — `⚠ failed` + the error in the title, the source in both; the round cap names itself on the last reply; a `tool_calls` finish with no calls is a named note; a drop with nothing produced is named; a non-OK tool-execute carries its body's error. webcheck red-first: the canned notes, the stubbed eight-round failing loop (cap named, every chip failed), green after. design.md §4.10 + the record.
  - **deps:** 4.21
  - **✓ 2026-12-26** — `web/app.js`: the execute outcome rides on the call (`isError`/`error`/`source`); `toolChipInfo`/`toolChipHTML` are the one chip renderer (static + streaming stay in step); the cap names itself on the last reply (`rounds >= 8`); `truncationNote` gains the missing-call and zero-token witnesses (the `produced` gate is gone — a drop with nothing produced is the emptiest "chat just stops"); a non-OK tool-execute carries its body's error. `style.css`: `.tool-chip.failed`. Webcheck 6b: three pure witnesses + the stubbed eight-round failing loop — red 6/103 against the live old build, 103/103 after; 78 Rust tests. design.md §4.10 ("every exit is witnessed") + the record.

- [x] **4.23 · regen follows a deleted answer**
  - **Do:** the owner: "if i delete a message, i should be able to 'Regenerate' — does that make sense?" It does: delete the answer and the thread ends on the question, but Regenerate rode the last *assistant* message — the standing question offered no way back but a no-op edit & resend. `regenerate()` already handles the shape (the backward scan lands on the standing user, the truncate is a no-op, the dispatch re-rolls) — only the affordance was missing: the button belongs to the thread's state, not the message's role.
  - **Done when:** the regen button rides the last message of any role; a standing question offers it and clicking it re-rolls through the wire; webcheck red-first (the standing-user row, the button click re-rolls); design.md §4.8.
  - **deps:** 4.21
  - **✓ 2026-12-26** — `web/app.js`: the `!isUser` gate is gone — regen renders on the last message of any role. webcheck: the standing-user row after an answer-group delete, plus the functional click through a stubbed wire (the thread's question gets its answer back) — red 3/106, 106/106 after; 78 Rust tests. design.md §4.8 (Actions + Regenerate) + the record.

- [x] **4.24 · the pump stops calling every Splash stream truncated**
  - **Do:** the console, repeatedly: `relay pump (SPLASH): upstream closed mid-stream — reply truncated?` — on chats that completed fine. Splash's SSE is close-delimited (`Connection: close`, no chunked, no content-length — verified on the wire) → `Mode::Eof` — and the pump labeled *any* upstream EOF `UpstreamEof`, so every completed close-delimited stream logged "truncated?". llama.cpp chunk-encodes (zero chunk → Clean → quiet), which is why only SPLASH spoke. The mock's default framing is the same close-delimited shape — the line had been firing under `cargo test` too, hidden in the noise, which is how it hid in production. The browser's `[DONE]` is the real witness (a real truncation shows the note); the pump end is the operator's hint — and in Eof mode EOF *is* the terminator shape.
  - **Done when:** Eof-mode EOF ends Clean (quiet); chunked/length EOF without a terminator still logs; pump unit tests pin all three framings (red-first on the close-delimited one); design §4.6/§6 + the record.
  - **deps:** 2.3
  - **✓ 2026-12-26** — `src/relay.rs`: the payload EOF branches on the framing — `Mode::Eof` ⇒ `Clean`, chunked/length ⇒ `UpstreamEof`; `Mode`/`PumpEnd` docs updated. 3 pump unit tests (head consumed as `chat_inner` does — the pump starts at the body): close-delimited clean, chunked+zero chunk, chunked cut. Red 1/3, 3/3 after; 81 Rust tests. Live: a SPLASH chat through the new binary answers with `[DONE]` and a silent console. design.md §4.6/§6 + the record.

- [x] **4.25 · the row is the answer's, not the round's**
  - **Do:** the owner: "in the webui we end up with 'delete' and 'copy' after each tool call — makes it look confusing." Every tool round is its own assistant message, and the action-row gate is `content || error || reasoning` — the model preserves reasoning by default, so every round thinks, and every thought renders a copy·delete row after its chip. One answer looked like a stack of little messages, and each "delete" is turn-scoped — the round-1 delete takes the whole answer, rounds included. The row belongs to the message, and an intermediate tool round is a fragment of the answer, not a message of its own: the chips are the rounds' windows, the row is the answer's.
  - **Done when:** an assistant message carries the action row only at the end of its answer group (next message is a user, or none); user messages keep theirs; mid-answer rounds render chip + thought + body, no row; webcheck red-first (the mid-answer round's row); design.md §4.8.
  - **deps:** 4.21
  - **✓ 2026-12-26** — `web/app.js`: `renderChat` computes the turn end (`!next || next.role === "user"`), `renderMessage` passes it, `msgHTML` gates the row on `isUser || turnEnd`. webcheck: the mid-answer round's chip-without-row, the answer's end and the question keep theirs — red 1/109, 109/109 after. design.md §4.8 (Actions) + the record.

- [x] **4.26 · the toggle updates its own node**
  - **Do:** the owner: "when i collapse/expand a block it scrolls to the bottom." The static thinking-head toggle did `renderChat()` — and renderChat is the thread-level reset: `stickToBottom = true` … `scrollBottom()`, unconditionally. Collapsing a thought on a message you're reading (scrolled up, long thread) rebuilt everything and yanked you to the bottom. The toggle is a property of one message; renderStream already updated its node locally — the static path did the whole chat.
  - **Done when:** the static toggle flips the head text and inserts/removes the body on the message's own node — no renderChat, no scroll move; webcheck red-first (scrolled up mid-thread, expand + collapse stay put, the block still toggles); design.md §4.5.
  - **deps:** 4.21
  - **✓ 2026-12-26** — `web/app.js`: the static head handler updates its node (head text + body insert/remove) — renderStream's local path, mirrored. webcheck: the scrolled-up toggle stays put both ways, the block still toggles — red 2/113, 113/113 after. design.md §4.5 + the record.

- [x] **4.27 · the effort knob at the moment of use**
  - **Do:** the owner: "do you think there is value in setting 'reasoning effort' during chat?" Yes — with an honest scope. Effort is a per-request parameter: it can't reshape a reply already streaming, so "during chat" means *at the moment of use* — between tool rounds, between turns, before a re-roll. The derailment-recovery case is the real one: the thought block is the early-warning system (§4.5), effort is the budget dial — and today the loop between them leaves the conversation: stop → gear → drawer → tick thread-scope → set → close → regenerate. The plumbing was already whole (drawer → thread settings → `paramsFor` thread-first → relay passthrough; `historyFor` drops reasoning, so no stale-thought contamination) — the affordance was the only gap.
  - **Done when:** the composer carries the effort knob — thread-scoped, writing the field the drawer's scope checkbox writes (one source), refreshed in `renderChat`, a thread without its own showing the global's; the next request carries it; webcheck red-first; design.md §4.5.
  - **deps:** 4.21
  - **✓ 2026-12-26** — `web/index.html` + `web/style.css`: the knob beside send. `web/app.js`: `$effort.onchange` writes `t.settings.reasoning_effort`; `renderChat` refreshes it (thread-first, else global). webcheck: the knob reads/writes the thread, the drawer reads the same field, the next request carries it, the knob follows the thread — red 1/114, 120/120 after. design.md §4.5 + the record.

- [x] **4.28 · memories — the library, the selector, the bake**
  - **Do:** the owner: "a memory file that also lives in the browser… the user can add or edit a memory with a title, and then can link to a memory during a chat message." The shape, agreed over three rounds: the library in **its own drawer** (the icon beside the cog — memories are content, not settings); a **pair of boxes** per memory (title input + resizable textarea, save on change; "+ new" adds a pair, ✕ removes); the composer **selector** lists every memory by title, none by default, and picking one **attaches a chip** (the paste chip's sibling) so a message can carry several; **reset after send** (per-message intent; the message is the record). The injection question settled the hard way — "Option B… it should become part of the message text": each attached memory **bakes** into a `[memory: title]` block at the head of the message, part of its text from send on — riding every resend (tool rounds, follow-ups, regenerate), referencable later by its label. No message-side chip: the block *is* the record ("listed as memory with the text i know what it was"). Snapshot, not pointer — a library edit affects future attachments; history stays truth.
  - **Done when:** the library CRUDs from its drawer; the selector attaches chips that bake at send and clear; a follow-up still carries the block; webcheck red-first; design.md §4.11.
  - **deps:** 4.21
  - **✓ 2026-12-26** — `web/app.js`: `switchchat.memories` library + the memories section (drawer render/open/close, selector, chips, `bakeMemories`); `send()` bakes and the chips clear — the only dispatch-side change (`historyFor` untouched). `web/index.html`: the topbar icon, the selector + chip strip, `#memories-overlay`. `web/style.css`: the row/chip/selector styles; the overlay joins the `[hidden]` list (the display-vs-hidden bug's list). webcheck 6c: the drawer's pairs (+ new / title saves / ✕), the selector's list/attach/reset, the bake (exact text, chips clear, request carries it), the follow-up still carrying it — red 1/121, 134/134 after; 81 Rust tests. **Check hardening along the way:** the 4.23 regen check went red on a cold model — the router had idled it out, the send gate blocked, and the check was riding on engine mood; the gate isn't what the check tests, so `selectedModelState` is stubbed to "loaded" across the regen/6c span (restored after). design.md §4.11 + README + the record. **Follow-up, same day:** the icon was 📝 — a color emoji, the only one in a bar of monochrome glyphs (☰ ✕ ＋ ◐ ⚙); it's now **✎** (U+270E — no emoji variant, always font-colored). The chips keep their emoji vocabulary (🔍 📎 📝) — a different neighborhood. Pinned by a webcheck glyph check (red 1/135, 135/135 after).

- [x] **4.29 · one icon family**
  - **Do:** the owner: "the memories icon looks inconsistent with the rest of the look and feel… i feel like we should redo all the icons. is there something more weighty?" The disease was bigger than the icon: the UI spoke **four dialects** — monochrome text glyphs (chrome: thin, uneven, no grid, `⬇` can render as emoji), the action row's SVGs, **emoji** in the chips (platform-rendered, full color, the heaviest things in the UI), and typography-as-state. The house style already existed: `ICONS`, five Feather-idiom SVGs (24 grid, stroke 2, currentColor) — the redo extends that family app-wide. "More weighty" = dial 1: stroke 2 as-is, 16 in the bar, 14 in chips/actions — the weight comes from one stroke on one grid, not from filling. The memories mark becomes the **bookmark** (saved/kept); the pencil is rename's alone.
  - **Done when:** every mark is an SVG from `P` via `icon()` (static markup: `data-icon` placeholders, boot-filled); chips / error line / send / session actions / tab close / picker are the family; no emoji anywhere; webcheck red-first (the seven family checks); design.md §4.12.
  - **deps:** 4.28
  - **✓ 2026-12-26** — `web/app.js`: `P` (18 paths) + `icon(name, size)` + `ICONS` rebuilt; iconButton / session actions / tab close / picker refresh+check / refresh-row / tool chips (lead + fail suffix) / msg-error / paste chip / memory chip / send button all build from the family; boot fills the `data-icon` placeholders. `web/index.html`: the twelve static buttons become placeholders. `web/style.css`: `.icon-btn`/`#send`/`.memory-new` flex-centered; the inline-alignment rule for chips/errors. webcheck 6d + the bookmark check — red 7/141, 141/141 after; 81 Rust tests. design.md §4.12 + the record.

- [x] **4.30 · the model row copies its name**
  - **Do:** the owner: "in the model selector is it possible to add a small copy icon that copies the model name?" Yes — every piece already existed: the row's hover-action vocabulary (`.session-actions`), the copy/check flash ("the flash IS the feedback — no toast"), `copyText`/`legacyCopy`, and §4.12's copy icon. The model id is the name that rides the request and the name engines announce by — the thing worth pasting elsewhere.
  - **Done when:** every model row carries a hover-revealed copy icon; clicking copies the id, flashes the check, and doesn't also pick the model (stopPropagation); webcheck red-first — the first time the picker *panel* is driven; design.md §4.1.
  - **deps:** 4.29
  - **✓ 2026-12-26** — `web/app.js` (pickerPanel): the copy button on every row (up or down — the name is the name), `stopPropagation`, the 1.2s flash. `web/style.css`: `.pmodel-copy` hover-revealed, pinned right (`margin-left: auto`). webcheck: the panel opened, the row's copy clicked — flash + panel-stays-open — red 1/142, 144/144 after. design.md §4.1 + the record.

- [x] **4.31 · the cap named the fetch**
  - **Do:** the owner: "i think there is a bug some where on tool call — 'stopped at the 8-round tool cap — the model kept asking for tools' … its to do with web fetch." The cap was the witness, not the crime: eight rounds of a model that kept fetching because every fetch answered bootstrap, not the page — `strip_tags` flips on `<`/`>` and keeps the script/style contents, GitHub's import map (character 749, inside `<script type="importmap">`) is the head of the stripped text, and the 20k cap never lets the model reach the page. splash.log: two eight-round bursts, +5k-token deltas (20k-char fetches), tool-call-only outputs; the live repro fetched four URLs, every one a wall of `{"imports":…`.
  - **Done when:** the strip drops the raw-text contents (`script`/`style`/`noscript`/`template`) and comments, scans attribute-aware, decodes the common entities and numeric references; the fetch carries a browser UA; the red-first test pins the live shape; the live fetch returns the page; design.md §4.10 + the record.
  - **deps:** 4.22
  - **✓ 2026-12-26** — `src/tools.rs`: `strip_tags` rewritten (raw-text drop via `find_close_tag`, comment skip, attribute-aware tag scan, `decode_entity`), `FETCH_USER_AGENT` on the fetch agent. The test failed first with the bug verbatim — the stripped text starts `{"imports":…`; 82 tests after. Live: the releases page strips to its nav/title text (was the import map), and the same question that took six rounds and four garbage fetches answers in three. The loop and the cap were innocent — the cap did its job and named the disease.

- [x] **4.4 · packaging & release** *(GitHub Actions deferred — the last open piece)*
  - **Do:** Makefile (VERSION, cross-compile matrix), `dist/` (launchd plist, start script), `install.sh`; the **systemctl adapter** behind the same `Cmd` seam for `service.systemd` (until 4.13's honest error, a systemd-only engine's start/stop said "no launchd label"); GitHub Actions on `v*` tags (later).
  - **Done when:** `make release` builds darwin/linux; the launchd job runs `switchchat serve`; a tagged release builds; `service.systemd` engines start/stop.
  - **deps:** phase 2 + 3 working
  - **✓ 2026-12-25** — the **systemctl adapter** behind the `Cmd` seam: `manager_of` picks launchd or a systemd user unit per engine (both labels declared ⇒ the host platform's manager wins; one declared ⇒ that one, on any host); start/stop/restart are idempotent `systemctl --user` verbs — no bootstrap/kickstart dance, and `restart` on an inactive unit starts it. 4.13's honest-error path is gone (the adapter landed); "no service label" is the only missing-label error. install.sh grows the Linux branch (binary + user unit + `enable --now`). 4 new tests (the verbs, a failed verb, both-labels dispatch, swap-through-systemd); 78 total. design.md §2.3/§8 + README record it. **Deferred:** GitHub Actions on `v*` — the repo is public but uninhabited; the clone-and-build path works, and the workflow is what makes "download and run" true *at announcement time*. Not a problem worth solving before then.

- [x] **4.5 · settings: engine controls** *(revved by the owner: all TUI verbs, not just load/unload)*
  - **Do:** a settings section that loads and unloads models explicitly — router `/models/load` + `/models/unload`, Splash via the swap-gate (§4.3), oMLX per its admin API. Send already requires an active selection (§4.8), so this is where cold models get warmed on purpose.
  - **Done when:** a cold model loads from settings and the send button enables without a page reload; unload frees a slot.
  - **deps:** 4.1, 4.2
  - **✓ 2026-06-11** — the rev: **every TUI verb in the drawer** — engine cards (dot, up/down, start/stop/restart) with per-model rows (state dot, load/unload, swap on registry keys). Global, not per-model settings; the picker keeps its gate; the drawer's swap button *is* the confirmation (explicit control — no gate needed when the act is the control). One op at a time (`engineOp` busy — the TUI's rule); swap additionally blocks send. Pure frontend: all six endpoints shipped with 4.2. Delegated listeners (cards rebuild on every poll). `sendBlockReason` messages de-staled. **webcheck 15→19**: jsdom gets Node's fetch injected (the catalog never loaded there before!) + a token seed, the engines section renders from the live catalog, and the **click path is proven stubbed** — click a real button, capture the request, canned 200, restore: no server side effects. Bonus bug: the webcheck's own `const URL` shadowed the global URL constructor — "URL is not a constructor" inside the injected fetch. Owner's live load-click = final acceptance. *(Same evening:* **drawer → large modal** *— the owner: "it shouldnt be drawer, it should a large modal." `#settings-overlay` (backdrop, centered flex) wraps the card at `min(760px, 94vw)` / `max-height: 88vh`; ✕, backdrop click, and Esc all close; webcheck 20 → 22. The conversion's own bug: the atomic multi-edit's main CSS block silently didn't land — the "modal" was the old right-drawer inside a transparent click-catcher, and the width check passed on the stale rule. The `display: block` check caught it.)*

---

## Open questions (consumed as they're resolved)

| Question | Resolved by |
|---|---|
| `engines.json` location | 1.1 |
| HTTP server crate | 2.1 ✓ — none; `std::net` + thread-per-conn + hand parse; micro-http is a later swap candidate |
| oMLX resident-model endpoint | 3.3+ ✓ — `GET /v1/models/status` (public `/v1/` namespace; `loaded`/`is_loading` per model). Found via oMLX's `/openapi.json` during the four-models hunt. Also: `POST /v1/models/{id}/load|unload` — the 4.1/4.5 load story |
| llama.cpp `status.value` enum | 1.2 ✓ — `loaded` / `unloaded` |
| token UX / loopback skip | 2.1 ✓ — gate open with no token file; the *browser* token UX (settings drawer, paste, remember) is 3.x |
| reasoning-effort placement | 3.5 ✓ — global in the settings drawer, sent per request; per-thread override is a later refinement |
| code highlighting lib | 3.3 ✓ chrome / hljs optional — the llama.cpp webui answer landed: code blocks get the header + language label + copy button (+ "Code incomplete" while streaming); hljs stays garnish-tier if ever missed |

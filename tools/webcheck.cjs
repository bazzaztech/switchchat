// switchchat webcheck — UI regression check via jsdom (CJS; NODE_PATH points
// at the scratch jsdom install). Runs against a live `switchchat serve`:
//
//   node tools/webcheck.cjs [http://localhost:8083/]
//
// What it proves: the page loads, the CSS cascade agrees with the `hidden`
// attribute (the bug that shipped a permanent switch-popup: `#id { display:
// flex }` beats the UA `[hidden] { display: none }`), the gate opens and
// Cancel dismisses it for real, the drawer opens/closes, sessions render.
//
// Dev tool, not a product dependency: jsdom lives in ~/.cache, the repo
// stays node_modules-free. Paired with tools/webcheck.sh.

const { JSDOM } = require("jsdom");
const fs = require("fs");
const path = require("path");

const TARGET = process.argv[2] || "http://localhost:8083/";

async function main() {
  const dom = await JSDOM.fromURL(TARGET, {
    runScripts: "dangerously",
    resources: "usable",
    pretendToBeVisual: true,
    beforeParse(window) {
      // Native popups are banned (AGENTS.md: no prompt/confirm/alert —
      // every question is an inline dialog). The stubs are *traps*: any
      // native call that fires is recorded and fails the run's last check.
      // (They also keep a stray one from blocking jsdom.)
      window.__popups = [];
      window.prompt = () => {
        window.__popups.push("prompt");
        return "";
      };
      window.confirm = () => {
        window.__popups.push("confirm");
        return true;
      };
      window.alert = () => {
        window.__popups.push("alert");
      };
      // jsdom's crypto may lack randomUUID depending on version.
      if (window.crypto && !window.crypto.randomUUID) {
        window.crypto.randomUUID = () =>
          "test-" + Math.random().toString(36).slice(2);
      }
      // jsdom has no fetch — the page's catalog needs one. Node's does;
      // resolve the page's relative URLs against the target.
      window.fetch = (u, o) => {
        try {
          return fetch(new URL(u, TARGET), o).catch((e) => {
            window.__fetchErr = String((e && e.message) || e);
            throw e;
          });
        } catch (e) {
          window.__fetchErr = String((e && e.message) || e);
          throw e;
        }
      };
      // Seed the real token so /api/engines answers 200, not 401 — the
      // engines section renders from the live catalog.
      try {
        const tok = fs.readFileSync(
          path.join(process.env.HOME, ".config/switchchat/token"),
          "utf8",
        ).trim();
        if (tok) {
          window.localStorage.setItem(
            "switchchat.settings",
            JSON.stringify({ token: tok }),
          );
        }
      } catch {
        /* no token file — gate open, fine */
      }
    },
  });

  // Wait for load + the async catalog tail (fetch fails or 401s; both fine).
  await new Promise((resolve) => {
    if (dom.window.document.readyState === "complete") return resolve();
    dom.window.addEventListener("load", resolve);
  });
  await new Promise((r) => setTimeout(r, 600));

  const w = dom.window;
  const d = w.document;
  const cs = (id) => {
    const el = d.getElementById(id);
    return el ? w.getComputedStyle(el).display : "(missing)";
  };

  const checks = [];
  const check = (name, pass, detail) =>
    checks.push({ name, pass: !!pass, detail: detail || "" });

  // 1. The [hidden]-vs-display bug: hidden elements must compute to none.
  check("gate overlay hidden on load", cs("gate-overlay") === "none", cs("gate-overlay"));
  check("settings modal hidden on load", cs("settings-overlay") === "none", cs("settings-overlay"));
  check("switch-status hidden on load", cs("switch-status") === "none", cs("switch-status"));

  // 2. The gate opens — and Cancel dismisses it *for real* (computed style,
  //    not just the attribute).
  w.eval(
    `gatePending = { engine: "SPLASH", model: "Muse-Glimmer", key: "muse", down: false }; openGate();`,
  );
  check("gate shows when opened", cs("gate-overlay") === "flex", cs("gate-overlay"));
  check(
    "gate title names the engine",
    d.getElementById("gate-title").textContent.includes("SPLASH"),
    d.getElementById("gate-title").textContent,
  );
  d.getElementById("gate-cancel").click();
  check("cancel dismisses the gate", cs("gate-overlay") === "none", cs("gate-overlay"));

  // 3. Down-engine wording ("Start SPLASH with X?").
  w.eval(
    `gatePending = { engine: "SPLASH", model: "Inkling", key: "inkling", down: true }; openGate();`,
  );
  check(
    "down-engine wording",
    d.getElementById("gate-title").textContent.startsWith("Start SPLASH"),
    d.getElementById("gate-title").textContent,
  );
  d.getElementById("gate-cancel").click();

  // 4. The settings modal opens and closes.
  d.getElementById("gear").click();
  check("modal opens", cs("settings-overlay") === "flex", cs("settings-overlay"));
  check("drawer fields load", d.getElementById("set-token") !== null);
  // NB: cs() returns .display — read the style object directly for width.
  const drawerStyle = w.getComputedStyle(d.getElementById("drawer"));
  check(
    "modal is large enough for model rows",
    parseInt(drawerStyle.width, 10) >= 480,
    drawerStyle.width,
  );
  d.getElementById("drawer-close").click();
  check("modal closes", cs("settings-overlay") === "none", cs("settings-overlay"));

  // 4b. The engines section (4.5): the live catalog renders control cards.
  if (w.__fetchErr) console.log("  (injected fetch errored:", w.__fetchErr + ")");
  d.getElementById("gear").click();
  const se = d.getElementById("set-engines");
  check(
    "engines section renders control cards",
    se.querySelector("[data-op]") !== null,
    se.textContent.slice(0, 80),
  );
  check(
    "catalog engines are named",
    /llama/i.test(se.textContent),
    se.textContent.slice(0, 80),
  );

  // 4c. The click path, stubbed: click a real control button, capture the
  // request, restore. POSTs get a canned 200 so nothing on the server
  // moves; GETs pass through to the real fetch.
  const realFetch = w.fetch;
  w.__lastOp = null;
  w.fetch = (u, o) => {
    if (o && o.method === "POST") {
      w.__lastOp = { url: String(u), body: o.body };
      return Promise.resolve({
        ok: true,
        status: 200,
        json: () => Promise.resolve({ ok: true, elapsed_s: 1 }),
      });
    }
    return realFetch(u, o);
  };
  const btn = se.querySelector("[data-op]");
  const opName = btn ? btn.dataset.op : null;
  btn.click();
  await new Promise((r) => setTimeout(r, 150));
  check(
    "click drives the op endpoint",
    w.__lastOp && w.__lastOp.url.endsWith("/" + opName),
    (w.__lastOp && w.__lastOp.url) || "no request",
  );
  check(
    "op body is json",
    (() => {
      try {
        JSON.parse(w.__lastOp.body);
        return true;
      } catch {
        return false;
      }
    })(),
  );
  check(
    "status bar counts the op",
    !d.getElementById("switch-status").hidden,
  );
  // Restore and let the catalog recover.
  w.fetch = realFetch;
  w.eval("fetchCatalog(false)");
  await new Promise((r) => setTimeout(r, 400));
  check(
    "catalog recovered after the op",
    d.querySelector("#set-engines [data-op]") !== null,
  );
  d.getElementById("drawer-close").click();

  // 4d. Modal behavior: backdrop click and Esc close.
  d.getElementById("gear").click();
  d.getElementById("settings-overlay").dispatchEvent(
    new w.MouseEvent("click", { bubbles: true }),
  );
  check(
    "backdrop click closes",
    cs("settings-overlay") === "none",
    cs("settings-overlay"),
  );
  d.getElementById("gear").click();
  d.dispatchEvent(new w.KeyboardEvent("keydown", { key: "Escape" }));
  check("Esc closes", cs("settings-overlay") === "none", cs("settings-overlay"));

  // 4e. Tool routing (§4.10): the tools section configures the builtin
  // (SearXNG url, fetch cap — machine-level, rides on the tool endpoints);
  // each engine card lists what the resolver offers *now*, and Override
  // commits the routing map. Live server: the engines expose fetch_fetch
  // (llama.cpp's plane, borrowed via siblings where applicable).
  d.getElementById("gear").click();
  d.getElementById("set-search-url").value = "http://sxg.test:8080";
  d.getElementById("set-search-url").dispatchEvent(
    new w.Event("change", { bubbles: true }),
  );
  check(
    "searxng url persists to settings",
    w.eval("state.settings.searxng_url") === "http://sxg.test:8080",
    String(w.eval("state.settings.searxng_url")),
  );
  // The cards fill asynchronously (fetchTools per engine).
  await new Promise((r) => setTimeout(r, 400));
  const toolRow = d.querySelector(".engine-tools .tool-row");
  check(
    "engine cards list the engine's tools",
    !!toolRow,
    d.querySelector(".engine-tools")?.innerHTML.slice(0, 120) || "(none)",
  );
  // The floor (§4.10): search was armed a moment ago, so web_search joins
  // the plane's list — an engine that exposes no search still offers one.
  check(
    "the armed search joins the list",
    [...d.querySelectorAll(".engine-tools .t-name")].some(
      (n) => n.textContent === "web_search",
    ),
    [...d.querySelectorAll(".engine-tools .t-name")].map((n) => n.textContent).join(","),
  );
  // The builtin row carries the dropdown — "engine" is the per-engine off
  // switch: the engine does web_search here, and where it has no search,
  // the tool leaves the list.
  const eng2 = toolRow?.closest(".engine-tools")?.dataset.tools || "LLAMA.CPP";
  const wsRow = [...d.querySelectorAll(".engine-tools .tool-row")].find(
    (r) => r.querySelector(".t-name")?.textContent === "web_search",
  );
  check(
    "the armed search row is a control, not a badge",
    !!wsRow?.querySelector(".t-kind"),
  );
  // The options come from the tool's schema, not its name: the fetch tool
  // offers fetch (it has a `url` parameter), never search.
  const fetchRow = [...d.querySelectorAll(".engine-tools .tool-row")].find(
    (r) => r.querySelector(".t-name")?.textContent === "fetch_fetch",
  );
  const fetchKinds = fetchRow
    ? [...fetchRow.querySelectorAll("option")].map((o) => o.value)
    : [];
  check(
    "the fetch row offers fetch, not search",
    fetchKinds.includes("fetch") && !fetchKinds.includes("search"),
    fetchKinds.join(","),
  );
  // The borrowed card names its source: SPLASH/OMLX tools belong to
  // llama.cpp's plane, so their label says so.
  check(
    "the borrowed card names its source",
    [...d.querySelectorAll(".engine-tools-label")].some((n) =>
      /from\s+\S/.test(n.textContent),
    ),
    [...d.querySelectorAll(".engine-tools-label")].map((n) => n.textContent).join(" | "),
  );
  if (wsRow) {
    const wsSel = wsRow.querySelector(".t-kind");
    wsSel.value = "engine";
    wsSel.dispatchEvent(new w.Event("change", { bubbles: true }));
    const after = await w.eval(`fetchTools(${JSON.stringify(eng2)})`);
    check(
      "the engine option suppresses the armed search",
      !after.tools.some((t) => t.function.name === "web_search"),
      after.tools.map((t) => t.function.name).join(","),
    );
    // Restore for the sections that follow.
    wsSel.value = "search";
    wsSel.dispatchEvent(new w.Event("change", { bubbles: true }));
    await w.eval(`fetchTools(${JSON.stringify(eng2)})`);
  }
  if (toolRow) {
    // Select-and-save — the dropdown is the control, like every other
    // field in the drawer. The map is per-engine: the first card is the
    // first catalog engine.
    const eng = toolRow.closest(".engine-tools").dataset.tools;
    const sel = toolRow.querySelector(".t-kind");
    sel.value = "fetch";
    sel.dispatchEvent(new w.Event("change", { bubbles: true }));
    check(
      "the select routes the tool for its engine",
      w.eval(`(state.settings.tool_overrides["${eng}"] || {}).fetch_fetch`) ===
        "fetch",
      JSON.stringify(w.eval("state.settings.tool_overrides || {}")),
    );
    // "engine" clears: the dropdown's default option removes the entry.
    sel.value = "";
    sel.dispatchEvent(new w.Event("change", { bubbles: true }));
    check(
      "the engine option clears the routing",
      !w.eval(`(state.settings.tool_overrides["${eng}"] || {}).fetch_fetch`),
      JSON.stringify(w.eval("state.settings.tool_overrides || {}")),
    );
  }
  // Leave the settings clean for the sections that follow.
  d.getElementById("set-search-url").value = "";
  d.getElementById("set-search-url").dispatchEvent(
    new w.Event("change", { bubbles: true }),
  );
  d.getElementById("drawer-close").click();

  // 5. Sessions still work (regression floor).
  w.eval(`newSession()`);
  check("session renders in the sidebar", d.querySelectorAll(".session").length === 1);
  check("composer present", d.getElementById("input") !== null);
  check("picker button present", d.querySelector(".picker-btn") !== null);
  check(
    "favicon link present",
    !!d.querySelector('link[rel="icon"][href$="favicon.svg"]'),
  );
  const favRes = await w.fetch("/favicon.svg");
  check(
    "favicon served as svg",
    favRes.ok && (favRes.headers.get("content-type") || "").includes("image/svg+xml"),
    favRes.status + " " + (favRes.headers.get("content-type") || ""),
  );

  // 5b. Message actions: copy/edit/delete/regen, no "you" label, wider
  // column. Seed one exchange; check the rendered matrix, the pure edit
  // form (open + cancel — no dispatch), and the turn-scoped delete.
  w.eval(`(function () {
    const t = state.threads[0];
    t.messages.push(
      { role: "user", content: "hello there", ts: 1 },
      { role: "assistant", content: "hi", ts: 2, engine: "LLAMA.CPP", model: "X" },
    );
    render();
  })()`);
  const userMsg = d.querySelector(".msg-user");
  const asstMsg = d.querySelector(".msg-assistant");
  check("user message renders", !!userMsg);
  check("no 'you' label", !userMsg.textContent.includes("you"), userMsg.textContent.slice(0, 40));
  const acts = (el) =>
    [...el.querySelectorAll(".msg-act")].map((b) => b.dataset.act).join(",");
  check(
    "user actions: copy, edit, delete",
    acts(userMsg) === "copy,edit,delete",
    acts(userMsg),
  );
  check(
    "assistant actions: copy, delete, regen",
    acts(asstMsg) === "copy,delete,regen",
    acts(asstMsg),
  );
  const msgStyle = w.getComputedStyle(userMsg);
  check(
    "chat column is wide",
    parseInt(msgStyle.maxWidth, 10) >= 1000,
    msgStyle.maxWidth,
  );
  userMsg.querySelector('[data-act="edit"]').click();
  check("edit opens the form", d.querySelector(".edit-input") !== null);
  d.querySelector(".edit-cancel").click();
  check("cancel restores the message", d.querySelector(".edit-input") === null);
  // The copy flash: the icon swaps to a check, then back.
  const copyBtn = userMsg.querySelector('[data-act="copy"]');
  const copyBefore = copyBtn.innerHTML;
  copyBtn.click();
  check(
    "copy flashes a check icon",
    copyBtn.innerHTML !== copyBefore && copyBtn.innerHTML.includes("M20 6"),
  );

  // 5c. Code-block chrome + the paste chip + the turn-scoped delete.
  // (The seed pushes from this side — an eval'd template literal would
  // eat the content's newlines before the inner string ever sees them.)
  const codeThread = w.eval("state.threads[0]");
  codeThread.messages.push({
    role: "assistant",
    ts: 3,
    engine: "LLAMA.CPP",
    model: "X",
    content: "before\n\n```python\nprint('hi')\n```\n",
  });
  w.eval("render()");
  const codeBlock = d.querySelector(".code-block");
  check("code block gets chrome", !!codeBlock);
  check(
    "language label",
    codeBlock && codeBlock.querySelector(".code-lang").textContent === "python",
    codeBlock ? codeBlock.querySelector(".code-lang").textContent : "none",
  );
  const codeCopy = codeBlock && codeBlock.querySelector(".code-copy");
  check("code copy button", !!codeCopy);
  if (codeCopy) {
    const cbBefore = codeCopy.innerHTML;
    codeCopy.click();
    check(
      "code copy flashes a check",
      codeCopy.innerHTML !== cbBefore && codeCopy.innerHTML.includes("M20 6"),
    );
  }
  // The paste chip: seed a long value and run the updater (jsdom can't
  // fire a real paste — the handler's rAF path needs a clipboard event).
  d.getElementById("input").value = "x".repeat(700);
  w.eval("pasteCollapsed = true; updatePasteChip()");
  const chip = d.getElementById("paste-chip");
  check("paste chip appears", !!chip);
  check(
    "chip collapses the input",
    d.getElementById("input").classList.contains("pasted"),
  );
  chip.querySelector('[data-act="expand"]').click();
  check(
    "expand restores the input",
    !d.getElementById("input").classList.contains("pasted"),
  );
  d.getElementById("input").value = "";
  w.eval("updatePasteChip()");
  check("chip clears below threshold", d.getElementById("paste-chip") === null);
  // The box grows with a fresh paste (owner: multi-line pastes landed as
  // one line — the chip collapsed on paste automatically). jsdom has no
  // layout: scrollHeight is mocked as lines × 19px, and the paste is a real
  // event through the window.clipboardData fallback (jsdom lacks a
  // ClipboardEvent constructor). A manual collapse first, then a fresh
  // paste over it — the paste must win and re-expand.
  const $inp = d.getElementById("input");
  Object.defineProperty($inp, "scrollHeight", {
    configurable: true,
    get() {
      return this.value.split("\n").length * 19 + 12;
    },
  });
  const pasted10 = Array(10).fill("z".repeat(70)).join("\n"); // 709 chars, 10 lines
  w.eval(
    `pasteCollapsed = true; document.getElementById("input").value = ${JSON.stringify(pasted10)}; updatePasteChip()`,
  );
  check("manual collapse still collapses", $inp.classList.contains("pasted"));
  w.clipboardData = { getData: () => pasted10 };
  $inp.dispatchEvent(new w.Event("paste", { bubbles: true }));
  await new Promise((r) => setTimeout(r, 80)); // the handler's rAF
  check("a fresh paste re-expands the box", !$inp.classList.contains("pasted"));
  check(
    "the box grows with the paste",
    parseInt($inp.style.height, 10) > 34,
    $inp.style.height,
  );
  check(
    "chip counts the paste",
    (d.getElementById("paste-chip")?.textContent || "").includes("709"),
    d.getElementById("paste-chip")?.textContent || "(none)",
  );
  d.getElementById("input").value = "";
  w.eval("updatePasteChip()");
  // Delete: turn-scoped — the user message heads the turn, so the whole
  // turn goes (the code message rides with it). Nothing is orphaned.
  w.eval(`msgAction(state.threads[0].messages[0], 0, "delete")`);
  check(
    "user delete clears the whole turn",
    d.querySelectorAll(".msg").length === 0,
    String(d.querySelectorAll(".msg").length),
  );
  // Turn-scoped delete with a tool round: one answer is user + a1(tool_calls)
  // + tool + a2. Deleting a2 takes the whole answer group (no orphaned
  // chips left); deleting the question takes the whole turn. The old
  // pair-splice left the tool results and the final answer behind.
  w.eval(`(() => {
    const t = state.threads[0];
    const asst = (content, toolCalls) => ({
      role: "assistant", content, reasoning: "", thinkingOpen: false,
      thinkingTouched: false, engine: "E", model: "M", ts: 1, timings: null,
      toolCalls: toolCalls || [],
      finishReason: toolCalls ? "tool_calls" : "stop", usage: null,
    });
    t.messages.push(
      { role: "user", content: "q", ts: 1 },
      asst("", [{ id: "c1", name: "fetch", arguments: "{}" }]),
      { role: "tool", tool_call_id: "c1", name: "fetch", content: "result", ts: 2 },
      asst("answer"),
    );
    render();
  })()`);
  const turnBefore = w.eval("state.threads[0].messages.length");
  check("tool round renders as one turn", w.eval("document.querySelectorAll('.msg').length") === 3, String(w.eval("document.querySelectorAll('.msg').length")));
  w.eval(`(() => { const ms = state.threads[0].messages; msgAction(ms[ms.length-1], ms.length-1, "delete"); })()`);
  const afterAsst = w.eval("state.threads[0].messages.length");
  check(
    "assistant delete takes the whole answer group",
    afterAsst === turnBefore - 3,
    `${turnBefore} → ${afterAsst}`,
  );
  check(
    "no orphaned tool chip survives",
    w.eval("document.querySelectorAll('.tool-chip').length") === 0,
    String(w.eval("document.querySelectorAll('.tool-chip').length")),
  );
  w.eval(`(() => { const ms = state.threads[0].messages; msgAction(ms[ms.length-1], ms.length-1, "delete"); })()`);
  const afterUser = w.eval("state.threads[0].messages.length");
  check(
    "user delete takes the whole tool turn",
    afterUser === turnBefore - 4,
    `${turnBefore} → ${afterUser}`,
  );
  // Delete on a NON-final message of a tool turn — the tool-calling
  // assistant. The backward-only splice removed just that message and left
  // the tool result and a headless final answer behind (an orphaned
  // role:"tool" poisons the next request's history); the splice now extends
  // in both directions, so any delete in a turn removes the same turn.
  w.eval(`(() => {
    const t = state.threads[0];
    const asst = (content, toolCalls) => ({
      role: "assistant", content, reasoning: "", thinkingOpen: false,
      thinkingTouched: false, engine: "E", model: "M", ts: 1, timings: null,
      toolCalls: toolCalls || [],
      finishReason: toolCalls ? "tool_calls" : "stop", usage: null,
    });
    t.messages.push(
      { role: "user", content: "q2", ts: 1 },
      asst("", [{ id: "c1", name: "fetch", arguments: "{}" }]),
      { role: "tool", tool_call_id: "c1", name: "fetch", content: "result", ts: 2 },
      asst("answer"),
    );
    render();
  })()`);
  const midBefore = w.eval("state.threads[0].messages.length");
  w.eval(`(() => { const ms = state.threads[0].messages; msgAction(ms[ms.length-3], ms.length-3, "delete"); })()`);
  const afterMid = w.eval("state.threads[0].messages.length");
  check(
    "assistant delete mid-turn takes the whole turn",
    afterMid === midBefore - 3,
    `${midBefore} → ${afterMid}`,
  );
  check(
    "mid-turn delete orphans no tool result",
    w.eval("state.threads[0].messages.some((m) => m.role === 'tool')") === false,
  );
  // Clean up: the question survives the answer-group delete — take the turn.
  w.eval(`(() => { const ms = state.threads[0].messages; msgAction(ms[0], 0, "delete"); })()`);
  // Stop mid-thought: the reply has reasoning and an empty body (an abort
  // throws past the truncation note). The action row belongs to the
  // *message*, not to a fragment — a thought-only reply still gets the full
  // row, and copy hands back the whole response, not an empty string.
  w.eval(`(() => {
    const t = state.threads[0];
    t.messages.push(
      { role: "user", content: "deep question", ts: 1 },
      { role: "assistant", content: "", reasoning: "hmm, let me think…", thinkingOpen: false, thinkingTouched: false, engine: "E", model: "M", ts: 2, timings: null, toolCalls: [], finishReason: null, usage: null },
    );
    render();
  })()`);
  const thinkMsg = d.querySelector(".msg-assistant");
  check(
    "stopped-mid-thought gets the full action row",
    !!thinkMsg && acts(thinkMsg) === "copy,delete,regen",
    thinkMsg ? acts(thinkMsg) || "(no actions)" : "(no message)",
  );
  const full = w.eval(
    `typeof fullResponse === "function" ? fullResponse({ reasoning: "a", content: "b" }) : null`,
  );
  check("copy takes thought + answer as one text", full === "a\n\nb", String(full));
  const fullThink = w.eval(
    `typeof fullResponse === "function" ? fullResponse(state.threads[0].messages[1]) : null`,
  );
  check("thought-only reply copies its thought", fullThink === "hmm, let me think…", String(fullThink));

  // 5d. Streaming scroll — pinned follow, scrolled-up hold, body anchor.
  // jsdom has no layout, so scroll metrics are defined on #messages; the
  // bugs these catch: renderStream set programmaticScroll on *every*
  // frame (swallowing the next user scroll event, so the next token
  // yanked the reader back to the bottom). The body re-renders as
  // markdown per frame: the container node survives every delta (only its
  // children are replaced), and native scroll anchoring is opted out
  // (.msg-body overflow-anchor: none) so the swap can't fight the pin logic.
  w.eval(`(function () {
    const el = document.getElementById("messages");
    const m = window.__metrics = { scrollHeight: 1000, clientHeight: 400, scrollTop: 600 };
    Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => m.scrollHeight });
    Object.defineProperty(el, "clientHeight", { configurable: true, get: () => m.clientHeight });
    Object.defineProperty(el, "scrollTop", { configurable: true, get: () => m.scrollTop, set: (v) => { m.scrollTop = v; } });
    const t = state.threads[0];
    const reply = { role: "assistant", content: "first line", reasoning: "", thinkingOpen: false, thinkingTouched: true, engine: "LLAMA.CPP", model: "X", ts: 1, timings: null, toolCalls: [] };
    t.messages.push(reply);
    streamMsg = reply; streamThread = t; streamNode = null; streamBodyNode = null; bodyPrev = null;
    render();
    window.__reply = reply;
  })()`);
  w.eval(`__metrics.scrollHeight = 1200; __metrics.scrollTop = 700; stickToBottom = true; programmaticScroll = false; __reply.content = "first line\\nsecond line"; renderStream();`);
  check("stream follows when pinned", w.eval("__metrics.scrollTop") === 1200, String(w.eval("__metrics.scrollTop")));
  const bodyNode = w.eval("streamBodyNode");
  w.eval(`__reply.content += "\\nthird line"; renderStream();`);
  check(
    "stream body node survives a delta",
    w.eval("streamBodyNode") === bodyNode && bodyNode.textContent.includes("third line"),
    "body node replaced",
  );
  // The wall of text is gone: markdown renders live while the stream is in
  // flight — headings, bold, and a code fence (an unclosed fence would be
  // an open code block) — and the code-copy button is wired on the
  // streaming node, not just the static path.
  const mdContent = "## Title\n\n**bold** text\n\n```python\nprint(1)\n```";
  w.eval(`__reply.content = ${JSON.stringify(mdContent)}; renderStream();`);
  check(
    "markdown renders mid-stream",
    w.eval(
      `!!(streamBodyNode.querySelector("h2") && streamBodyNode.querySelector("strong") && streamBodyNode.querySelector(".code-block code"))`,
    ),
  );
  const streamCopyBtn = w.eval(`streamBodyNode.querySelector(".code-copy")`);
  check("streaming code block has a copy button", !!streamCopyBtn);
  if (streamCopyBtn) {
    const before = streamCopyBtn.innerHTML;
    streamCopyBtn.click();
    check(
      "streaming code copy flashes a check",
      streamCopyBtn.innerHTML !== before && streamCopyBtn.innerHTML.includes("M20 6"),
    );
  }
  w.eval(`__metrics.scrollHeight = 2000; __metrics.scrollTop = 1000; stickToBottom = true; programmaticScroll = false; __reply.content += "\\nfourth line"; renderStream();`);
  check("stream does not yank when scrolled up", w.eval("__metrics.scrollTop") === 1000, String(w.eval("__metrics.scrollTop")));
  w.eval(`stickToBottom = false; programmaticScroll = false; __reply.content += "\\nfifth line"; renderStream();`);
  check("no programmaticScroll flag when not scrolling", w.eval("programmaticScroll") === false, String(w.eval("programmaticScroll")));

  // 6. Stream integrity + usage (§4.6). The SSE half is pure inspection,
  // so canned events go straight through: finish_reason and usage must be
  // captured, the stats line must render `ctx`, and truncationNote must
  // name both silent-stop cases (no [DONE] / max_tokens) and spare a clean
  // reply. This is the regression check for "the chat just stops."
  const sse = w.eval(`(() => {
    const mk = (over) => Object.assign({
      role: "assistant", content: "", reasoning: "", thinkingOpen: false,
      thinkingTouched: false, engine: "E", model: "M", ts: 1, timings: null,
      toolCalls: [], finishReason: null, usage: null,
    }, over);
    const ev = (o) => "data: " + JSON.stringify(o);
    const r = mk({});
    let sawDone = false;
    sawDone ||= handleSSEEvent(ev({ choices: [{ index: 0, delta: { content: "hi" }, finish_reason: null }] }), r);
    sawDone ||= handleSSEEvent(ev({ choices: [], usage: { prompt_tokens: 4213, completion_tokens: 318 } }), r);
    sawDone ||= handleSSEEvent(ev({ choices: [{ index: 0, delta: {}, finish_reason: "stop" }] }), r);
    sawDone ||= handleSSEEvent("data: [DONE]", r);
    const clean = {
      content: r.content, finish: r.finishReason,
      usage: r.usage && r.usage.prompt_tokens,
      stats: statsLine(r),
      note: truncationNote(r, sawDone),
    };
    const cut = mk({ content: "half a thought" });
    const early = truncationNote(cut, false);
    const capped = truncationNote(mk({ content: "x", finishReason: "length" }), true);
    const aborted = truncationNote(mk({ content: "", error: "x" }), false);
    return { clean, early, capped, aborted };
  })()`);
  check("SSE capture: content", sse.clean.content === "hi", sse.clean.content);
  check("SSE capture: finish_reason", sse.clean.finish === "stop", String(sse.clean.finish));
  check("SSE capture: usage chunk", sse.clean.usage === 4213, String(sse.clean.usage));
  check("stats line shows ctx in+out", /ctx 4\.2k\+318/.test(sse.clean.stats), sse.clean.stats);
  check("clean reply gets no note", sse.clean.note === null, String(sse.clean.note));
  check("cut stream is named", /ended early/.test(sse.early || ""), String(sse.early));
  check("max_tokens stop is named", /max_tokens/.test(sse.capped || ""), String(sse.capped));
  check("empty/error reply gets no note", sse.aborted === null, String(sse.aborted));

  // 7. The inline dialog — no native popups (AGENTS convention). Rename,
  // delete-confirm and the token ask are modals: inspectable, themed,
  // Esc/Enter-aware — and the popup traps above stay empty.
  check("dialog hidden on load", cs("dialog-overlay") === "none", cs("dialog-overlay"));
  w.eval(`renameSession(state.threads[0].id)`);
  await new Promise((r) => setTimeout(r, 80));
  check("rename opens the inline dialog", cs("dialog-overlay") === "flex", cs("dialog-overlay"));
  const dlgInput = d.querySelector(".dialog-input");
  check(
    "rename pre-fills the title",
    !!dlgInput && dlgInput.value.length > 0,
    dlgInput ? dlgInput.value : "(no input)",
  );
  if (dlgInput) dlgInput.value = "renamed by modal";
  d.getElementById("dialog-ok")?.click();
  await new Promise((r) => setTimeout(r, 60));
  check(
    "ok renames the session",
    w.eval(`state.threads[0].title`) === "renamed by modal",
    String(w.eval(`state.threads[0].title`)),
  );
  check("dialog closes after ok", cs("dialog-overlay") === "none", cs("dialog-overlay"));
  w.eval(`deleteSession(state.threads[0].id)`);
  await new Promise((r) => setTimeout(r, 80));
  check("delete raises the confirm dialog", cs("dialog-overlay") === "flex", cs("dialog-overlay"));
  check(
    "confirm dialog names the chat",
    (d.getElementById("dialog-body")?.textContent || "").includes("renamed by modal"),
    (d.getElementById("dialog-body")?.textContent || "(missing)").slice(0, 60),
  );
  d.getElementById("dialog-cancel")?.click();
  await new Promise((r) => setTimeout(r, 60));
  check(
    "cancel keeps the chat",
    w.eval(`state.threads.length`) >= 1 && cs("dialog-overlay") === "none",
  );
  w.eval(
    `(typeof askToken === "function" ? askToken() : Promise.resolve("missing")).then((v) => { window.__tok = v; })`,
  );
  await new Promise((r) => setTimeout(r, 80));
  check(
    "token dialog is a password input",
    (d.querySelector(".dialog-input") || {}).type === "password",
    String((d.querySelector(".dialog-input") || {}).type),
  );
  d.getElementById("dialog-cancel")?.click();
  await new Promise((r) => setTimeout(r, 60));
  check("token cancel resolves null", w.__tok === null, String(w.__tok));
  check("no native popup ever fired", (w.__popups || []).length === 0, (w.__popups || []).join(","));

  // Report.
  let failed = 0;
  for (const c of checks) {
    if (!c.pass) failed++;
    console.log(
      `${c.pass ? "✓" : "✗"} ${c.name}${c.pass ? "" : `  [got: ${c.detail}]`}`,
    );
  }
  console.log(
    failed === 0
      ? `\nwebcheck: all ${checks.length} pass`
      : `\nwebcheck: ${failed}/${checks.length} FAILED`,
  );
  dom.window.close();
  process.exit(failed === 0 ? 0 : 1);
}

main().catch((e) => {
  console.error("webcheck crashed:", e);
  process.exit(2);
});
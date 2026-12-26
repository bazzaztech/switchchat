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

  // 4e. Tools (§4.10): two actors — the engine's plane, or switchchat.
  // The tools section configures switchchat's side (SearXNG url, fetch
  // cap — machine-level, rides on the tool endpoints); each engine card's
  // capability rows carry the per-engine decision (search/fetch →
  // engine|switchchat). Live server: LLAMA.CPP's plane exposes
  // fetch_fetch (a url-param tool = the fetch capability).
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
  const firstBox = d.querySelector(".engine-tools");
  const eng = firstBox?.dataset.tools || "LLAMA.CPP";
  const rowOf = (cap) =>
    [...firstBox.querySelectorAll(".tool-row")].find((r) =>
      r.querySelector(`.t-kind[data-cap="${cap}"]`),
    );
  const searchRow = rowOf("search");
  const fetchRow = rowOf("fetch");
  const optsOf = (row) =>
    row
      ? [...row.querySelectorAll("option")].map((o) => [o.value, o.disabled])
      : [];
  check(
    "the capability rows are controls",
    !!searchRow && !!fetchRow,
    firstBox?.innerHTML.slice(0, 120) || "(none)",
  );
  // Armed: the search row's switchchat option is live; with no plane
  // search behind it, the decision defaults to switchchat's.
  check(
    "the armed search row offers switchchat",
    optsOf(searchRow).some(([v, dis]) => v === "switchchat" && !dis),
    JSON.stringify(optsOf(searchRow)),
  );
  // The fetch row offers fetch, live: the engine's own url-param tool
  // (fetch_fetch) when the first engine exposes one, switchchat's builtin
  // otherwise — engines differ (llama.cpp ships its own, splash/omlx don't).
  let engFetch = false;
  try {
    const tok = w.eval("state.settings.token") || "";
    const tr = await w.fetch(`/api/engines/${encodeURIComponent(eng)}/tools`, {
      headers: tok ? { Authorization: "Bearer " + tok } : {},
    });
    engFetch = (await tr.json()).source === "engine";
  } catch {
    /* engine unreachable — expect the builtin */
  }
  const wantFetchOpt = engFetch ? "engine" : "switchchat";
  check(
    `the fetch row offers ${wantFetchOpt}'s fetch (live: ${eng})`,
    optsOf(fetchRow).some(([v, dis]) => v === wantFetchOpt && !dis),
    JSON.stringify(optsOf(fetchRow)),
  );
  // Every card has a fetch row — switchchat supplies fetch unconditionally,
  // so the row never depends on the engine.
  check(
    "every card has a fetch row",
    [...d.querySelectorAll(".engine-tools")].every((box) =>
      box.querySelector('.t-kind[data-cap="fetch"]'),
    ),
    [...d.querySelectorAll(".engine-tools")]
      .map((b) => b.dataset.tools)
      .join(","),
  );
  // Two actors, one list per engine — no borrowed-source labels.
  check(
    "no borrowed labels",
    ![...d.querySelectorAll(".engine-tools-label")].some((n) =>
      /from\s+\S/.test(n.textContent),
    ),
    [...d.querySelectorAll(".engine-tools-label")]
      .map((n) => n.textContent)
      .join(" | "),
  );
  // The decision shapes the list and saves per engine.
  const fetchSel = fetchRow?.querySelector(".t-kind");
  if (fetchSel) {
    fetchSel.value = "switchchat";
    fetchSel.dispatchEvent(new w.Event("change", { bubbles: true }));
    check(
      "the decision saves per engine",
      w.eval(`(state.settings.tool_overrides["${eng}"] || {}).fetch`) ===
        "switchchat",
      JSON.stringify(w.eval("state.settings.tool_overrides || {}")),
    );
    const after = await w.eval(`fetchTools(${JSON.stringify(eng)})`);
    check(
      "the decision shapes the list",
      after.tools.some((t) => t.function.name === "web_fetch") &&
        !after.tools.some((t) => t.function.name === "fetch_fetch"),
      after.tools.map((t) => t.function.name).join(","),
    );
    // The row renders from the capabilities, never the resolved list —
    // it survives the decision emptying the engine's side (the old
    // one-way door).
    await w.eval(`fillEngineTools(${JSON.stringify(eng)})`);
    check(
      "the fetch row survives the decision",
      !!rowOf("fetch") &&
        rowOf("fetch")?.querySelector(".t-name")?.textContent === "web_fetch",
      rowOf("fetch")?.querySelector(".t-name")?.textContent || "(gone)",
    );
    // Restore.
    fetchSel.value = "engine";
    fetchSel.dispatchEvent(new w.Event("change", { bubbles: true }));
    check(
      "the engine decision saves too",
      w.eval(`(state.settings.tool_overrides["${eng}"] || {}).fetch`) ===
        "engine",
      JSON.stringify(w.eval("state.settings.tool_overrides || {}")),
    );
  }
  // Search → engine on an engine with no plane search: the capability
  // leaves the list, the row stays (the flip is reversible).
  const searchSel = searchRow?.querySelector(".t-kind");
  if (searchSel) {
    searchSel.value = "engine";
    searchSel.dispatchEvent(new w.Event("change", { bubbles: true }));
    const after2 = await w.eval(`fetchTools(${JSON.stringify(eng)})`);
    check(
      "the engine decision empties the capability",
      !after2.tools.some((t) => t.function.name === "web_search"),
      after2.tools.map((t) => t.function.name).join(","),
    );
    check(
      "the row survives the empty capability",
      !!rowOf("search"),
      rowOf("search")?.querySelector(".t-name")?.textContent || "(gone)",
    );
    searchSel.value = "switchchat";
    searchSel.dispatchEvent(new w.Event("change", { bubbles: true }));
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
  // The model rows carry a copy icon (4.30) — the model id, the name that
  // rides the request. Hover-revealed; the flash IS the feedback; copying
  // must not also pick (stopPropagation — the panel stays open, the
  // selection untouched). The first time the panel itself is driven.
  d.querySelector(".picker-btn").click(); // open the panel
  const prow = d.querySelector(".pmodel");
  const pcopy = prow && prow.querySelector(".pmodel-copy");
  check("the model row carries a copy icon", !!pcopy);
  if (pcopy) {
    pcopy.click();
    check(
      "copy flashes a check",
      pcopy.innerHTML.includes("M20 6"),
      pcopy.innerHTML.slice(0, 40),
    );
    check(
      "copying doesn't pick the model",
      d.querySelector(".picker-panel") !== null,
      "the panel closed — the click reached the row",
    );
    await new Promise((r) => setTimeout(r, 1300)); // the flash reverts
  }
  d.querySelector(".picker-btn").click(); // close the panel
  check(
    "favicon link present",
    !!d.querySelector('link[rel="icon"][href*="favicon.png"]'),
  );
  const favRes = await w.fetch("/favicon.png");
  check(
    "favicon served as png",
    favRes.ok && (favRes.headers.get("content-type") || "").includes("image/png"),
    favRes.status + " " + (favRes.headers.get("content-type") || ""),
  );
  const logo = d.querySelector(".logo-mark");
  check(
    "sidebar logo is the PNG mark",
    logo !== null &&
      logo.tagName === "IMG" &&
      logo.getAttribute("src").startsWith("/switchchat.png"),
    logo ? logo.tagName + " " + logo.getAttribute("src") : "missing",
  );
  const logoRes = await w.fetch("/switchchat.png");
  check(
    "logo served as png",
    logoRes.ok && (logoRes.headers.get("content-type") || "").includes("image/png"),
    logoRes.status + " " + (logoRes.headers.get("content-type") || ""),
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
    const asst = (content, toolCalls, reasoning) => ({
      role: "assistant", content, reasoning: reasoning || "", thinkingOpen: false,
      thinkingTouched: false, engine: "E", model: "M", ts: 1, timings: null,
      toolCalls: toolCalls || [],
      finishReason: toolCalls ? "tool_calls" : "stop", usage: null,
    });
    t.messages.push(
      { role: "user", content: "q", ts: 1 },
      asst("a thought mid-answer", [{ id: "c1", name: "fetch", arguments: "{}" }], "let me check"),
      { role: "tool", tool_call_id: "c1", name: "fetch", content: "result", ts: 2 },
      asst("answer"),
    );
    render();
  })()`);
  const turnBefore = w.eval("state.threads[0].messages.length");
  check("tool round renders as one turn", w.eval("document.querySelectorAll('.msg').length") === 3, String(w.eval("document.querySelectorAll('.msg').length")));
  // The action row belongs to the answer, not to each of its fragments:
  // every tool round thinks (reasoning is preserved by default), so every
  // round's row made one answer look like a stack of little messages —
  // and each "delete" took the whole turn. The chips are the rounds'
  // windows; the row is the answer's. (Red-first: the mid-answer round
  // used to carry copy·delete after its chip.)
  const asstNodes = d.querySelectorAll(".msg-assistant");
  check(
    "mid-answer round: chip, no row",
    asstNodes[0].querySelectorAll(".tool-chip").length === 1 &&
      !asstNodes[0].querySelector(".msg-actions"),
    asstNodes[0] ? `${asstNodes[0].querySelectorAll(".tool-chip").length} chips, row: ${!!asstNodes[0].querySelector(".msg-actions")}` : "(no msg)",
  );
  check(
    "the answer's end carries the row",
    !!asstNodes[asstNodes.length - 1].querySelector(".msg-actions"),
  );
  check(
    "the question keeps its row",
    !!d.querySelector(".msg-user .msg-actions"),
  );
  w.eval(`(() => { const ms = state.threads[0].messages; msgAction(ms[ms.length-1], ms.length-1, "delete"); })()`);
  const afterAsst = w.eval("state.threads[0].messages.length");
  check(
    "assistant delete takes the whole answer group",
    afterAsst === turnBefore - 3,
    `${turnBefore} → ${afterAsst}`,
  );
  // The thread now ends on the question — the answer is gone. Regen rides
  // the last message of *any* role (§4.8): a standing question offers the
  // re-roll. The button used to live on the assistant alone, so a deleted
  // answer left no way back but a no-op edit & resend.
  const standingUser = d.querySelector(".msg-user");
  check(
    "regen rides the last message of any role",
    !!standingUser && acts(standingUser).includes("regen"),
    standingUser ? acts(standingUser) : "(no user msg)",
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

  // Collapse/expand a thought on a *static* message (§4.5, 4.26): the
  // toggle updates that message's node — not renderChat(), which resets the
  // pin and yanks the reader to the bottom. The owner: "when i collapse/
  // expand a block it scrolls to the bottom." Scrolled up mid-thread, the
  // click stays put — and the block still toggles in place.
  w.eval(`(() => {
    streamMsg = null; streamNode = null; streamBodyNode = null; streamThread = null;
    const t = state.threads[0];
    t.messages.push({ role: "assistant", content: "an answer", reasoning: "a long thought", thinkingOpen: false, thinkingTouched: false, engine: "E", model: "M", ts: 9, timings: null, toolCalls: [], finishReason: "stop", usage: null });
    __metrics.scrollHeight = 1000; __metrics.clientHeight = 400; __metrics.scrollTop = 600;
    stickToBottom = false;
    renderChat();
    __metrics.scrollTop = 100; // the reader scrolled back up after the render
  })()`);
  const lastHead = () => {
    const hs = d.querySelectorAll(".msg-assistant .thinking-head");
    return hs[hs.length - 1];
  };
  lastHead().click();
  const h1 = lastHead();
  check(
    "the thought expands in place",
    h1.textContent.includes("▾") &&
      (h1.nextElementSibling || {}).className === "thinking-body" &&
      (h1.nextElementSibling || {}).textContent === "a long thought",
    h1.textContent,
  );
  check("expanding a thought doesn't scroll", w.eval("__metrics.scrollTop") === 100, String(w.eval("__metrics.scrollTop")));
  h1.click();
  const h2 = lastHead();
  check(
    "the thought collapses back",
    h2.textContent.includes("▸") && !h2.nextElementSibling,
    h2.textContent,
  );
  check("collapsing a thought doesn't scroll", w.eval("__metrics.scrollTop") === 100, String(w.eval("__metrics.scrollTop")));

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

  // 6b. The tool loop tells its story (§4.10, 4.22). The loop ends four
  // ways a user can hit — a normal finish, max_tokens, a dropped stream,
  // the round cap — and a tool fails three ways (an is_error result, a
  // plane error envelope, a transport failure). Each used to be able to
  // end the chat in silence: the chip never learned the outcome, the cap
  // never spoke, a tool_calls finish whose deltas never arrived broke the
  // loop unremarked, and a stream that died before the first token had
  // nothing for the note to witness. The owner: "even if either fails,
  // the webui should be notified." First the pure half — the witnesses.
  const note2 = w.eval(`(() => {
    const mk = (over) => Object.assign({
      role: "assistant", content: "", reasoning: "", thinkingOpen: false,
      thinkingTouched: false, engine: "E", model: "M", ts: 1, timings: null,
      toolCalls: [], finishReason: null, usage: null,
    }, over);
    return {
      // a tool_calls finish with no calls: the engine asked, nothing arrived
      noCall: truncationNote(mk({ finishReason: "tool_calls" }), true),
      // a clean tool round (calls present, [DONE] seen): still nothing to say
      goodRound: truncationNote(
        mk({ finishReason: "tool_calls", toolCalls: [{ name: "web_search" }] }), true),
      // a stream that died before the first token: the emptiest "just stops"
      zero: truncationNote(mk({}), false),
    };
  })()`);
  check("tool_calls finish with no call is named", /tool call/.test(note2.noCall || ""), String(note2.noCall));
  check("a clean tool round stays quiet", note2.goodRound === null, String(note2.goodRound));
  check("a zero-token drop is named", /ended early/.test(note2.zero || ""), String(note2.zero));

  // The loop end to end, wire stubbed: every round streams one tool call,
  // every execution answers is_error — the shape of a tool that keeps
  // failing. Eight rounds later the chat must say so: the cap named on the
  // last reply, the failure on every chip (the role:"tool" result message
  // never renders — the chip is the only place a failure can show).
  w.TextDecoder = w.TextDecoder || require("util").TextDecoder;
  w.TextEncoder = w.TextEncoder || require("util").TextEncoder;
  w.eval("window.__realFetch = window.fetch;");
  w.eval(`(() => {
    const enc = new TextEncoder();
    const evs = [
      { choices: [{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }] },
      { choices: [{ index: 0, delta: { tool_calls: [{ index: 0, id: "c1", function: { name: "web_search", arguments: '{"query":"rust"}' } }] }, finish_reason: null }] },
      { choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }] },
    ];
    const sseBody = () => {
      const chunks = evs.map((e) => "data: " + JSON.stringify(e) + "\\n\\n").concat("data: [DONE]\\n\\n");
      let i = 0;
      return { getReader: () => ({ read: () => (i < chunks.length
        ? Promise.resolve({ done: false, value: enc.encode(chunks[i++]) })
        : Promise.resolve({ done: true, value: undefined })) }) };
    };
    window.fetch = (u) => {
      const url = String(u);
      if (url.includes("/tool-execute")) {
        return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ content: "HTTP 404", is_error: true, source: "builtin" }) });
      }
      if (url.includes("/tools")) {
        return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ engine: "E", source: "builtin", tools: [{ type: "function", function: { name: "web_search", parameters: { type: "object", properties: { query: { type: "string" } } } } }], plane: [], search_armed: true }) });
      }
      return Promise.resolve({ ok: true, status: 200, body: sseBody() });
    };
    const t = { id: "loop-story", title: "loop story", engine: "E", model: "M",
                messages: [{ role: "user", content: "search and fetch", ts: 1 }], settings: {} };
    state.threads.push(t);
    state.activeId = t.id;
    window.__loopDone = false;
    dispatch(t).then(
      () => { window.__loopDone = true; },
      (e) => { window.__loopErr = String((e && e.message) || e); window.__loopDone = true; });
  })()`);
  for (let i = 0; i < 100 && !w.__loopDone; i++) await new Promise((r) => setTimeout(r, 30));
  check("stubbed loop finished", w.__loopDone === true, String(w.__loopErr || "timeout"));
  const loopState = w.eval(`(() => {
    const t = state.threads.find((x) => x.id === "loop-story");
    const assts = t.messages.filter((m) => m.role === "assistant");
    const last = assts[assts.length - 1] || {};
    const call = (last.toolCalls || [])[0] || {};
    return {
      rounds: assts.length,
      capError: last.error || "",
      callFailed: !!call.isError,
      callError: call.error || "",
      chips: document.querySelectorAll(".tool-chip.failed").length,
      chipTitle: (document.querySelector(".tool-chip") || {}).title || "",
    };
  })()`);
  check("the loop ran its 8 rounds", loopState.rounds === 8, String(loopState.rounds));
  check("the round cap is named", /cap/i.test(loopState.capError), loopState.capError);
  check("the failed call carries its outcome", loopState.callFailed && /404/.test(loopState.callError), loopState.callError);
  check("every chip shows the failure", loopState.chips === 8, String(loopState.chips));
  check("the chip names the error", /404/.test(loopState.chipTitle), loopState.chipTitle);
  // Clean up: the test thread goes, the active one comes back, and the wire
  // stub goes with it (a later section should not inherit a stubbed fetch —
  // and the restore must not recurse through the stub it replaces).
  w.eval(`(() => {
    state.threads = state.threads.filter((x) => x.id !== "loop-story");
    state.activeId = state.threads[0].id;
    window.fetch = (u, o) => window.__realFetch(new URL(u, ${JSON.stringify(TARGET)}), o);
    renderChat();
  })()`);

  // Regen follows a deleted answer (§4.8, 4.23): the thread ends on the
  // question — the answer is gone — and the re-roll button rides the last
  // message of any role. Click it through the stubbed wire: the question
  // gets its answer back.
  //
  // The send gate needs a sendable selection — but these checks are about
  // the re-roll and the bake, not the gate (an owner decision: a cold
  // model is loaded *on purpose*). Supply "loaded" instead of demanding a
  // warm engine — the router idles models out, and the check shouldn't
  // ride on that. Restored after 6c.
  w.eval('window.__smsOrig = selectedModelState; selectedModelState = () => "loaded";');
  w.eval(`(() => {
    const enc = new TextEncoder();
    const chunks = [
      "data: " + JSON.stringify({ choices: [{ index: 0, delta: { content: "re-rolled" } }] }) + "\\n\\n",
      "data: " + JSON.stringify({ choices: [{ index: 0, delta: {}, finish_reason: "stop" }] }) + "\\n\\n",
      "data: [DONE]\\n\\n",
    ];
    let i = 0;
    window.fetch = (u, o) => {
      const url = String(u);
      if (url.includes("/api/chat")) {
        return Promise.resolve({ ok: true, status: 200, body: { getReader: () => ({ read: () => (i < chunks.length
          ? Promise.resolve({ done: false, value: enc.encode(chunks[i++]) })
          : Promise.resolve({ done: true, value: undefined })) }) } });
      }
      if (url.includes("/tools")) {
        return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ engine: "LLAMA.CPP", source: "builtin", tools: [], plane: [], search_armed: false }) });
      }
      return window.__realFetch(u, o);
    };
    const t = { id: "regen-test", title: "regen", engine: "LLAMA.CPP", model: "AtomicChat-Qwen4-35B-A3B-Uncensored-Q8",
                messages: [{ role: "user", content: "standing question", ts: 1 }], settings: {} };
    state.threads.push(t);
    state.activeId = t.id;
    renderChat();
  })()`);
  const regenBtn = d.querySelector('.msg-user [data-act="regen"]');
  check("a standing question offers Regenerate", !!regenBtn);
  regenBtn?.click();
  for (let i = 0; i < 100; i++) {
    if (w.eval(`state.threads.find((x) => x.id === "regen-test").messages.some((m) => m.role === "assistant" && m.content === "re-rolled")`)) break;
    await new Promise((r) => setTimeout(r, 30));
  }
  check(
    "regen re-rolls the standing question",
    w.eval(`state.threads.find((x) => x.id === "regen-test").messages.some((m) => m.role === "assistant" && m.content === "re-rolled")`) === true,
    String(w.eval(`JSON.stringify(state.threads.find((x) => x.id === "regen-test").messages.map((m) => [m.role, (m.content || "").slice(0, 20)]))`)),
  );
  w.eval(`(() => {
    state.threads = state.threads.filter((x) => x.id !== "regen-test");
    state.activeId = state.threads[0].id;
    window.fetch = window.__realFetch;
    renderChat();
  })()`);

  // The effort knob at the moment of use (§4.5, 4.27): the composer
  // carries the thread's reasoning effort — thread-scoped by nature, the
  // drawer reading the same field (one source, no drift). The thought
  // block is the early-warning system; effort is the budget dial — the
  // two dials of the thinking story, at the same distance.
  const $eff = () => d.getElementById("composer-effort");
  check("the composer carries the effort knob", $eff() !== null);
  if ($eff()) {
    w.eval(`(() => {
      window.__effBefore = state.settings.reasoning_effort;
      const t = state.threads[0];
      t.settings = { ...(t.settings || {}), reasoning_effort: "high" };
      persistThreads();
      renderChat();
    })()`);
    check("the knob reads the thread's effort", $eff().value === "high", $eff().value);
    // A second thread without one shows the global's.
    w.eval(`(() => {
      state.settings.reasoning_effort = "medium";
      persistSettings();
      state.threads.push({ id: "knob-b", title: "knob b", engine: "E", model: "M",
                           messages: [{ role: "user", content: "b", ts: 1 }] });
      state.activeId = "knob-b";
      renderChat();
    })()`);
    check("a thread without one shows the global", $eff().value === "medium", $eff().value);
    // Changing the knob writes the thread's settings — and the drawer's
    // field reads the same value.
    $eff().value = "low";
    $eff().dispatchEvent(new w.Event("change"));
    check(
      "the knob writes the thread",
      w.eval(`state.threads.find((x) => x.id === "knob-b").settings.reasoning_effort`) === "low",
      String(w.eval(`JSON.stringify(state.threads.find((x) => x.id === "knob-b").settings)`)),
    );
    w.eval("openDrawer()");
    check("the drawer reads the same field", d.getElementById("set-effort").value === "low", d.getElementById("set-effort").value);
    d.getElementById("drawer-close").click();
    // And the next request carries it — the knob feeds paramsFor like
    // any other thread setting.
    w.eval(`(() => {
      window.__lastBody = null;
      window.fetch = (u, o) => {
        const url = String(u);
        if (url.includes("/api/chat")) {
          window.__lastBody = o && o.body ? JSON.parse(o.body) : null;
          return Promise.resolve({ ok: true, status: 200, body: { getReader: () => ({ read: () => Promise.resolve({ done: true, value: undefined }) }) } });
        }
        if (url.includes("/tools")) {
          return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ engine: "knob", source: "builtin", tools: [], plane: [], search_armed: false }) });
        }
        return window.__realFetch(u, o);
      };
      window.__knobDone = false;
      dispatch(state.threads.find((x) => x.id === "knob-b")).then(() => { window.__knobDone = true; });
    })()`);
    for (let i = 0; i < 100 && !w.__knobDone; i++) await new Promise((r) => setTimeout(r, 30));
    check(
      "the next request carries the effort",
      w.eval(`window.__lastBody && window.__lastBody.params && window.__lastBody.params.reasoning_effort`) === "low",
      String(w.eval(`JSON.stringify((window.__lastBody || {}).params)`)),
    );
    // Back and forth: the knob follows the thread.
    w.eval(`(() => { state.activeId = state.threads[0].id; renderChat(); })()`);
    check("the knob follows the thread", $eff().value === "high", $eff().value);
    // Clean up: knob-b goes, the global effort restores, the wire too.
    w.eval(`(() => {
      state.threads = state.threads.filter((x) => x.id !== "knob-b");
      state.activeId = state.threads[0].id;
      if (window.__effBefore === undefined) delete state.settings.reasoning_effort;
      else state.settings.reasoning_effort = window.__effBefore;
      persistSettings();
      window.fetch = window.__realFetch;
      renderChat();
    })()`);
  }

  // 6c. Memories (§4.11, 4.28): the library in its own drawer (the icon
  // beside the cog), the composer selector that attaches them, and the
  // bake — each attached memory becomes a `[memory: title]` block at the
  // head of the message, part of its text from send on. No message-side
  // chip: the block *is* the record.
  check("the topbar carries the memories icon", d.getElementById("memories-btn") !== null);
  // The memories mark is the bookmark from the one family (§4.12) —
  // saved/kept, not write/notes; the pencil is rename's. (Before the
  // family sweep it was ✎, a text glyph; before that, 📝.)
  check(
    "the memories mark is the bookmark",
    !!d.getElementById("memories-btn")?.querySelector("[data-icon='bookmark'] svg"),
    JSON.stringify(d.getElementById("memories-btn")?.innerHTML),
  );
  if (d.getElementById("memories-btn")) {
    w.eval(`(() => {
      memories = [
        { id: "m1", title: "server setup", content: "SSH on port 2222, host homebox.", ts: 1, updated: 1 },
        { id: "m2", title: "conventions", content: "Tabs for indent, 4-wide.", ts: 2, updated: 2 },
      ];
      persistMemories();
      refreshMemorySelect();
    })()`);
    // The drawer: opens from the icon, a pair of boxes per memory.
    d.getElementById("memories-btn").click();
    check("memories drawer opens", cs("memories-overlay") === "flex", cs("memories-overlay"));
    check(
      "a pair of boxes per memory",
      d.querySelectorAll("#memories-list .memory-row").length === 2,
      String(d.querySelectorAll("#memories-list .memory-row").length),
    );
    // "+ new memory" adds a pair; the title saves; ✕ removes.
    d.getElementById("memory-new").click();
    check(
      "+ new adds a pair",
      d.querySelectorAll("#memories-list .memory-row").length === 3,
      String(d.querySelectorAll("#memories-list .memory-row").length),
    );
    const third = d.querySelectorAll("#memories-list .memory-row")[2];
    third.querySelector(".memory-title").value = "third";
    third.querySelector(".memory-title").dispatchEvent(new w.Event("input"));
    check("the title saves to the library", w.eval(`memories[2].title`) === "third", String(w.eval(`memories[2].title`)));
    third.querySelector(".memory-del").click();
    check(
      "✕ removes the pair",
      d.querySelectorAll("#memories-list .memory-row").length === 2,
      String(d.querySelectorAll("#memories-list .memory-row").length),
    );
    d.getElementById("memories-close").click();
    check("memories drawer closes", cs("memories-overlay") === "none", cs("memories-overlay"));
    // The selector lists the titles; picking attaches a chip and resets —
    // the chip is the linked state, the selector is the menu.
    const opts = [...d.getElementById("memory-select").options].map((o) => o.textContent);
    check("the selector lists the titles", opts.includes("server setup") && opts.includes("conventions"), opts.join(","));
    const sel = d.getElementById("memory-select");
    sel.value = "m1";
    sel.dispatchEvent(new w.Event("change"));
    sel.value = "m2";
    sel.dispatchEvent(new w.Event("change"));
    check(
      "picking attaches chips",
      d.querySelectorAll("#memory-chips .memory-chip").length === 2,
      String(d.querySelectorAll("#memory-chips .memory-chip").length),
    );
    check("the selector resets to none", sel.value === "", sel.value);
    // Send: the blocks bake into the message text, the chips clear, the
    // request carries them. A thread with a resolvable selection so the
    // send gate passes.
    w.eval(`(() => {
      const enc = new TextEncoder();
      window.__lastBody = null;
      window.fetch = (u, o) => {
        const url = String(u);
        if (url.includes("/api/chat")) {
          window.__lastBody = o && o.body ? JSON.parse(o.body) : null;
          const evs = [
            "data: " + JSON.stringify({ choices: [{ index: 0, delta: { content: "port 2222" } }] }) + "\\n\\n",
            "data: " + JSON.stringify({ choices: [{ index: 0, delta: {}, finish_reason: "stop" }] }) + "\\n\\n",
            "data: [DONE]\\n\\n",
          ];
          let i = 0;
          return Promise.resolve({ ok: true, status: 200, body: { getReader: () => ({ read: () => (i < evs.length ? Promise.resolve({ done: false, value: enc.encode(evs[i++]) }) : Promise.resolve({ done: true, value: undefined })) }) } });
        }
        if (url.includes("/tools")) {
          return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ engine: "LLAMA.CPP", source: "builtin", tools: [], plane: [], search_armed: false }) });
        }
        return window.__realFetch(u, o);
      };
      const t = state.threads[0];
      t.engine = "LLAMA.CPP";
      t.model = "AtomicChat-Qwen4-35B-A3B-Uncensored-Q8";
      t.messages = [{ role: "user", content: "old question", ts: 1 }];
      state.activeId = t.id;
      renderChat();
    })()`);
    d.getElementById("input").value = "what port?";
    w.eval("send()");
    for (let i = 0; i < 100; i++) {
      if (w.eval(`state.threads[0].messages.some((m) => m.role === "assistant")`)) break;
      await new Promise((r) => setTimeout(r, 30));
    }
    const baked = "[memory: server setup]\nSSH on port 2222, host homebox.\n\n[memory: conventions]\nTabs for indent, 4-wide.\n\nwhat port?";
    check(
      "the blocks bake into the message",
      w.eval(`state.threads[0].messages[1].content`) === baked,
      String(w.eval(`JSON.stringify(state.threads[0].messages[1].content)`)),
    );
    check(
      "the chips clear after send",
      d.querySelectorAll("#memory-chips .memory-chip").length === 0,
      String(d.querySelectorAll("#memory-chips .memory-chip").length),
    );
    check(
      "the request carried the block",
      w.eval(`(window.__lastBody.messages.at(-1).content || "").includes("[memory: server setup]")`) === true,
      String(w.eval(`JSON.stringify((window.__lastBody.messages.at(-1) || {}).content)`)),
    );
    // A follow-up with no attachment: the block rides the history — it *is*
    // the message now (the Option-B promise: refer to it later as
    // "memory: server setup" and it's right there).
    d.getElementById("input").value = "and the host?";
    w.eval("send()");
    for (let i = 0; i < 100; i++) {
      if (w.eval(`state.threads[0].messages.filter((m) => m.role === "assistant").length`) >= 2) break;
      await new Promise((r) => setTimeout(r, 30));
    }
    check(
      "a follow-up still carries it",
      w.eval(`window.__lastBody.messages.some((m) => (m.content || "").includes("[memory: server setup]"))`) === true,
    );
    // Clean up: the library and the wire go.
    w.eval(`(() => {
      memories = [];
      persistMemories();
      memoryAttached = [];
      refreshMemorySelect();
      renderMemoryChips();
      window.fetch = window.__realFetch;
      renderChat();
    })()`);
  }
  w.eval("selectedModelState = window.__smsOrig;");

  // 6d. One icon family (§4.12, 4.29): every mark in the app is an SVG
  // from the same 24-grid — stroke 2, currentColor, 16 in the bar, 14 in
  // the chips and actions. No emoji (🔍 📎 📝 rendered per platform), no
  // font glyphs of uneven weight. The chrome carries `data-icon`
  // placeholders boot fills; chips, the error line and the action rows
  // build from the same `icon()`.
  check(
    "the topbar icons are one family",
    ["sidebar-toggle", "memories-btn", "gear"].every((id) =>
      d.getElementById(id)?.querySelector("svg"),
    ),
  );
  check("the send button is an icon", !!d.getElementById("send").querySelector("svg"));
  // The chip leads and the error line: seed all three chip kinds and one
  // error, then assert every lead is an svg and no emoji survives.
  w.eval(`(() => {
    memories = [{ id: "m1", title: "server setup", content: "SSH on port 2222.", ts: 1, updated: 1 }];
    persistMemories();
    refreshMemorySelect();
    memoryAttached = ["m1"];
    renderMemoryChips();
    const t = state.threads[0];
    t.messages = [
      { role: "user", content: "q", ts: 1 },
      { role: "assistant", content: "an answer", reasoning: "", thinkingOpen: false, thinkingTouched: false, engine: "E", model: "M", ts: 2, timings: null, toolCalls: [{ id: "c1", name: "web_search", arguments: '{"query":"x"}', isError: true, error: "HTTP 404", source: "builtin" }], finishReason: "tool_calls", usage: null, error: "stopped at the cap" },
    ];
    state.activeId = t.id;
    renderChat();
    document.getElementById("input").value = "x".repeat(700);
    updatePasteChip();
  })()`);
  const chipLeads = [...d.querySelectorAll(".tool-chip, .memory-chip, #paste-chip")];
  check(
    "the chip leads are icons",
    chipLeads.length >= 3 && chipLeads.every((el) => el.querySelector("svg")),
    String(chipLeads.length),
  );
  check(
    "no emoji survives in the chips",
    !chipLeads.some((el) => /[🔍📎📝⚠]/.test(el.textContent)),
  );
  check("the error line is an icon", !!d.querySelector(".msg-error svg"));
  check(
    "the session actions are icons",
    [...d.querySelectorAll(".session-actions .icon-btn")].every((b) => b.querySelector("svg")),
  );
  // Clean up: the thread's seed, the paste chip, the library.
  w.eval(`(() => {
    state.threads[0].messages = [];
    memoryAttached = [];
    memories = [];
    persistMemories();
    refreshMemorySelect();
    renderMemoryChips();
    document.getElementById("input").value = "";
    updatePasteChip();
    renderChat();
  })()`);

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
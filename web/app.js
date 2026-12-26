"use strict";

/* switchchat — app.js. No framework, no build step.
 *
 * 3.1: page shell + sessions (localStorage) + markdown rendering.
 * The picker (3.2) and streaming (3.3) slot into #picker and send().
 */

// ── storage ───────────────────────────────────────────────────────────────
//
// localStorage shape (design.md §4.7):
//   switchchat.threads  [ {id, title, engine, model, createdAt, messages[]} ]
//   switchchat.settings { theme, token, … }

const THREADS_KEY = "switchchat.threads";
const SETTINGS_KEY = "switchchat.settings";
const ACTIVE_KEY = "switchchat.active";
const TABS_KEY = "switchchat.tabs"; // open tab ids, in open order
const MEMORIES_KEY = "switchchat.memories"; // the library (4.28)

function loadJSON(key, fallback) {
  try {
    return JSON.parse(localStorage.getItem(key)) ?? fallback;
  } catch {
    return fallback;
  }
}

/// UUID v4 — but `crypto.randomUUID` is a secure-context-only API, and
/// switchchat is usually reached over plain http on the LAN IP (localhost
/// works, 192.168.x.x doesn't). `getRandomValues` has no such restriction,
/// so build the v4 by hand when needed.
function uuid() {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6] & 0x0f) | 0x40; // version 4
  b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
  const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

const state = {
  threads: loadJSON(THREADS_KEY, []),
  settings: loadJSON(SETTINGS_KEY, { theme: "dark", token: "" }),
  activeId: localStorage.getItem(ACTIVE_KEY) || null,
  openTabs: loadJSON(TABS_KEY, []),
};

/// The memory library — reusable context, kept in the browser like threads
/// and settings (§4.11). A memory is `{id, title, content, ts, updated}`.
let memories = loadJSON(MEMORIES_KEY, []);

function persistMemories() {
  localStorage.setItem(MEMORIES_KEY, JSON.stringify(memories));
}

function persistThreads() {
  localStorage.setItem(THREADS_KEY, JSON.stringify(state.threads));
}
function persistSettings() {
  localStorage.setItem(SETTINGS_KEY, JSON.stringify(state.settings));
}
function persistActive() {
  if (state.activeId) localStorage.setItem(ACTIVE_KEY, state.activeId);
  else localStorage.removeItem(ACTIVE_KEY);
  localStorage.setItem(TABS_KEY, JSON.stringify(state.openTabs));
}

// ── sessions ──────────────────────────────────────────────────────────────

function activeThread() {
  return state.threads.find((t) => t.id === state.activeId) || null;
}

function newThread() {
  return {
    id: uuid(),
    title: "New chat",
    engine: null,
    model: null,
    createdAt: Date.now(),
    messages: [],
    settings: null, // per-thread overrides; null ⇒ global settings
  };
}

/// The active session, created on the spot if there isn't one. Selection
/// and send both call this — a fresh browser can pick a model before it
/// has ever had a conversation.
function ensureSession() {
  const existing = activeThread();
  if (existing) return existing;
  const t = newThread();
  state.threads.unshift(t);
  state.activeId = t.id;
  persistThreads();
  persistActive();
  return t;
}

function newSession() {
  // A new chat inherits the current engine + model — the previous thread's
  // selection is the natural starting point; it's the same engine family.
  const prev = activeThread();
  const t = newThread();
  if (prev) {
    t.engine = prev.engine;
    t.model = prev.model;
  }
  state.threads.unshift(t);
  state.activeId = t.id;
  if (!state.openTabs.includes(t.id)) state.openTabs.push(t.id);
  persistThreads();
  persistActive();
  render();
  document.getElementById("input").focus();
}

function selectSession(id) {
  state.activeId = id;
  if (!state.openTabs.includes(id)) state.openTabs.push(id);
  persistActive();
  render();
}

async function renameSession(id) {
  const t = state.threads.find((x) => x.id === id);
  if (!t) return;
  const title = await askText({ title: "Rename session", value: t.title, okLabel: "Rename" });
  if (title && title.trim()) {
    t.title = title.trim().slice(0, 80);
    persistThreads();
    render();
  }
}

async function deleteSession(id) {
  const t = state.threads.find((x) => x.id === id);
  if (!t) return;
  const yes = await askConfirm(
    "Delete chat",
    `Delete "${t.title}"? Its messages go with it.`,
    "Delete",
  );
  if (!yes) return;
  state.threads = state.threads.filter((x) => x.id !== id);
  state.openTabs = state.openTabs.filter((x) => x !== id);
  if (streamRegistry.has(id)) {
    if (streamThread && streamThread.id === id) streamCtl?.abort();
    streamRegistry.delete(id);
  }
  if (state.activeId === id) {
    state.activeId = state.openTabs[0] || state.threads[0]?.id || null;
    persistActive();
  }
  persistThreads();
  render();
}

// ── rendering ─────────────────────────────────────────────────────────────

const $messages = document.getElementById("messages");
const $list = document.getElementById("session-list");
const $topbarTitle = document.getElementById("topbar-title");

function render() {
  document.documentElement.dataset.theme = state.settings.theme;
  renderSidebar();
  renderChat();
  renderTabs();
  renderPicker();
}

const sessionSearch = document.getElementById("session-search");
sessionSearch?.addEventListener("input", () => renderSidebar());

function renderSidebar() {
  $list.textContent = "";
  const q = (sessionSearch?.value || "").trim().toLowerCase();
  for (const t of state.threads) {
    if (q && !t.title.toLowerCase().includes(q)) continue;
    const item = document.createElement("div");
    item.className = "session" + (t.id === state.activeId ? " active" : "");

    const main = document.createElement("div");
    main.className = "session-main";
    const title = document.createElement("div");
    title.className = "session-title";
    title.textContent = t.title;
    const date = document.createElement("div");
    date.className = "session-date";
    date.textContent = new Date(t.createdAt).toLocaleDateString(undefined, {
      month: "short",
      day: "numeric",
    });
    main.append(title, date);

    const actions = document.createElement("div");
    actions.className = "session-actions";
    const rename = iconButton("edit", "Rename");
    rename.onclick = (e) => {
      e.stopPropagation();
      renameSession(t.id);
    };
    const del = iconButton("x", "Delete");
    del.onclick = (e) => {
      e.stopPropagation();
      deleteSession(t.id);
    };
    actions.append(rename, del);

    item.append(main, actions);
    item.onclick = () => selectSession(t.id);
    if (state.openTabs.includes(t.id)) {
      // A direct child of .session — right of the item, same line (the
      // marker inside .session-main would truncate with it).
      const badge = document.createElement("span");
      badge.className = "tab-dot";
      badge.title = "open tab";
      badge.textContent = "→";
      item.append(badge);
    }
    $list.append(item);
  }
}

function iconButton(name, title, size = 14) {
  const b = document.createElement("button");
  b.className = "icon-btn";
  b.innerHTML = icon(name, size);
  b.title = title;
  return b;
}

// ── tabs ─────────────────────────────────────────────────────────────────
//
// Open tabs live in the top bar, below the picker row: one tab per open
// thread (state.openTabs), with + to open and ✕ to close. The sidebar stays
// the full chat list. Closing a tab keeps its thread (it's still in the
// sidebar) but kills its stream; the active tab is state.activeId.

function closeTab(id) {
  state.openTabs = state.openTabs.filter((x) => x !== id);
  persistActive();
  if (streamRegistry.has(id)) {
    // Closing the tab stops its stream — the reply keeps what it has.
    const t = state.threads.find((x) => x.id === id);
    if (t && streamThread === t) streamCtl?.abort();
    streamRegistry.delete(id);
  }
  if (state.activeId === id) {
    // Active tab closed: fall back to the most recently opened tab, else none.
    state.activeId = state.openTabs[state.openTabs.length - 1] || null;
    persistActive();
  }
  render();
}

function renderTabs() {
  let bar = document.getElementById("tab-strip");
  if (!bar) {
    bar = document.createElement("div");
    bar.id = "tab-strip";
    document.getElementById("topbar").after(bar);
  }
  bar.textContent = "";
  // One tab per open thread (in open order); ensure the active thread is open.
  const open = state.openTabs.filter((id) => state.threads.some((t) => t.id === id));
  if (state.activeId && !open.includes(state.activeId)) open.unshift(state.activeId);
  state.openTabs = open;
  for (const id of open) {
    const t = state.threads.find((x) => x.id === id);
    const tab = document.createElement("button");
    tab.className = "tab" + (id === state.activeId ? " active" : "");
    tab.title = t ? `${t.title}${t.engine ? " · " + t.engine : ""}` : "chat";
    const label = document.createElement("span");
    label.className = "tab-label";
    label.textContent = (t?.title || "chat").slice(0, 24);
    tab.append(label);
    if (streamRegistry.has(id)) {
      const dot = document.createElement("span");
      dot.className = "tab-dot";
      dot.textContent = "●";
      tab.append(dot);
    }
    tab.onclick = (e) => {
      e.stopPropagation();
      selectSession(id);
    };
    const close = document.createElement("span");
    close.className = "tab-close";
    close.title = "Close tab";
    close.innerHTML = icon("x", 12);
    close.onclick = (e) => {
      e.stopPropagation();
      closeTab(id);
    };
    tab.append(close);
    bar.append(tab);
  }
  const plus = document.createElement("button");
  plus.className = "tab tab-plus";
  plus.title = "New tab";
  plus.textContent = "＋";
  plus.onclick = () => newSession();
  bar.append(plus);
}

function renderChat() {
  stickToBottom = true; // a fresh thread starts at the bottom
  const t = activeThread();
  // The knob follows the thread: its own effort, else the global's.
  $effort.value = t?.settings?.reasoning_effort ?? state.settings.reasoning_effort ?? "";
  streamNode = null;
  streamBodyNode = null;
  bodyPrev = null;
  $topbarTitle.textContent = t ? t.title : "switchchat";

  $messages.textContent = "";
  if (!t) {
    const hint = document.createElement("div");
    hint.className = "empty-hint";
    const big = document.createElement("div");
    big.className = "big";
    // reuse the sidebar mark (single source of truth for the logo geometry)
    big.appendChild(document.querySelector(".logo-mark").cloneNode(true));
    hint.append(
      big,
      document.createTextNode("Every local engine, one chat."),
    );
    $messages.append(hint);
    return;
  }
  // role:"tool" results ride the history but render as the chip on the
  // assistant message that called them (§4.10).
  t.messages.forEach((m, i) => {
    if (m.role === "tool") return;
    // The action row belongs to the message — and a user message is always
    // its own, but an assistant message carries the row only at the end of
    // its answer group: an intermediate tool round is part of the answer,
    // not a standalone (its delete takes the whole turn, its copy a
    // fragment), and every round thinks — so every round's row made one
    // answer look like a stack of little messages. The chips are the
    // rounds' windows; the row is the answer's.
    const next = t.messages[i + 1];
    const turnEnd = !next || next.role === "user";
    $messages.append(renderMessage(m, i === t.messages.length - 1, i, turnEnd));
  });
  scrollBottom();
}

function renderMessage(m, isLast, i, turnEnd) {
  const t = activeThread();
  const wrap = document.createElement("div");
  const isUser = m.role === "user";

  // Editing takes over the whole message.
  if (editing === m) {
    wrap.className = "msg msg-user msg-editing";
    wrap.innerHTML =
      `<textarea class="edit-input"></textarea>` +
      `<div class="edit-actions">` +
      `<button class="gate-btn edit-cancel">cancel</button>` +
      `<button class="gate-btn primary edit-save">save &amp; resend</button>` +
      `</div>`;
    const ta = wrap.querySelector(".edit-input");
    ta.value = m.content;
    requestAnimationFrame(() => ta.focus());
    wrap.querySelector(".edit-cancel").onclick = () => {
      editing = null;
      renderChat();
    };
    wrap.querySelector(".edit-save").onclick = () => {
      const text = ta.value.trim();
      editing = null;
      if (!text || !t) {
        renderChat();
        return;
      }
      m.content = text;
      // Everything after the edited message re-rolls from it.
      t.messages.length = i + 1;
      persistThreads();
      render();
      dispatch(t);
    };
    return wrap;
  }

  wrap.className =
    "msg " + (isUser ? "msg-user" : "msg-assistant") + (m.stub ? " stub" : "");
  wrap.innerHTML = msgHTML(m, isUser, {
    static: true,
    last: isLast,
    turnEnd: turnEnd !== false,
    streaming: false,
  });
  wrap.querySelectorAll(".msg-act").forEach((btn) => {
    btn.onclick = (e) => {
      e.stopPropagation();
      msgAction(m, i, btn.dataset.act, btn);
    };
  });
  wireCodeCopy(wrap);
  const head = wrap.querySelector(".thinking-head");
  if (head) {
    head.onclick = () => {
      m.thinkingOpen = !m.thinkingOpen;
      persistThreads();
      // Update this message's node — not renderChat(): a full rebuild
      // resets the pin and yanks the reader to the bottom, and the toggle
      // is a property of one message. renderStream already does exactly
      // this locally for the live one (§4.5).
      head.textContent = `◦ thought · ${estTokens(m.reasoning)} tokens ${m.thinkingOpen ? "▾" : "▸"}`;
      let body = wrap.querySelector(".thinking-body");
      if (m.thinkingOpen) {
        if (!body) {
          body = document.createElement("div");
          body.className = "thinking-body";
          head.after(body);
        }
        body.textContent = m.reasoning;
      } else if (body) {
        body.remove();
      }
    };
  }
  return wrap;
}

// ── per-message actions ─────────────────────────────────────────────────
//
// copy (the full response — thought + answer, as one text) · edit (user —
// re-rolls from there) · delete (turn-scoped: any delete in a turn — user or
// assistant message, first or last — removes the whole turn) · regenerate
// (last assistant). Icon buttons with tooltips, dimmed until
// hover — the llama.cpp webui's message-action vocabulary: lucide stroke
// icons, currentColor.
//
// The row belongs to the **message**, never to a fragment of it: a reply is
// thought + answer as one object, so it gets one action row — including a
// reply stopped mid-thought, whose content is empty but whose reasoning is
// not (the old `content || error` gate left it action-less).

// ── icons (§4.12) ─────────────────────────────────────────────────────────
//
// One family, one dialect: the 24×24 grid, stroke 2, round caps and joins,
// `currentColor` — the message-action row's idiom, extended to the whole
// app. `icon(name, size)` is the only way a mark enters the DOM; static
// markup carries `<span data-icon="name">` placeholders that boot fills
// from the same source. Sizes: 16 in the bar and the sidebar, 14 in the
// chips, actions and text buttons. Stroke, not fill — the weight comes
// from one stroke on one grid, rendered a touch larger than the font
// glyphs it replaced, and `currentColor` means the icon dims and lights
// with its button. The old set was four dialects: monochrome text glyphs,
// these SVGs, emoji (🔍 📎 📝 — platform-rendered, the heaviest things in
// the UI), and typography-as-state. One family now; the state dots and the
// thought marks (● ▾ ▸ ◦) stay typographic — they're punctuation.

const P = {
  menu: `<line x1="3" y1="6" x2="21" y2="6"/><line x1="3" y1="12" x2="21" y2="12"/><line x1="3" y1="18" x2="21" y2="18"/>`,
  plus: `<line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/>`,
  bookmark: `<path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/>`,
  gear: `<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z"/>`,
  download: `<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/>`,
  upload: `<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/>`,
  contrast: `<circle cx="12" cy="12" r="9"/><path d="M12 3a9 9 0 0 0 0 18z" fill="currentColor" stroke="none"/>`,
  arrowUp: `<line x1="12" y1="19" x2="12" y2="5"/><polyline points="5 12 12 5 19 12"/>`,
  square: `<rect x="7" y="7" width="10" height="10" rx="1.5"/>`,
  x: `<line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/>`,
  search: `<circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>`,
  paperclip: `<path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.49"/>`,
  warning: `<path d="M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><line x1="12" y1="9" x2="12" y2="13"/><line x1="12" y1="17" x2="12.01" y2="17"/>`,
  copy: `<rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>`,
  edit: `<path d="M17 3a2.828 2.828 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5L17 3z"/>`,
  delete: `<path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/><line x1="10" x2="10" y1="11" y2="17"/><line x1="14" x2="14" y1="11" y2="17"/>`,
  regen: `<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/>`,
  check: `<path d="M20 6 9 17l-5-5"/>`,
};

function icon(name, size = 14) {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${P[name]}</svg>`;
}

/// The action row's five — the family the whole app now speaks, rebuilt
/// from the same source (the copy-flash check reads the check's path).
const ICONS = {
  copy: icon("copy"),
  edit: icon("edit"),
  delete: icon("delete"),
  regen: icon("regen"),
  check: icon("check"),
};

// Code-block chrome — the llama.cpp webui's vocabulary: a header with the
// language label and a copy button. Code blocks render **live** while a
// stream is in flight, and the button copies whatever is on screen — an
// incomplete fence included; the copy grows with the code. Wiring lives in
// wireCodeCopy (the static path calls it once per message; the streaming
// path re-binds whenever the body re-renders).
marked.use({
  renderer: {
    code({ text, lang }) {
      const language = (lang || "").trim().split(/\s/)[0];
      return (
        `<div class="code-block">` +
        `<div class="code-head">` +
        `<span class="code-lang">${esc(language || "code")}</span>` +
        `<button class="msg-act code-copy" title="Copy code">${ICONS.copy}</button>` +
        `</div>` +
        `<pre><code${language ? ` class="language-${esc(language)}"` : ""}>${esc(text)}</code></pre>` +
        `</div>`
      );
    },
  },
});

/// Wire the code-block copy buttons under `root`: copy the block's text,
/// flash a check as the feedback. Called by the static path (renderMessage)
/// and by renderStream after every body re-render.
function wireCodeCopy(root) {
  root.querySelectorAll(".code-copy").forEach((btn) => {
    btn.onclick = (e) => {
      e.stopPropagation();
      const code = btn.closest(".code-block").querySelector("code");
      copyText(code.textContent);
      btn.innerHTML = ICONS.check;
      setTimeout(() => (btn.innerHTML = ICONS.copy), 1200);
    };
  });
}

let editing = null; // the message under edit (identity, not index)

function msgAction(m, i, act, btn) {
  const t = activeThread();
  if (!t) return;

  if (act === "copy") {
    copyText(fullResponse(m));
    btn.innerHTML = ICONS.check; // the flash IS the feedback — no toast
    setTimeout(() => (btn.innerHTML = ICONS.copy), 1200);
    return;
  }

  if (act === "edit") {
    if (streamCtl) return; // not mid-stream
    editing = m;
    renderChat();
    return;
  }

  if (act === "delete") {
    // Turn-scoped delete: a turn is the user message and the whole answer
    // after it — tool rounds included, because a tool result is part of the
    // answer, never a standalone fragment. The splice extends in BOTH
    // directions from the clicked message: back to its question, forward to
    // the next user. (The backward-only assistant delete left orphaned tool
    // results and a headless answer behind when clicked on a non-final
    // message of a tool turn — and an orphaned role:"tool" poisons the next
    // request's history.) Any delete in a turn removes the same turn.
    let start = i;
    let end = i;
    while (start > 0 && t.messages[start - 1].role !== "user") start--;
    while (end + 1 < t.messages.length && t.messages[end + 1].role !== "user") end++;
    t.messages.splice(start, end - start + 1);
    persistThreads();
    render();
    return;
  }

  if (act === "regen") regenerate();
}

/// Clipboard with the insecure-context fallback: LAN browsers are on plain
/// http, where navigator.clipboard doesn't exist — the same secure-context
/// family as crypto.randomUUID.
function copyText(text) {
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).catch(() => legacyCopy(text));
  } else {
    legacyCopy(text);
  }
}

function legacyCopy(text) {
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.style.position = "fixed";
  ta.style.opacity = "0";
  document.body.append(ta);
  ta.select();
  try {
    document.execCommand("copy");
  } catch {
    /* worst case: the user selects manually */
  }
  ta.remove();
}

const esc = (s) =>
  String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

// Assistant markdown is engine output, not trusted HTML: marked passes raw
// tags through, so sanitize before innerHTML — drop active elements and
// event-handler / javascript: attributes. (User messages go through esc().)
function sanitizeHTML(html) {
  if (typeof DOMParser === "undefined") {
    return html
      .replace(/<\/?(script|style|iframe|object|embed|form|link|meta|base)[^>]*>/gi, "")
      .replace(/\son\w+\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)/gi, "")
      .replace(/\s(href|src)\s*=\s*(["'])\s*javascript:[^"']*\2/gi, ' $1="#"');
  }
  const doc = new DOMParser().parseFromString(html, "text/html");
  doc.querySelectorAll("script, style, iframe, object, embed, form, link, meta, base").forEach((el) => el.remove());
  doc.querySelectorAll("*").forEach((el) => {
    [...el.attributes].forEach((attr) => {
      const name = attr.name.toLowerCase();
      if (name.startsWith("on")) el.removeAttribute(attr.name);
      else if ((name === "href" || name === "src" || name === "action") && /^\s*(javascript:|data:text\/html)/i.test(attr.value)) {
        el.setAttribute(attr.name, "#");
      }
    });
  });
  return doc.body.innerHTML;
}

/// One tool chip — the loop's window onto a call. The label is the name +
/// the first string argument (generic across tools); once the call has
/// run, the outcome rides on it: `isError`/`error`/`source` come off the
/// execute response. A `role:"tool"` result never renders, so the chip is
/// the only place a failure can show — without this a failed tool is
/// visible to the model alone. The title says where it ran and, on
/// failure, why (design §4.10: the response carries `source` so the chip
/// can say where a tool ran).
function toolChipInfo(c) {
  let first = "";
  try { first = Object.values(JSON.parse(c.arguments || "{}"))[0] ?? ""; } catch {}
  const failed = !!c.isError;
  const where = c.source ? ` · ${c.source}` : "";
  const title = failed
    ? `${c.name}${where} — failed: ${c.error || "tool failed"}`
    : `${c.name}${where}${first ? " — " + first : ""}`;
  const label = `${c.name}${first ? " · " + String(first).slice(0, 60) : ""}`;
  return { failed, title, label };
}

function toolChipHTML(c) {
  const i = toolChipInfo(c);
  return `<div class="tool-chip${i.failed ? " failed" : ""}" title="${esc(i.title)}">${icon("search")}${esc(i.label)}${i.failed ? ` · ${icon("warning", 12)} failed` : ""}</div>`;
}

/// One message's innards: role line, thinking block, body, error, stats,
/// action row. Shared by the static renderer and the streaming view.
/// `opts.static` gates the action row (the streaming view passes nothing —
/// the live message is still being written); `opts.last` gates regenerate.
function msgHTML(m, isUser, opts) {
  opts = opts || {};
  const parts = [];

  // Role line — assistant only. A user message is self-evident (the
  // right-aligned bubble says so), and the "you" label made it look like a
  // form field.
  if (!isUser) {
    const role =
      m.engine && m.model
        ? `${esc(m.engine)} · ${esc(m.model)}`
        : "assistant";
    parts.push(`<div class="msg-role">${role}</div>`);
  }

  if (!isUser && m.reasoning) {
    const open = !!m.thinkingOpen;
    parts.push(
      `<div class="thinking">` +
        `<div class="thinking-head">◦ thought · ${estTokens(m.reasoning)} tokens ${open ? "▾" : "▸"}</div>` +
        (open ? `<div class="thinking-body">${esc(m.reasoning)}</div>` : "") +
        `</div>`,
    );
  }

  if (!isUser && m.toolCalls?.length) {
    for (const c of m.toolCalls) parts.push(toolChipHTML(c));
  }
  if (isUser || m.stub) {
    parts.push(`<div class="msg-body">${esc(m.content)}</div>`);
  } else if (m.content) {
    parts.push(`<div class="msg-body">${sanitizeHTML(marked.parse(m.content))}</div>`);
  }

  if (m.error) parts.push(`<div class="msg-error">${icon("warning", 14)} ${esc(m.error)}</div>`);
  if (m.timings || m.usage) {
    const stats = statsLine(m);
    if (stats) parts.push(`<div class="stats">${esc(stats)}</div>`);
  }

  if (opts.static && (isUser || opts.turnEnd !== false) && (m.content || m.error || m.reasoning)) {
    const act = (name, title) =>
      `<button class="msg-act" data-act="${name}" title="${title}">${ICONS[name]}</button>`;
    let acts = `<div class="msg-actions">`;
    acts += act("copy", "Copy");
    if (isUser) acts += act("edit", "Edit & resend");
    acts += act("delete", "Delete turn");
    // Regen rides the last message of *any* role (§4.8): a thread that
    // ends on its question — the answer deleted — offers the re-roll, and
    // regenerate() already re-sends the last user message. The button
    // used to live on the assistant alone, leaving a standing question
    // no way back but a no-op edit & resend.
    if (opts.last) acts += act("regen", "Regenerate");
    acts += `</div>`;
    parts.push(acts);
  }
  return parts.join("");
}

/// The engines report their own speeds — no client-side computation (§4.6).
/// Plus the usage chunk when the engine sent one: `ctx <prompt>+<completion>`
/// — context in/out in tokens, engine-reported, never estimated.
function statsLine(m) {
  const t = m.timings || {};
  const bits = [];
  if (t.predicted_per_second) bits.push(`${t.predicted_per_second.toFixed(1)} tok/s`);
  if (t.prompt_per_second) bits.push(`prompt ${t.prompt_per_second.toFixed(0)} t/s`);
  if (t.cache_n != null) bits.push(`cache ${t.cache_n}`);
  if (t.draft_n != null && t.draft_n_accepted != null)
    bits.push(`draft ${t.draft_n_accepted}/${t.draft_n}`);
  const u = m.usage;
  if (u && (u.prompt_tokens != null || u.completion_tokens != null)) {
    bits.push(`ctx ${fmtTok(u.prompt_tokens ?? 0)}+${fmtTok(u.completion_tokens ?? 0)}`);
  }
  return bits.join(" · ");
}

/// Token counts for the stats line: 4213 → "4.2k".
function fmtTok(n) {
  return n >= 1000 ? `${(n / 1000).toFixed(1).replace(/\.0$/, "")}k` : String(n);
}

/// The full response as one text — the thought and the answer. Copy is for
/// the *message*, not for whatever fragment is visible: a reply stopped
/// mid-thought has reasoning and an empty body, and copy must not hand back
/// an empty string. Thought first, blank line, answer.
function fullResponse(m) {
  return [m.reasoning, m.content]
    .filter((s) => s && s.trim())
    .join("\n\n");
}

/// A rough token estimate for the thought summary (engments don't report
/// reasoning-token counts; chars/4 is the classic approximation).
function estTokens(s) {
  const n = Math.ceil(s.length / 4);
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : `${n}`;
}

function scrollBottom() {
  $messages.scrollTop = $messages.scrollHeight;
}

// Scroll position ownership: a `scroll` listener tracks whether the reader
// is at the bottom, so a swap can't guess from a mid-event value. Our own
// programmatic scroll sets `programmaticScroll` so the listener doesn't
// misread it. The flag is the single source of truth for follow-on-stream.
const STICK_PX = 120; // within this of the bottom, the reader is "pinned"
function distanceFromBottom() {
  return $messages.scrollHeight - $messages.scrollTop - $messages.clientHeight;
}
let stickToBottom = true;
let programmaticScroll = false;
$messages.addEventListener("scroll", () => {
  if (programmaticScroll) {
    programmaticScroll = false;
    return;
  }
  stickToBottom = distanceFromBottom() < STICK_PX;
});

/// Scroll only if the reader is still pinned to the bottom — don't yank
/// someone reading history back to the newest token.
function autoScroll() {
  if (stickToBottom) $messages.scrollTop = $messages.scrollHeight;
}

// ── send / stream (3.3) ───────────────────────────────────────────────
//
// fetch → ReadableStream → SSE in the browser (the relay is a pure pipe).
// Thinking streams live and expanded; the first content delta auto-collapses
// it. Stop = AbortController: the browser hangs up, the relay's next write
// hits EPIPE, the engine stops generating. No cancel plumbing anywhere.

const $input = document.getElementById("input");
const $send = document.getElementById("send");

// The effort knob at the moment of use (§4.5): the thought block is the
// early-warning system, effort is the budget dial — the two dials of the
// thinking story, at the same distance. Thread-scoped by nature (the
// composer belongs to this thread); the drawer reads the same field —
// one source, no drift. The value refreshes in renderChat, so it follows
// the thread like everything else; a change mid-stream lands on the next
// request, which is exactly the derailment-recovery case.
const $effort = document.getElementById("composer-effort");
$effort.onchange = () => {
  const t = activeThread();
  if (!t) return;
  t.settings = { ...(t.settings || {}), reasoning_effort: $effort.value };
  persistThreads();
};

let streamCtl = null; // AbortController while a stream is live
let streamMsg = null; // the live assistant message object
let streamNode = null; // its DOM node
let streamStreaming = false; // true while a stream is being rendered
let streamBodyNode = null; // the body node renderStream owns
let bodyPrev = null; // last rendered body text (for the diff)
let streamThread = null; // the thread the live stream belongs to
let rafPending = false;

// Open streams are keyed by thread id: switching chats never kills a
// stream, it just detaches the renderer — and the stream badge on the
// sidebar / tab strip lets you hop back. One stream at a time (send is
// gated per thread), but the registry makes the ownership explicit.
const streamRegistry = new Map(); // threadId -> {reply, engine, model}

async function send() {
  if (streamCtl) return; // streaming — the button is stop now
  const text = $input.value.trim();
  if (!text) return;
  const reason = sendBlockReason();
  if (reason) {
    flashPicker();
    return; // cold/registry/unknown/no-selection — load it on purpose
  }
  const t = ensureSession(); // typing from a cold browser just works
  // The attached memories bake in here — each becomes a `[memory: title]`
  // block at the head of the text, part of the message from send on: tool
  // rounds, follow-ups and regenerate all carry it, because it *is* the
  // message now. The block is the record — no separate chip, no pointer;
  // editing the library later affects future attachments, not this one.
  t.messages.push({ role: "user", content: bakeMemories(text), ts: Date.now() });
  if (t.title === "New chat") {
    t.title = text.slice(0, 48) + (text.length > 48 ? "…" : "");
  }
  $input.value = "";
  updatePasteChip(); // clears any paste chip (and autosizes)
  dispatch(t);
}

/// Regenerate (§4.8): drop everything after the last user message and
/// re-dispatch. The user message stays; the answer is re-rolled.
function regenerate() {
  if (streamCtl) return;
  if (sendBlockReason()) {
    flashPicker();
    return; // same gate as send — dispatch would 404 otherwise
  }

  const t = activeThread();
  if (!t || !t.messages.length) return;
  let i = t.messages.length - 1;
  while (i >= 0 && t.messages[i].role !== "user") i--;
  if (i < 0) return;
  t.messages.length = i + 1;
  persistThreads();
  dispatch(t);
}

/// The stream half: push the assistant slot, render, fetch, consume.
/// Both send() and regenerate() land here. With tools (§4.10): fetch the
/// engine's definitions, attach them, and when a round ends in tool_calls,
/// execute each call via /tool-execute, append the results as role:"tool"
/// messages, and re-send — capped at 8 rounds; Stop aborts the whole loop.
let toolsCache = {};

/// Drop every cached tool list. The cache key is engine + query — the
/// token isn't in it — so a 401 miss would outlive a token correction and
/// keep the drawer (and dispatch) tool-less until the query changed. Every
/// place a token gets saved clears it.
function clearToolsCache() {
  toolsCache = {};
}

/// The builtin tool config riding on the tool endpoints (§4.10): the
/// SearXNG URL, the fetch cap, and the decision map — **per engine**:
/// `{engine: {capability: source}}`, capability `search`|`fetch`, source
/// `engine`|`switchchat`. The request wins over engines.json. The map is
/// the user's decision about *which source does each capability on this
/// engine* — it shapes the list the chat sees (the winner's definition);
/// execution follows the name. Scoping to the engine is free: both tool
/// endpoints already name it, so the map arrives pre-scoped in the query.
function toolQuery(engine) {
  const s = state.settings;
  const p = new URLSearchParams();
  const url = (s.searxng_url || "").trim();
  if (url) p.set("search_url", url);
  if (s.fetch_max) p.set("fetch_max", String(s.fetch_max));
  const ovr = s.tool_overrides?.[engine] || {};
  const ov = Object.entries(ovr).filter(([, k]) => k);
  if (ov.length) p.set("overrides", ov.map(([n, k]) => `${n}:${k}`).join(","));
  const qs = p.toString();
  return qs ? `?${qs}` : "";
}

async function fetchTools(engine) {
  // Cache key: engine + the whole query — the list depends on the armed
  // url (search gating) AND on the per-engine decisions (which source wins
  // each capability).
  const ck = `${engine}|${toolQuery(engine)}`;
  if (toolsCache[ck]) return toolsCache[ck];
  const miss = { engine, source: "", tools: [], plane: [], search_armed: false };
  try {
    const res = await fetch(`/api/engines/${encodeURIComponent(engine)}/tools${toolQuery(engine)}`, { headers: authHeaders() });
    if (!res.ok) return (toolsCache[ck] = miss);
    const v = await res.json();
    return (toolsCache[ck] = {
      engine: v.engine || engine,
      source: v.source || "",
      tools: v.tools || [],
      plane: v.plane || [],
      search_armed: !!v.search_armed,
    });
  } catch {
    return (toolsCache[ck] = miss);
  }
}

function historyFor(t, reply, s) {
  const history = t.messages
    .filter((m) => !m.stub && m !== reply)
    .map((m) => {
      if (m.role === "tool") return { role: "tool", tool_call_id: m.tool_call_id, content: m.content };
      const out = { role: m.role, content: m.content || "" };
      if (m.toolCalls?.length) {
        out.tool_calls = m.toolCalls.map((c) => ({ id: c.id, type: "function", function: { name: c.name, arguments: c.arguments } }));
      }
      return out;
    });
  const sys = (t.settings?.system_prompt ?? s.system_prompt) || "";
  if (sys.trim()) history.unshift({ role: "system", content: sys.trim() });
  return history;
}

function paramsFor(t, s) {
  const o = t.settings || {};
  const params = {};
  const temp = o.temperature ?? s.temperature;
  const max = o.max_tokens ?? s.max_tokens;
  const effort = o.reasoning_effort ?? s.reasoning_effort;
  if (temp) params.temperature = Number(temp);
  if (max) params.max_tokens = Number(max);
  if (effort) params.reasoning_effort = effort;
  return params;
}

async function dispatch(t) {
  const ctl = new AbortController();
  streamCtl = ctl;
  setSendStreaming(true);
  const s = state.settings;
  const tv = await fetchTools(t.engine);
  const tools = tv.tools;
  let rounds = 0;
  let lastReply = null;
  try {
    for (; rounds < 8; rounds++) {
      const reply = {
        role: "assistant", content: "", reasoning: "",
        thinkingOpen: false, thinkingTouched: false,
        engine: t.engine, model: t.model, ts: Date.now(),
        timings: null, toolCalls: [],
        finishReason: null, usage: null,
      };
      lastReply = reply;
      t.messages.push(reply);
      persistThreads();
      render();
      streamMsg = reply;
      streamThread = t;
      streamNode = null;
      bodyPrev = null;
      streamBodyNode = null;
      streamStreaming = true;
      streamRegistry.set(t.id, { reply, engine: t.engine, model: t.model });
      const body = JSON.stringify({
        engine: t.engine, model: t.model,
        messages: historyFor(t, reply, s),
        params: paramsFor(t, s),
        // §4.6: ask the engine for a final `usage` chunk — context counts
        // come from the engine, never estimated client-side. Engines that
        // don't know the field ignore it; the stats line just stays quiet.
        stream_options: { include_usage: true },
        ...(tools.length ? { tools } : {}),
      });
      let res = await fetch("/api/chat", {
        method: "POST", headers: { ...authHeaders(), "Content-Type": "application/json" },
        body, signal: ctl.signal,
      });
      if (res.status === 401) {
        const token = await askToken();
        if (token !== null && token.trim()) {
          state.settings.token = token.trim();
          persistSettings();
          clearToolsCache();
          res = await fetch("/api/chat", { method: "POST", headers: { ...authHeaders(), "Content-Type": "application/json" }, body, signal: ctl.signal });
        }
      }
      if (!res.ok) {
        const txt = await res.text();
        let msg = txt;
        try { msg = JSON.parse(txt).error || txt; } catch {}
        reply.error = msg;
        break;
      }
      const sawDone = await consumeSSE(res.body, reply);
      // Stream integrity (§4.6): the reader ending cleanly proves nothing —
      // an engine that dies mid-reply looks identical from the browser. The
      // finish_reason / [DONE] witnesses are the only evidence a reply ran
      // to completion; without them the message says so itself.
      const note = truncationNote(reply, sawDone);
      if (note && !reply.error) reply.error = note;
      if (!reply.toolCalls.length) break;
      // Execute each call through the resolver, then loop back.
      for (const call of reply.toolCalls) {
        let args = {};
        try { args = JSON.parse(call.arguments || "{}"); } catch {}
        let result = { content: "tool failed", is_error: true };
        const exBody = JSON.stringify({ tool: call.name, arguments: args });
        try {
          const exUrl = `/api/engines/${encodeURIComponent(t.engine)}/tool-execute${toolQuery(t.engine)}`;
          let r = await fetch(exUrl, {
            method: "POST", headers: { ...authHeaders(), "Content-Type": "application/json" },
            body: exBody, signal: ctl.signal,
          });
          // Same 401 recovery as the chat send — a token corrected between
          // rounds must not silently turn every tool call into "tool failed".
          if (r.status === 401) {
            const token = await askToken();
            if (token !== null && token.trim()) {
              state.settings.token = token.trim();
              persistSettings();
              clearToolsCache();
              r = await fetch(exUrl, { method: "POST", headers: { ...authHeaders(), "Content-Type": "application/json" }, body: exBody, signal: ctl.signal });
            }
          }
          if (r.ok) {
            result = await r.json();
          } else {
            let why = "";
            try { why = (await r.text()).trim(); } catch {}
            try { why = JSON.parse(why).error || why; } catch {}
            result = { content: why || `tool-execute failed (HTTP ${r.status})`, is_error: true };
          }
        } catch (e) { if (e.name === "AbortError") throw e; }
        // The outcome rides on the call — the chip is the loop's window.
        // A role:"tool" result message never renders, so a failure the
        // model sees and the user doesn't is a failure without a face:
        // isError/error go on the call and the chip wears them; source
        // says where it ran.
        call.isError = !!result.is_error;
        call.error = result.is_error ? result.content || "tool failed" : null;
        call.source = result.source || null;
        t.messages.push({ role: "tool", tool_call_id: call.id, name: call.name, content: result.content, ts: Date.now() });
        persistThreads();
        render();
      }
    }
    // The cap is an exit like any other — say so. Eight rounds in and the
    // last reply still asked for tools: the loop ran out, not the model.
    if (rounds >= 8 && lastReply && lastReply.toolCalls?.length && !lastReply.error) {
      lastReply.error = "stopped at the 8-round tool cap — the model kept asking for tools";
    }
  } catch (e) {
    if (e.name !== "AbortError" && streamMsg) streamMsg.error = String(e.message || e);
  } finally {
    finalizeStream();
  }
}

async function consumeSSE(body, reply) {
  // Returns true iff the stream ended with `data: [DONE]` — a clean end the
  // engine itself announced. A reader that merely hits EOF proves nothing
  // (that's exactly how a dead engine used to look).
  const reader = body.getReader();
  const dec = new TextDecoder();
  let buf = "";
  let sawDone = false;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    buf += dec.decode(value, { stream: true });
    let idx;
    while ((idx = buf.indexOf("\n\n")) !== -1) {
      if (handleSSEEvent(buf.slice(0, idx), reply)) sawDone = true;
      buf = buf.slice(idx + 2);
    }
  }
  if (buf.trim() && handleSSEEvent(buf, reply)) sawDone = true;
  return sawDone;
}

/// Pure inspection — parse to look, never to rebuild (§6 discipline).
/// Returns true if the event carried `[DONE]`.
function handleSSEEvent(event, reply) {
  let sawDone = false;
  for (const raw of event.split("\n")) {
    const line = raw.trim();
    if (!line.startsWith("data:")) continue;
    const payload = line.slice(5).trim();
    if (!payload) continue;
    if (payload === "[DONE]") {
      sawDone = true;
      continue;
    }
    let chunk;
    try {
      chunk = JSON.parse(payload);
    } catch {
      continue;
    }
    const delta = (chunk.choices && chunk.choices[0] && chunk.choices[0].delta) || {};
    if (typeof delta.reasoning_content === "string" && delta.reasoning_content) {
      reply.reasoning += delta.reasoning_content;
      // live + expanded while reasoning, until the answer starts
      if (!reply.thinkingTouched && !reply.content) reply.thinkingOpen = true;
    }
    if (typeof delta.content === "string" && delta.content) {
      if (!reply.content && reply.reasoning && !reply.thinkingTouched) {
        reply.thinkingOpen = false; // auto-collapse on answer
      }
      reply.content += delta.content;
    }
    if (chunk.timings) reply.timings = chunk.timings;
    // §4.6: the usage chunk rides the same stream (empty choices).
    if (chunk.usage) reply.usage = chunk.usage;
    // §4.10: incremental tool_calls — id+name first, argument fragments
    // by index, accumulated here (pure half, node-testable).
    if (chunk.choices?.[0]?.finish_reason) reply.finishReason = chunk.choices[0].finish_reason;
    if (Array.isArray(delta.tool_calls)) {
      for (const tc of delta.tool_calls) {
        const idx = typeof tc.index === "number" ? tc.index : reply.toolCalls.length;
        if (!reply.toolCalls[idx]) reply.toolCalls[idx] = { id: "", name: "", arguments: "" };
        if (tc.id) reply.toolCalls[idx].id = tc.id;
        if (tc.function?.name) reply.toolCalls[idx].name += tc.function.name;
        if (tc.function?.arguments) reply.toolCalls[idx].arguments += tc.function.arguments;
      }
    }
    if (chunk.choices?.[0]?.finish_reason === "tool_calls") reply.toolCallFinish = true;
  }
  scheduleStreamRender();
  return sawDone;
}

/// Stream integrity (§4.6): why did this reply stop? Pure — the webcheck
/// feeds it canned replies. `sawDone` is consumeSSE's witness that the
/// engine itself announced `[DONE]`.
///
/// - No `[DONE]` and no error already → the connection died mid-reply
///   (engine crash/restart, relay gone) — said even when nothing was
///   produced: a stream that dies before the first token is the same "chat
///   just stops" with an emptier witness (the old `produced` gate kept it
///   quiet exactly when there was least to go on).
/// - `finish_reason: "length"` → max_tokens ate the budget (a reasoning
///   model can burn all of it on thinking). Say so, with the lever.
/// - `finish_reason: "tool_calls"` with no calls → the engine ended the
///   reply asking for a tool, but no tool call arrived in the deltas —
///   the loop would break in silence. (A tool round that *delivered* its
///   calls is a normal round end — nothing to say.)
/// - Everything else ("stop", a delivered tool round, an abort that
///   already carries reply.error) → nothing to say.
function truncationNote(reply, sawDone) {
  if (!sawDone && !reply.error) {
    return "stream ended early — the engine or the connection dropped mid-reply";
  }
  if (reply.finishReason === "length") {
    return "stopped at max_tokens — raise max_tokens to let it continue";
  }
  if (reply.finishReason === "tool_calls" && !reply.toolCalls?.length) {
    return "the engine asked for a tool but no tool call arrived in the stream";
  }
  return null;
}

function scheduleStreamRender() {
  if (rafPending) return;
  rafPending = true;
  requestAnimationFrame(() => {
    rafPending = false;
    renderStream();
  });
}

/// Re-render only the streaming message — the thread stays put.
///
/// The static parts (role line, thought head, chips) keep their nodes; only
/// the body is rebuilt — and the body is **markdown**, re-rendered per
/// frame. The wall of raw text until finalize was the least readable minute
/// of a stream. The old cost worries are answered where they came from: the
/// parse is per *frame* (rAF-coalesced) and only when the content changed,
/// not per chunk and not whole-message — marked + sanitize over a few KB is
/// sub-millisecond. The scroll is the pin logic below's job alone, and
/// .msg-body opts out of native scroll anchoring (overflow-anchor: none) so
/// the swap can't fight it. An unclosed ``` fence renders as an open code
/// block: code appears as it streams.

function renderStream() {
  // The stream's thread owns the renderer. If we switched chats mid-stream,
  // the reply keeps accumulating (the reply object is shared) but the
  // render targets only the active thread's message node — never the last
  // element of another thread.
  if (streamThread && streamThread.id !== state.activeId) return;
  if (!streamNode) streamNode = $messages.lastElementChild;
  if (!streamNode || !streamMsg) return;
  const reply = streamMsg;

  // Pinned-ness is decided *before* this frame grows the body: growth
  // alone pushes a bottom reader away from the bottom, and a user scroll
  // may not have fired its scroll event yet (the listener's flag can
  // still be stale-true). scrollTop itself is current, so read the
  // distance now — not the flag — or the next token yanks the reader
  // back to the bottom.
  const wasPinned = stickToBottom && distanceFromBottom() < STICK_PX;

  // ── thought head (text only; toggle handler bound once) ──
  let head = streamNode.querySelector(".thinking-head");
  if (!head && reply.reasoning) {
    const box = document.createElement("div");
    box.className = "thinking";
    box.innerHTML = `<div class="thinking-head"></div>`;
    streamNode.insertBefore(box, streamNode.firstChild);
    head = box.querySelector(".thinking-head");
    head.onclick = () => {
      reply.thinkingOpen = !reply.thinkingOpen;
      reply.thinkingTouched = true; // a manual choice wins over auto
      renderStream();
    };
  }
  if (head) {
    head.textContent = `◦ thought · ${estTokens(reply.reasoning)} tokens ${reply.thinkingOpen ? "▾" : "▸"}`;
    let body = streamNode.querySelector(".thinking-body");
    if (reply.thinkingOpen) {
      if (!body) {
        body = document.createElement("div");
        body.className = "thinking-body";
        head.after(body);
      }
      body.textContent = reply.reasoning;
    } else if (body) {
      body.remove();
    }
  }

  // ── tool chips (append-only during a stream) ──
  const chips = [...streamNode.querySelectorAll(".tool-chip")];
  for (let i = 0; i < (reply.toolCalls?.length || 0); i++) {
    const c = reply.toolCalls[i];
    const info = toolChipInfo(c);
    const html = `${icon("search")}${esc(info.label)}${info.failed ? ` · ${icon("warning", 12)} failed` : ""}`;
    if (!chips[i]) {
      const chip = document.createElement("div");
      chip.className = "tool-chip" + (info.failed ? " failed" : "");
      chip.dataset.label = info.label;
      chip.innerHTML = html;
      chip.title = info.title;
      streamNode.insertBefore(chip, streamNode.querySelector(".msg-body") || null);
      chips.push(chip);
    } else if (chips[i].dataset.label !== info.label) {
      chips[i].dataset.label = info.label;
      chips[i].innerHTML = html;
      chips[i].title = info.title;
      chips[i].className = "tool-chip" + (info.failed ? " failed" : "");
    }
  }

  // ── body: one persistent node, markdown re-rendered per frame ──
  if (!streamBodyNode) {
    streamBodyNode = document.createElement("div");
    streamBodyNode.className = "msg-body";
    streamNode.appendChild(streamBodyNode);
  }
  if (reply.content !== bodyPrev) {
    streamBodyNode.innerHTML = sanitizeHTML(marked.parse(reply.content));
    wireCodeCopy(streamBodyNode);
    bodyPrev = reply.content;
  }

  // ── error + stats ──
  let errNode = streamNode.querySelector(".msg-error");
  if (reply.error && !errNode) {
    errNode = document.createElement("div");
    errNode.className = "msg-error";
    streamNode.appendChild(errNode);
  }
  if (errNode) errNode.innerHTML = `${icon("warning", 14)} ${esc(reply.error)}`;
  let statsNode = streamNode.querySelector(".stats");
  if ((reply.timings || reply.usage) && !statsNode) {
    statsNode = document.createElement("div");
    statsNode.className = "stats";
    streamNode.appendChild(statsNode);
  }
  if (statsNode) statsNode.textContent = statsLine(reply);

  // ── scroll: follow only if pinned *before* this frame grew the body ──
  // The flag is set only when we actually scroll: set on every frame, it
  // swallowed the next user scroll event, stickToBottom stayed true, and
  // the next token yanked the reader back to the bottom — the stutter.
  if (wasPinned && !streamNode.matches(":hover") && distanceFromBottom() > 0) {
    programmaticScroll = true;
    $messages.scrollTop = $messages.scrollHeight;
  }
}

function finalizeStream() {
  streamCtl = null;
  streamNode = null;
  streamMsg = null;
  streamBodyNode = null;
  bodyPrev = null;
  streamStreaming = false;
  if (streamThread) streamRegistry.delete(streamThread.id);
  streamThread = null;
  setSendStreaming(false);
  render();
  persistThreads(); // the reply (or its partial) is in the thread now
  render();
  updateSendButton();
}

function setSendStreaming(on) {
  $send.classList.toggle("streaming", on);
  $send.innerHTML = icon(on ? "square" : "arrowUp", 16);
  $send.title = on ? "Stop" : "Send";
}

function flashPicker() {
  const btn = $picker.firstElementChild;
  if (!btn) return;
  btn.classList.add("flash");
  setTimeout(() => btn.classList.remove("flash"), 1000);
}

function autosize() {
  $input.style.height = "auto";
  $input.style.height = Math.min($input.scrollHeight, window.innerHeight * 0.4) + "px";
}

// ── the paste chip ───────────────────────────────────────────────────────
//
// The box grows with what you paste — same rule as typing, same 40vh cap —
// because the intuitive default is to *see* the text you just pasted. Past
// the threshold and the chip appears above the composer, counting the
// characters and offering collapse/expand: the chip is the **control**, not
// a curtain. Collapse is the owner's click, not the app's guess (llama.cpp's
// pasteLongTextToFileLen collapsed on paste automatically; the owner called
// it — a multi-line paste landed as one line). A fresh paste re-expands,
// even over a manual collapse: new text means "show me this". The send path
// never changes — all of this is display-only.

const PASTE_COLLAPSE_LEN = 600;
let pasteCollapsed = false;
const $composerWrap = document.getElementById("composer-wrap");

function updatePasteChip() {
  const len = $input.value.length;
  let chip = document.getElementById("paste-chip");
  if (len <= PASTE_COLLAPSE_LEN) {
    pasteCollapsed = false;
    if (chip) chip.remove();
    $input.classList.remove("pasted");
    autosize();
    return;
  }
  if (!chip) {
    chip = document.createElement("div");
    chip.id = "paste-chip";
    $composerWrap.insertBefore(chip, $composerWrap.firstChild);
    chip.addEventListener("click", (e) => {
      const btn = e.target.closest("button");
      if (!btn) return;
      pasteCollapsed = btn.dataset.act === "collapse";
      updatePasteChip();
    });
  }
  chip.innerHTML =
    `<span>${icon("paperclip")} pasted text · ${len} chars</span>` +
    (pasteCollapsed
      ? `<button data-act="expand">expand</button>`
      : `<button data-act="collapse">collapse</button>`);
  $input.classList.toggle("pasted", pasteCollapsed);
  autosize();
}

$input.addEventListener("paste", (e) => {
  const cd = e.clipboardData || window.clipboardData;
  const text = cd ? cd.getData("text") : "";
  if (text.length > PASTE_COLLAPSE_LEN) {
    pasteCollapsed = false; // a fresh paste re-expands; the chip stays as the control
    requestAnimationFrame(updatePasteChip); // after the paste lands
  }
});
$input.addEventListener("input", updatePasteChip);

$input.addEventListener("input", autosize);
$input.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    send();
  }
});
$send.onclick = () => {
  if (streamCtl) streamCtl.abort();
  else send();
};

// ── chrome ────────────────────────────────────────────────────────────────

document.getElementById("new-session").onclick = newSession;

document.getElementById("theme-toggle").onclick = () => {
  state.settings.theme = state.settings.theme === "dark" ? "light" : "dark";
  persistSettings();
  render();
};

// ── picker (3.2) ──────────────────────────────────────────────────────────
//
// Grouped engine+model dropdown. The discipline: **selection is inert** —
// picking a model sets the thread's target for the next send. It starts
// nothing, loads nothing. (The switch-gate popup, 3.5, is the one exception
// by design.)
//
// …and **send requires an active selection**: `served`/`loaded`/`resident`
// only. A cold or registry model is loaded/swapped on purpose — from the
// settings section — never by accident via a chat send. The send button
// disables with a reason.

const $picker = document.getElementById("picker");
let catalog = null; // last /api/engines payload
let catalogError = null; // "unauthorized" / "error NNN" / null
let pickerOpen = false;

const ACTIVE_STATES = ["served", "loaded", "resident"];

/// The selected model's state, or why we can't tell:
/// null = nothing selected · "unknown" = not in the catalog
/// "down" = engine stopped · else the model's state string.
function selectedModelState() {
  const t = activeThread();
  if (!t || !t.engine || !t.model) return null;
  if (!catalog) return "unknown";
  const e = catalog.engines.find((x) => x.name === t.engine);
  if (!e) return "unknown";
  if (!e.up) return "down";
  const m = e.models.find((x) => x.id === t.model);
  return m ? m.state : "unknown";
}

const SENDABLE = ACTIVE_STATES;

function sendBlockReason() {
  if (engineOp && engineOp.swap)
    return "engine is switching — waiting for the announcement";
  const st = selectedModelState();
  if (st === null) return "select a model first";
  if (st === "unknown") return "model state unknown — open the picker to refresh";
  if (st === "down") return "engine stopped — start it from settings (⚙)";
  if (st === "cold") return "model is cold — load it from settings (⚙)";
  if (st === "registry") return "model not served — pick it to raise the switch-gate";
  return null; // sendable
}

function authHeaders() {
  return state.settings.token
    ? { Authorization: "Bearer " + state.settings.token }
    : {};
}

async function fetchCatalog(retryOn401 = true) {
  let res;
  try {
    res = await fetch("/api/engines", { headers: authHeaders() });
  } catch {
    catalog = null;
    catalogError = "server unreachable";
    renderPicker();
    return;
  }
  if (res.status === 401 && retryOn401) {
    const token = await askToken();
    if (token !== null && token.trim()) {
      state.settings.token = token.trim();
      persistSettings();
      return fetchCatalog(false);
    }
  }
  if (!res.ok) {
    catalog = null;
    catalogError =
      res.status === 401
        ? "unauthorized — ⟳ refresh to re-enter the token (cat ~/.config/switchchat/token on the server)"
        : `error ${res.status}`;
    renderPicker();
    return;
  }
  catalog = await res.json();
  catalogError = null;
  renderPicker();
}

function dot(on) {
  const d = document.createElement("span");
  d.className = "dot " + (on ? "on" : "off");
  return d;
}

function pickerLabel() {
  const t = activeThread();
  if (t && t.engine && t.model) return `${t.engine} · ${t.model}`;
  return "select model…";
}

function renderPicker() {
  $picker.textContent = "";
  const btn = document.createElement("button");
  btn.className = "picker-btn";
  btn.textContent = (pickerOpen ? "▴ " : "▾ ") + pickerLabel();
  btn.onclick = (e) => {
    // stopPropagation: renderPicker() below replaces this button, so the
    // click would bubble to the document listener with a *detached* target —
    // contains() fails, and the panel closes the instant it opens.
    e.stopPropagation();
    pickerOpen = !pickerOpen;
    if (pickerOpen) fetchCatalog(); // refresh on open — dots are cheap
    renderPicker();
  };
  // Visible refresh, without opening the panel: the send-gate runs on the
  // catalog, so freshness matters even when nothing is open.
  const refresh = document.createElement("button");
  refresh.className = "icon-btn picker-refresh";
  refresh.innerHTML = icon("regen", 14);
  refresh.title = "Refresh engines";
  refresh.onclick = (e) => {
    e.stopPropagation();
    fetchCatalog();
  };
  $picker.append(btn, refresh);
  if (pickerOpen) $picker.append(pickerPanel());
  updateSendButton();
  // The settings modal's engine cards ride the same catalog — keep them
  // fresh while it's open (renderSetEngines is a no-op cost when closed).
  if (!$settings.hidden) renderSetEngines();
}

/// The send button: live only when the selection is sendable (or a stream
/// is running — then it's the stop button, always live).
function updateSendButton() {
  // While streaming the button is the stop control — it stays enabled.
  if (streamCtl) {
    $send.disabled = false;
    return;
  }
  const reason = sendBlockReason();
  $send.disabled = reason !== null;
  $send.title = reason || "Send";
}

function pickerPanel() {
  const panel = document.createElement("div");
  panel.className = "picker-panel";

  if (!catalog) {
    panel.append(panelNote(catalogError || "engines unavailable"));
    panel.append(refreshRow());
    return panel;
  }

  for (const e of catalog.engines) {
    const group = document.createElement("div");
    group.className = "pgroup";

    const head = document.createElement("div");
    head.className = "pgroup-head";
    const name = document.createElement("span");
    name.textContent = `${e.name}  :${e.port}`;
    const count = document.createElement("span");
    count.className = "pgroup-count";
    count.textContent = e.up ? `${e.models.length} model(s)` : "down";
    head.append(dot(e.up), name, count);
    group.append(head);

    if (!e.up) group.append(panelNote("engine stopped — start it to populate"));

    const t = activeThread();
    for (const m of e.models) {
      const selected = t && t.engine === e.name && t.model === m.id;
      const row = document.createElement("div");
      row.className =
        "pmodel" +
        (selected ? " selected" : "") +
        (e.up || m.registry_key ? "" : " disabled");
      row.title = m.id;
      row.append(
        dot(ACTIVE_STATES.includes(m.state)),
        modelLabel(m.id),
      );
      if (selected) {
        const check = document.createElement("span");
        check.className = "pmodel-check";
        check.innerHTML = icon("check", 12);
        row.append(check);
      }
      // Copy the model id — the name that rides the request, the name the
      // engine announces by. Hover-revealed like the session actions; the
      // flash IS the feedback (no toast); stopPropagation so copying a
      // name doesn't also pick the model.
      const copy = document.createElement("button");
      copy.className = "icon-btn pmodel-copy";
      copy.title = "Copy model name";
      copy.innerHTML = icon("copy", 12);
      copy.onclick = (ev) => {
        ev.stopPropagation();
        copyText(m.id);
        copy.innerHTML = icon("check", 12);
        setTimeout(() => (copy.innerHTML = icon("copy", 12)), 1200);
      };
      row.append(copy);
      // Registry rows gate even on a stopped engine (§4.3: "Start SPLASH
      // with X?"); everything else needs the engine up.
      if (e.up || m.registry_key) {
        row.onclick = () => pickModel(e, m);
      }
      group.append(row);
    }
    panel.append(group);
  }
  panel.append(refreshRow());
  return panel;
}

function modelLabel(id) {
  const s = document.createElement("span");
  s.className = "pmodel-id";
  s.textContent = id;
  return s;
}

function panelNote(text) {
  const n = document.createElement("div");
  n.className = "panel-note";
  n.textContent = text;
  return n;
}

function refreshRow() {
  const row = document.createElement("div");
  row.className = "refresh-row";
  const btn = document.createElement("button");
  btn.className = "icon-btn";
  btn.innerHTML = icon("regen", 14) + " refresh";
  btn.onclick = (e) => {
    e.stopPropagation(); // same detached-target trap as the picker button
    fetchCatalog();
  };
  row.append(btn);
  return row;
}

/// One click on a model row: apply the selection — or, for Splash registry
/// entries, raise the switch-gate (§4.3). Selection is inert; the gate is
/// the one intentional exception.
function pickModel(engine, m) {
  // Already served/loaded → selection only, no swap gate (§4.3: the gate
  // is for *changing* what's served, not for re-picking what's there).
  const alreadyActive = ACTIVE_STATES.includes(m.state);
  if (m.registry_key && !alreadyActive) {
    gatePending = {
      engine: engine.name,
      model: m.id,
      key: m.registry_key,
      down: !engine.up,
    };
    openGate();
    return;
  }
  applySelection(engine.name, m.id);
}

function applySelection(engineName, modelId) {
  const t = ensureSession(); // picking works from a cold browser
  t.engine = engineName;
  t.model = modelId;
  persistThreads();
  pickerOpen = false;
  render();
}

// Click outside closes the panel.
document.addEventListener("click", (e) => {
  if (pickerOpen && !$picker.contains(e.target)) {
    pickerOpen = false;
    renderPicker();
  }
});

// ── the switch-gate (§4.3) ────────────────────────────────────────────────
//
// Selecting a Splash registry model is the one intentional exception to
// "selection is inert": the engine must restart around a new model, so the
// pick raises a confirmation. Cancel reverts (the selection was never
// applied); Switch drives POST /api/engines/:name/swap and the status bar
// counts elapsed seconds — loads take minutes, and a bare spinner would lie.

let gatePending = null;
// One engine operation in flight at a time — the TUI's `busy`, here too.
// A swap restarting an engine while a load talks to it is a race nobody
// asked for. A swap additionally blocks send: the model underneath changes.
let engineOp = null; // { label, swap }

const $gate = document.getElementById("gate-overlay");
const $gateTitle = document.getElementById("gate-title");
const $gateBody = document.getElementById("gate-body");
const $switchStatus = document.getElementById("switch-status");

function openGate() {
  const g = gatePending;
  $gateTitle.textContent = g.down
    ? `Start ${g.engine} with "${g.model}"?`
    : `Switch ${g.engine} to "${g.model}"?`;
  $gateBody.textContent = g.down
    ? "Starts the engine with this model — some models take a few minutes to load."
    : "Restarts the engine — some models take a few minutes to load.";
  $gate.hidden = false;
}

document.getElementById("gate-cancel").onclick = () => {
  gatePending = null; // cancel reverts: the selection was never applied
  $gate.hidden = true;
};

document.getElementById("gate-switch").onclick = async () => {
  const g = gatePending;
  gatePending = null;
  $gate.hidden = true;
  if (!g) return;
  const ok = await runEngineOp(
    `switch ${g.engine} → ${g.model}`,
    `/api/engines/${encodeURIComponent(g.engine)}/swap`,
    { key: g.key },
    true,
  );
  if (ok) {
    // the swap landed — make it the thread's selection
    const t = ensureSession();
    t.engine = g.engine;
    t.model = g.model;
    persistThreads();
    render();
  }
};

// Click the backdrop to cancel, same as the button.
$gate.onclick = (e) => {
  if (e.target === $gate) {
    gatePending = null;
    $gate.hidden = true;
  }
};

async function runEngineOp(label, path, body, swap) {
  if (engineOp) return false;
  engineOp = { label, swap };
  updateSendButton();
  renderSetEngines();
  const started = Date.now();
  const tick = () =>
    showSwitchStatus(
      `${label}… ${Math.round((Date.now() - started) / 1000)}s`,
      false,
    );
  tick();
  const timer = setInterval(tick, 1000);

  let ok = false;
  let msg = "";
  try {
    const res = await fetch(path, {
      method: "POST",
      headers: { ...authHeaders(), "Content-Type": "application/json" },
      body: JSON.stringify(body || {}),
    });
    const v = await res.json().catch(() => ({}));
    if (res.ok) {
      ok = true;
      msg = `${label} ✓ in ${v.elapsed_s ?? "?"}s`;
    } else {
      msg = `${label} — ${v.error || res.status}`;
    }
  } catch (e) {
    msg = `${label} — ${e.message || e}`;
  }
  clearInterval(timer);
  engineOp = null;
  showSwitchStatus(msg, !ok);
  if (ok) {
    setTimeout(() => {
      if (!engineOp) hideSwitchStatus();
    }, 6000);
  }
  fetchCatalog(false);
  updateSendButton();
  renderSetEngines();
  return ok;
}

function showSwitchStatus(text, isError) {
  $switchStatus.textContent = text;
  $switchStatus.classList.toggle("error", !!isError);
  $switchStatus.hidden = false;
}
function hideSwitchStatus() {
  $switchStatus.hidden = true;
}
$switchStatus.onclick = hideSwitchStatus;

// ── the inline dialog (no native popups) ────────────────────────────────
//
// Every question the app asks — rename, delete-confirm, token entry — is
// this modal, never a native prompt()/confirm()/alert(): native widgets
// render per-OS, a kiosk browser has no idea what to do with one, and
// webcheck can only *stub* them (a stubbed popup is invisible to the
// check). Same card vocabulary as the switch-gate. Esc and a backdrop
// click cancel; Enter (with an input) is OK.
//
// askConfirm resolves true/false; askText resolves the string or null
// (cancel). One dialog at a time — opening one settles any stale promise
// rather than swallowing it.

const $dlg = document.getElementById("dialog-overlay");
const $dlgTitle = document.getElementById("dialog-title");
const $dlgBody = document.getElementById("dialog-body");
const $dlgOk = document.getElementById("dialog-ok");
const $dlgCancel = document.getElementById("dialog-cancel");

let dialogResolve = null; // set while a dialog is open
let dialogInput = null; // the input element, when this dialog has one

function openDialog({ title, note, value, inputType, placeholder, okLabel, cancelLabel }) {
  settleDialog(dialogInput ? null : false); // a stale dialog settles, never lingers
  $dlgTitle.textContent = title;
  $dlgBody.textContent = "";
  dialogInput = null;
  if (note) {
    const n = document.createElement("div");
    n.className = "dialog-note";
    n.textContent = note;
    $dlgBody.append(n);
  }
  if (value !== undefined || inputType) {
    dialogInput = document.createElement("input");
    dialogInput.className = "dialog-input";
    dialogInput.type = inputType || "text";
    dialogInput.value = value ?? "";
    if (placeholder) dialogInput.placeholder = placeholder;
    dialogInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        $dlgOk.click();
      }
    });
    $dlgBody.append(dialogInput);
  }
  $dlgOk.textContent = okLabel || "OK";
  $dlgCancel.textContent = cancelLabel || "Cancel";
  $dlg.hidden = false;
  if (dialogInput) {
    dialogInput.focus();
    dialogInput.select();
  }
}

function settleDialog(result) {
  const resolve = dialogResolve;
  dialogResolve = null;
  dialogInput = null;
  $dlg.hidden = true;
  if (resolve) resolve(result);
}

$dlgOk.onclick = () => settleDialog(dialogInput ? dialogInput.value : true);
$dlgCancel.onclick = () => settleDialog(dialogInput ? null : false);
$dlg.onclick = (e) => {
  if (e.target === $dlg) settleDialog(dialogInput ? null : false);
};

function askConfirm(title, note, okLabel) {
  openDialog({ title, note, okLabel });
  return new Promise((resolve) => {
    dialogResolve = resolve;
  });
}

function askText(opts) {
  openDialog(opts);
  return new Promise((resolve) => {
    dialogResolve = resolve;
  });
}

/// The token prompt, in one place — both 401 paths (catalog + chat) ask
/// through it. Pre-filled with the saved token; cancel resolves null.
function askToken() {
  return askText({
    title: "switchchat token",
    note:
      "switchchat's own shared token — not an engine api key.\n" +
      "Find it on the server:  cat ~/.config/switchchat/token",
    value: state.settings.token || "",
    inputType: "password",
    placeholder: "token",
    okLabel: "Unlock",
  });
}

// ── settings modal (3.5 → 4.5) ───────────────────────────────────────────
//
// Global settings (threads remember engine+model; per-thread overrides are
// a later refinement). Params ride along on every send; the system prompt
// is prepended to the history. A large centered modal — the engine cards
// want room — closed by ✕, backdrop click, or Esc.

const $settings = document.getElementById("settings-overlay");
const $drawer = document.getElementById("drawer");
const $setToken = document.getElementById("set-token");
const $setSystem = document.getElementById("set-system");
const $setTemp = document.getElementById("set-temp");
const $setMaxtok = document.getElementById("set-maxtok");
const $setEffort = document.getElementById("set-effort");
const $setEngines = document.getElementById("set-engines");
const $setSearchUrl = document.getElementById("set-search-url");
const $setFetchMax = document.getElementById("set-fetch-max");

const $setScope = document.getElementById("set-scope");

function openDrawer() {
  const s = state.settings;
  const t = activeThread();
  const o = t?.settings || {};
  $setScope.checked = !!t?.settings;
  $setToken.value = s.token || "";
  $setSystem.value = o.system_prompt ?? s.system_prompt ?? "";
  $setTemp.value = o.temperature ?? s.temperature ?? "";
  $setMaxtok.value = o.max_tokens ?? s.max_tokens ?? "";
  $setEffort.value = o.reasoning_effort ?? s.reasoning_effort ?? "";
  $setSearchUrl.value = s.searxng_url || "";
  $setFetchMax.value = s.fetch_max || "";
  renderSetEngines();
  $settings.hidden = false;
}

/// Engine control cards — the TUI's verbs, in the drawer. Rendered from the
/// live catalog; every catalog refresh re-renders them while the drawer is
/// open, so the dots and states stay live.
function renderSetEngines() {
  if (!catalog) {
    $setEngines.innerHTML = `<p class="drawer-note">${esc(
      catalogError || "engines unavailable",
    )}</p>`;
    return;
  }
  $setEngines.classList.toggle("busy", !!engineOp);
  let html = "";
  for (const e of catalog.engines) {
    html += `<div class="engine-card">
      <div class="engine-head">
        <span class="dot ${e.up ? "on" : "off"}"></span>
        <span class="e-name">${esc(e.short || e.name)}</span>
        <span class="e-state">${e.up ? "up" : "down"}</span>`;
    if (e.up) {
      html += `<button class="op-btn" data-op="stop" data-engine="${esc(e.name)}">stop</button>
        <button class="op-btn" data-op="restart" data-engine="${esc(e.name)}">restart</button>`;
    } else {
      html += `<button class="op-btn" data-op="start" data-engine="${esc(e.name)}">start</button>`;
    }
    html += `</div><div class="engine-models">`;
    for (const m of e.models) {
      const active =
        m.state === "served" || m.state === "loaded" || m.state === "resident";
      html += `<div class="engine-model">
        <span class="dot ${active ? "on" : "off"}"></span>
        <span class="m-id" title="${esc(m.id)}">${esc(m.id)}</span>
        <span class="m-state">${esc(m.state)}</span>`;
      if (m.registry_key) {
        html += `<button class="op-btn" data-op="swap" data-engine="${esc(e.name)}" data-model="${esc(m.id)}" data-key="${esc(m.registry_key)}">swap</button>`;
      }
      const op = active ? "unload" : "load";
      html += `<button class="op-btn" data-op="${op}" data-engine="${esc(e.name)}" data-model="${esc(m.id)}">${op}</button>`;
      html += `</div>`;
    }
    html += `</div>`;
    // Tools: the engine's plane candidates and switchchat's capabilities,
    // filled asynchronously below. The capability rows carry the user's
    // per-engine decision; the engine's remaining tools ride as plain rows.
    html += `<div class="engine-tools" data-tools="${esc(e.name)}"></div>`;
    html += `</div>`;
  }
  $setEngines.innerHTML = html;
  for (const e of catalog.engines) fillEngineTools(e.name);
}

/// Fill one engine card's tools. The card answers one question per
/// capability — *who does search here, who does fetch* — and the engine's
/// remaining tools ride as plain rows. A capability row's select is the
/// user's decision (saved per engine); the chat sees the winner.
///
/// Rows render from the engine's own plane (`v.plane`) and switchchat's
/// armed state — never from the resolved list — so a row never disappears
/// when a decision empties the capability (the old one-way door: "engine"
/// on a builtin name dropped the tool from the list, and the row carrying
/// the flip back went with it). The fetch row always exists — switchchat
/// supplies fetch unconditionally.
async function fillEngineTools(name) {
  const box = document.querySelector(`.engine-tools[data-tools="${name}"]`);
  if (!box) return;
  const v = await fetchTools(name);
  // The drawer may have re-rendered (or closed) while we fetched.
  if (!box.isConnected) return;
  const ovr = state.settings.tool_overrides?.[name] || {};
  const plane = v.plane || [];
  // The candidates: a `query`-parameter plane tool *is* the search
  // capability, a `url`-parameter tool *is* fetch — schema, not name.
  const isSearch = (d) => !!d?.function?.parameters?.properties?.query;
  const isFetch = (d) => !!d?.function?.parameters?.properties?.url;
  const planeSearch = plane.find(isSearch);
  const planeFetch = plane.find(isFetch);
  const armed = !!v.search_armed;

  const row = (label, desc, control) =>
    `<div class="tool-row">
      <span class="t-name" title="${esc(desc)}">${esc(label)}</span>
      ${control}
    </div>`;
  const capSelect = (cap, cur, engineOn, switchOn) =>
    `<select class="t-kind" data-cap="${cap}">
      <option value="engine"${engineOn ? "" : " disabled"}${cur === "engine" ? " selected" : ""}>engine</option>
      <option value="switchchat"${switchOn ? "" : " disabled"}${cur === "switchchat" ? " selected" : ""}>switchchat ${cap}</option>
    </select>`;

  let html = `<div class="engine-tools-label">tools</div>`;
  // Search: the row exists when either side can do it.
  if (planeSearch || armed) {
    const cur = ovr.search || (planeSearch ? "engine" : "switchchat");
    const useEngine = cur === "engine" && !!planeSearch;
    html += row(
      useEngine ? planeSearch.function.name : "web_search",
      useEngine ? planeSearch.function.description : "Search the web via SearXNG.",
      capSelect("search", cur, !!planeSearch, armed),
    );
  }
  // Fetch: switchchat supplies it unconditionally, so the row always exists.
  {
    const cur = ovr.fetch || (planeFetch ? "engine" : "switchchat");
    const useEngine = cur === "engine" && !!planeFetch;
    html += row(
      useEngine ? planeFetch.function.name : "web_fetch",
      useEngine ? planeFetch.function.description : "Fetch a URL and return its text content.",
      capSelect("fetch", cur, !!planeFetch, true),
    );
  }
  // The engine's remaining tools ride as they are — nothing to decide.
  for (const d of plane) {
    if (isSearch(d) || isFetch(d)) continue;
    html += row(
      d.function?.name || "?",
      d.function?.description || "",
      `<span class="t-engine-only">engine</span>`,
    );
  }
  box.innerHTML = html;

  box.querySelectorAll(".t-kind").forEach((sel) => {
    const cap = sel.dataset.cap;
    sel.onchange = () => {
      const all = { ...(state.settings.tool_overrides || {}) };
      const e = { ...(all[name] || {}) };
      e[cap] = sel.value;
      all[name] = e;
      state.settings.tool_overrides = all;
      persistSettings();
    };
  });
}

// Delegated: cards rebuild on every poll, so the listener lives on the
// container, not on buttons that come and go. Engine ops (data-op); the
// tool routing saves from its own select handlers (fillEngineTools).
$setEngines.addEventListener("click", (e) => {
  const btn = e.target.closest("[data-op]");
  if (!btn || engineOp) return;
  const { op, engine, model, key } = btn.dataset;
  const path = `/api/engines/${encodeURIComponent(engine)}/${op}`;
  const body =
    op === "swap"
      ? { key }
      : op === "load" || op === "unload"
        ? { model }
        : {};
  const label =
    op === "swap"
      ? `switch ${engine} → ${model}`
      : op === "load"
        ? `load ${model}`
        : op === "unload"
          ? `unload ${model}`
          : `${op} ${engine}`;
  runEngineOp(label, path, body, op === "swap");
});

document.getElementById("gear").onclick = () => {
  if ($settings.hidden) openDrawer();
  else $settings.hidden = true;
};
document.getElementById("drawer-close").onclick = () => {
  $settings.hidden = true;
};

// Backdrop click closes, same as the ✕.
$settings.onclick = (e) => {
  if (e.target === $settings) $settings.hidden = true;
};

// Esc closes the topmost thing: the dialog, then the drawer, then the
// stream (abort → the relay's broken pipe ends the upstream generation).
// ⌘/Ctrl+K new chat; `/` focuses the composer when not already typing.
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    if (!$dlg.hidden) {
      settleDialog(dialogInput ? null : false);
      return;
    }
    if (!$memories.hidden) {
      $memories.hidden = true;
      return;
    }
    if (!$settings.hidden) {
      $settings.hidden = true;
      return;
    }
    if (streamCtl) streamCtl.abort();
  }
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
    e.preventDefault();
    newSession();
  }
  if (e.key === "/" && !/^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement?.tagName || "")) {
    e.preventDefault();
    $input.focus();
  }
});

$setToken.onchange = () => {
  state.settings.token = $setToken.value.trim();
  persistSettings();
  // A 401 miss would otherwise outlive the token correction (the cache key
  // carries no token): clear it and refill the cards now.
  clearToolsCache();
  for (const e of catalog?.engines || []) fillEngineTools(e.name);
};
// Per-thread scope: when checked, the four params write to the active
// thread's overrides (dispatch reads thread first, global second); else global.
function saveParam(key, value) {
  const t = activeThread();
  if ($setScope.checked && t) {
    t.settings = { ...(t.settings || {}), [key]: value };
    persistThreads();
  } else {
    state.settings[key] = value;
    persistSettings();
  }
}
$setSystem.onchange = () => saveParam("system_prompt", $setSystem.value);
$setTemp.onchange = () => saveParam("temperature", $setTemp.value);
$setMaxtok.onchange = () => saveParam("max_tokens", $setMaxtok.value);
$setEffort.onchange = () => saveParam("reasoning_effort", $setEffort.value);
// Tool config is machine-level, not per-thread: it rides on the tool
// endpoints, which any thread's dispatch hits. A changed SearXNG URL also
// re-enables (or disables) the search option on every open card.
$setSearchUrl.onchange = () => {
  state.settings.searxng_url = $setSearchUrl.value.trim();
  persistSettings();
  for (const e of catalog?.engines || []) fillEngineTools(e.name);
};
$setFetchMax.onchange = () => {
  const n = parseInt($setFetchMax.value, 10);
  state.settings.fetch_max = Number.isFinite(n) && n > 0 ? n : null;
  persistSettings();
};

// ── export / import ──────────────────────────────────────────────────────
function download(name, text, type) {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([text], { type }));
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}
document.getElementById("export-json").onclick = () =>
  download("switchchat-threads.json", JSON.stringify(state.threads, null, 2), "application/json");
document.getElementById("export-md").onclick = () => {
  const t = activeThread();
  if (!t) return;
  const md = t.messages.filter((m) => m.role !== "tool").map((m) =>
    m.role === "user" ? `## you\n\n${m.content}` : `## ${m.engine || "assistant"}${m.model ? " · " + m.model : ""}\n\n${m.content}`).join("\n\n");
  download(`${t.title.replace(/[^\w-]+/g, "-") || "chat"}.md`, `# ${t.title}\n\n${md}\n`, "text/markdown");
};
document.getElementById("import-file").addEventListener("change", (e) => {
  const file = e.target.files[0];
  if (!file) return;
  file.text().then((text) => {
    try {
      const threads = JSON.parse(text);
      if (Array.isArray(threads)) {
        const seen = new Set(state.threads.map((t) => t.id));
        state.threads.push(...threads.filter((t) => t.id && !seen.has(t.id)));
        persistThreads();
        render();
      }
    } catch {}
  });
  e.target.value = "";
});

document.getElementById("sidebar-toggle").onclick = () =>
  document.getElementById("sidebar").classList.toggle("open");

// ── memories (§4.11) ──────────────────────────────────────────────────────
//
// The library lives in its own drawer (the icon beside the cog): a pair of
// boxes per memory — title input, resizable content textarea — save on
// change like every drawer field; "+ new" adds a pair, ✕ removes one.
//
// Attaching happens in the composer: the selector lists every memory by
// title (none by default); picking one drops a chip above the composer —
// the paste chip's sibling — and resets to none, so a second pick attaches
// a second memory. At send, `bakeMemories` turns the attached set into
// `[memory: title]` blocks at the head of the message text and clears the
// chips: the memory is part of the message from then on, riding every
// resend. There is no message-side chip on purpose — the block *is* the
// record: listed as memory with its text, you know what it was when it was
// sent, and a later edit of the library can't rewrite history.

const $memories = document.getElementById("memories-overlay");
const $memoriesList = document.getElementById("memories-list");
const $memorySelect = document.getElementById("memory-select");
const $memoryChips = document.getElementById("memory-chips");

/// The ids attached to the next message, in chip order.
let memoryAttached = [];

function renderMemories() {
  $memoriesList.textContent = "";
  for (const m of memories) {
    const row = document.createElement("div");
    row.className = "memory-row";

    const title = document.createElement("input");
    title.type = "text";
    title.className = "memory-title";
    title.placeholder = "title";
    title.value = m.title;
    title.oninput = () => {
      m.title = title.value;
      m.updated = Date.now();
      persistMemories();
      refreshMemorySelect(); // the selector lists titles — it follows
    };

    const body = document.createElement("textarea");
    body.className = "memory-content";
    body.rows = 4;
    body.placeholder = "the memory…";
    body.value = m.content;
    body.oninput = () => {
      m.content = body.value;
      m.updated = Date.now();
      persistMemories();
    };

    const del = document.createElement("button");
    del.className = "icon-btn memory-del";
    del.title = "Delete";
    del.textContent = "✕";
    del.onclick = () => {
      memories = memories.filter((x) => x.id !== m.id);
      memoryAttached = memoryAttached.filter((id) => id !== m.id);
      persistMemories();
      renderMemories();
      refreshMemorySelect();
      renderMemoryChips();
    };

    row.append(title, body, del);
    $memoriesList.append(row);
  }
}

document.getElementById("memories-btn").onclick = () => {
  if ($memories.hidden) {
    renderMemories();
    $memories.hidden = false;
  } else {
    $memories.hidden = true;
  }
};
document.getElementById("memories-close").onclick = () => {
  $memories.hidden = true;
};
$memories.onclick = (e) => {
  if (e.target === $memories) $memories.hidden = true;
};

document.getElementById("memory-new").onclick = () => {
  memories.push({ id: uuid(), title: "", content: "", ts: Date.now(), updated: Date.now() });
  persistMemories();
  renderMemories();
  refreshMemorySelect();
  const rows = $memoriesList.querySelectorAll(".memory-row");
  rows[rows.length - 1]?.querySelector(".memory-title")?.focus();
};

/// The composer selector: every memory by title, none by default. Picking
/// one attaches it and resets — the chip above the composer is the linked
/// state; the selector is the menu.
function refreshMemorySelect() {
  const cur = $memorySelect.value;
  $memorySelect.textContent = "";
  const none = document.createElement("option");
  none.value = "";
  none.textContent = "＋ memory…";
  $memorySelect.append(none);
  for (const m of memories) {
    const o = document.createElement("option");
    o.value = m.id;
    o.textContent = m.title || "(untitled)";
    $memorySelect.append(o);
  }
  $memorySelect.value = [...$memorySelect.options].some((o) => o.value === cur) ? cur : "";
}

$memorySelect.onchange = () => {
  const id = $memorySelect.value;
  if (id && !memoryAttached.includes(id)) memoryAttached.push(id);
  $memorySelect.value = "";
  renderMemoryChips();
};

function renderMemoryChips() {
  $memoryChips.textContent = "";
  for (const id of memoryAttached) {
    const m = memories.find((x) => x.id === id);
    if (!m) continue;
    const chip = document.createElement("div");
    chip.className = "memory-chip";
    chip.title = m.content.slice(0, 200);
    const label = document.createElement("span");
    label.innerHTML = `${icon("bookmark")} ${esc(m.title || "(untitled)")}`;
    const x = document.createElement("button");
    x.title = "Remove";
    x.textContent = "✕";
    x.onclick = () => {
      memoryAttached = memoryAttached.filter((i) => i !== id);
      renderMemoryChips();
    };
    chip.append(label, x);
    $memoryChips.append(chip);
  }
  $memoryChips.hidden = memoryAttached.length === 0;
}

/// The bake: each attached memory becomes a labelled block at the head of
/// the message — the chips clear (reset after send: the selector is
/// per-message intent, and the message itself is the record). Returns the
/// message text with the blocks in front.
function bakeMemories(text) {
  const blocks = [];
  for (const id of memoryAttached) {
    const m = memories.find((x) => x.id === id);
    if (m) blocks.push(`[memory: ${m.title || "(untitled)"}]\n${m.content}`);
  }
  memoryAttached = [];
  renderMemoryChips();
  return blocks.length ? blocks.join("\n\n") + "\n\n" + text : text;
}

// ── boot ──────────────────────────────────────────────────────────────────

if (!activeThread() && state.threads.length) {
  state.activeId = state.threads[0].id;
}
// One family, one source: the static markup carries `<span data-icon>`
// placeholders; boot fills them from P — the same `icon()` the dynamic
// marks use.
for (const el of document.querySelectorAll("[data-icon]")) {
  el.innerHTML = icon(el.dataset.icon, Number(el.dataset.iconSize) || 16);
}
refreshMemorySelect();
render();
fetchCatalog();

// Live dots: poll the catalog every 15s — the poor man's v2
// /api/engines/stream. Two guards: no prompt-storm on a bad token
// (retryOn401=false), and paused while the panel is open (it fetched on
// open, and rebuilding the panel under a cursor eats clicks).
setInterval(() => {
  if (!pickerOpen) fetchCatalog(false);
}, 15000);
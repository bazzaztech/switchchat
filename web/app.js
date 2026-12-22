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
};

function persistThreads() {
  localStorage.setItem(THREADS_KEY, JSON.stringify(state.threads));
}
function persistSettings() {
  localStorage.setItem(SETTINGS_KEY, JSON.stringify(state.settings));
}
function persistActive() {
  if (state.activeId) localStorage.setItem(ACTIVE_KEY, state.activeId);
  else localStorage.removeItem(ACTIVE_KEY);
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
  const t = newThread();
  state.threads.unshift(t);
  state.activeId = t.id;
  persistThreads();
  persistActive();
  render();
  document.getElementById("input").focus();
}

function selectSession(id) {
  state.activeId = id;
  persistActive();
  render();
}

function renameSession(id) {
  const t = state.threads.find((x) => x.id === id);
  if (!t) return;
  const title = prompt("Rename session", t.title);
  if (title && title.trim()) {
    t.title = title.trim().slice(0, 80);
    persistThreads();
    render();
  }
}

function deleteSession(id) {
  const t = state.threads.find((x) => x.id === id);
  if (!t) return;
  if (!confirm(`Delete "${t.title}"?`)) return;
  state.threads = state.threads.filter((x) => x.id !== id);
  if (state.activeId === id) {
    state.activeId = state.threads[0]?.id || null;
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
  renderPicker();
}

function renderSidebar() {
  $list.textContent = "";
  for (const t of state.threads) {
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
    const rename = iconButton("✎", "Rename");
    rename.onclick = (e) => {
      e.stopPropagation();
      renameSession(t.id);
    };
    const del = iconButton("✕", "Delete");
    del.onclick = (e) => {
      e.stopPropagation();
      deleteSession(t.id);
    };
    actions.append(rename, del);

    item.append(main, actions);
    item.onclick = () => selectSession(t.id);
    $list.append(item);
  }
}

function iconButton(label, title) {
  const b = document.createElement("button");
  b.className = "icon-btn";
  b.textContent = label;
  b.title = title;
  return b;
}

function renderChat() {
  const t = activeThread();
  $topbarTitle.textContent = t ? t.title : "switchchat";

  $messages.textContent = "";
  if (!t) {
    const hint = document.createElement("div");
    hint.className = "empty-hint";
    const big = document.createElement("div");
    big.className = "big";
    big.textContent = "⇄";
    hint.append(
      big,
      document.createTextNode("Every local engine, one chat."),
    );
    $messages.append(hint);
    return;
  }
  for (const m of t.messages) $messages.append(renderMessage(m));
  scrollBottom();
}

function renderMessage(m) {
  const wrap = document.createElement("div");
  const isUser = m.role === "user";
  wrap.className =
    "msg " + (isUser ? "msg-user" : "msg-assistant") + (m.stub ? " stub" : "");

  const inner = document.createElement("div");
  const role = document.createElement("div");
  role.className = "msg-role";
  role.textContent = isUser ? "you" : m.engine ? `${m.engine} · ${m.model}` : "assistant";

  const body = document.createElement("div");
  body.className = "msg-body";
  if (isUser || m.stub) {
    body.textContent = m.content;
  } else {
    body.innerHTML = marked.parse(m.content || "");
  }

  inner.append(role, body);
  wrap.append(inner);
  return wrap;
}

function scrollBottom() {
  $messages.scrollTop = $messages.scrollHeight;
}

// ── send (scaffold until 3.3 wires the relay) ─────────────────────────────

const $input = document.getElementById("input");
const $send = document.getElementById("send");

function send() {
  const text = $input.value.trim();
  if (!text) return;
  const t = ensureSession(); // typing from a cold browser just works

  t.messages.push({ role: "user", content: text, ts: Date.now() });
  if (t.title === "New chat") {
    t.title = text.slice(0, 48) + (text.length > 48 ? "…" : "");
  }
  // 3.3 replaces this with the real /api/chat stream.
  t.messages.push({
    role: "assistant",
    content: "(streaming lands in 3.3 — the relay is already live)",
    ts: Date.now(),
    stub: true,
  });
  persistThreads();

  $input.value = "";
  autosize();
  render();
  $input.focus();
}

function autosize() {
  $input.style.height = "auto";
  $input.style.height = Math.min($input.scrollHeight, window.innerHeight * 0.4) + "px";
}

$input.addEventListener("input", autosize);
$input.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    send();
  }
});
$send.onclick = send;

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

const $picker = document.getElementById("picker");
let catalog = null; // last /api/engines payload
let catalogError = null; // "unauthorized" / "error NNN" / null
let pickerOpen = false;

const ACTIVE_STATES = ["served", "loaded", "resident"];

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
    const token = prompt(
      "switchchat token\n" +
        "(switchchat's own shared token — not an engine api key.\n" +
        "Find it on the server:  cat ~/.config/switchchat/token)",
    );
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
  $picker.append(btn);
  if (pickerOpen) $picker.append(pickerPanel());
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
        (e.up ? "" : " disabled");
      row.title = m.id;
      row.append(
        dot(ACTIVE_STATES.includes(m.state)),
        modelLabel(m.id),
      );
      if (selected) {
        const check = document.createElement("span");
        check.className = "pmodel-check";
        check.textContent = "✓";
        row.append(check);
      }
      if (e.up) {
        row.onclick = () => selectModel(e.name, m.id);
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
  btn.textContent = "⟳ refresh";
  btn.onclick = (e) => {
    e.stopPropagation(); // same detached-target trap as the picker button
    fetchCatalog();
  };
  row.append(btn);
  return row;
}

function selectModel(engineName, modelId) {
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

// ── boot ──────────────────────────────────────────────────────────────────

if (!activeThread() && state.threads.length) {
  state.activeId = state.threads[0].id;
}
render();
fetchCatalog();
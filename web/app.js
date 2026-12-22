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

function newSession() {
  const t = {
    id: crypto.randomUUID(),
    title: "New chat",
    engine: null,
    model: null,
    createdAt: Date.now(),
    messages: [],
  };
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
  const t = activeThread();
  if (!text || !t) return;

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

// ── boot ──────────────────────────────────────────────────────────────────

if (!activeThread() && state.threads.length) {
  state.activeId = state.threads[0].id;
}
render();
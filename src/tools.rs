//! The tool plane (§4.10): two actors — the engine's plane, or switchchat.
//!
//! An engine *may* host tools — a **plane**: a list endpoint and an execute
//! endpoint (llama.cpp `--mcp-servers-config`, oMLX `--mcp-config` spawn MCP
//! stdio servers; the shapes are data, config-overridable). Most engines
//! host none. switchchat supplies its own two: `web_search` (SearXNG HTTP
//! JSON API) and `web_fetch` (GET → readable text, length-capped), in a
//! single process behind the [`Executor`] seam — the v2 MCP host slots in
//! there without moving the resolver.
//!
//! Search and fetch are **capabilities**, and each capability has exactly
//! one source per engine — the user's choice. The drawer's per-engine
//! decision map (`{search|fetch: "engine"|"switchchat"}`) rides on the
//! request and wins; with no decision, the engine's tool is what's there
//! when its plane exposes the capability, switchchat's otherwise. The chat
//! request carries the winners' definitions — no merge, no dedupe: the
//! decision happens before the list is built, so the two sources never
//! meet. Execution follows the name: switchchat's tools run on the
//! executor, everything else on the engine's plane.

use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Config, Engine, EngineTools};

/// Where a definition / execution came from.
pub type Source = &'static str;
pub const SRC_ENGINE: Source = "engine";
pub const SRC_BUILTIN: Source = "builtin";

/// The two capabilities switchchat supplies (§4.10). A plane tool with a
/// `query` parameter *is* the search capability; one with a `url`
/// parameter *is* the fetch capability — schema, not name.
pub const CAP_SEARCH: &str = "search";
pub const CAP_FETCH: &str = "fetch";

/// HTTP seam for plane calls.
pub trait Http {
    fn get(&self, url: &str, key: Option<&str>) -> Option<Value>;
    fn post(&self, url: &str, key: Option<&str>, body: &Value) -> Option<Value>;
}

/// The executor seam — switchchat's side of the plane. The builtin runs
/// search/fetch in-process; an MCP host slots in here later.
pub trait Executor {
    fn execute(&self, tool: &str, arguments: &Value) -> Result<String, String>;
}

/// Builtin tool config riding on the request (§4.10) — the browser's
/// settings: the SearXNG URL, the fetch cap, and the per-engine decision
/// map (capability → `"engine"` | `"switchchat"`). The request wins over
/// engines.json, which stays the headless default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolConfig {
    pub search_url: Option<String>,
    pub fetch_max: Option<usize>,
    pub overrides: Vec<(String, String)>,
}

impl ToolConfig {
    /// The user's decision for a capability, if any.
    pub fn decision(&self, cap: &str) -> Option<&str> {
        self.overrides
            .iter()
            .find(|(c, _)| c == cap)
            .map(|(_, s)| s.as_str())
    }
}

/// The effective SearXNG URL: the request's, else engines.json's — an empty
/// string means "off" in both.
pub fn effective_search_url(cfg: &Config, tc: &ToolConfig) -> Option<String> {
    let from_req = tc
        .search_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(u) = from_req {
        return Some(u);
    }
    cfg.tools
        .as_ref()
        .and_then(|t| t.builtin.as_ref())
        .and_then(|b| b.search.as_ref())
        .map(|s| s.searxng_url.clone())
        .filter(|s| !s.trim().is_empty())
}

/// The effective fetch cap: the request's, else engines.json's, else 20k.
pub fn effective_fetch_max(cfg: &Config, tc: &ToolConfig) -> usize {
    tc.fetch_max.unwrap_or_else(|| {
        cfg.tools
            .as_ref()
            .and_then(|t| t.builtin.as_ref())
            .and_then(|b| b.fetch.as_ref())
            .map(|f| f.max_length)
            .unwrap_or(20_000)
    })
}

pub struct RealHttp;
impl Http for RealHttp {
    fn get(&self, url: &str, key: Option<&str>) -> Option<Value> {
        call_json(self.agent(), url, key, None)
    }
    fn post(&self, url: &str, key: Option<&str>, body: &Value) -> Option<Value> {
        call_json(self.agent(), url, key, Some(body))
    }
}
impl RealHttp {
    fn agent(&self) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(15))
            .build()
    }
}

fn call_json(
    agent: ureq::Agent,
    url: &str,
    key: Option<&str>,
    body: Option<&Value>,
) -> Option<Value> {
    let resp = match body {
        Some(b) => {
            let mut req = agent.post(url);
            if let Some(k) = key {
                req = req.set("Authorization", &format!("Bearer {k}"));
            }
            req.send_string(&serde_json::to_string(b).unwrap_or_default())
                .ok()?
        }
        None => {
            let mut req = agent.get(url);
            if let Some(k) = key {
                req = req.set("Authorization", &format!("Bearer {k}"));
            }
            req.call().ok()?
        }
    };
    if resp.status() != 200 {
        return None;
    }
    resp.into_string()
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

/// switchchat's builtin executor: SearXNG search + length-capped fetch, in
/// a single process. The seam a future MCP host would widen.
pub struct BuiltinExecutor {
    pub searxng_url: Option<String>,
    pub fetch_max: usize,
}

/// The fetch's UA — a plain desktop Chrome string; see `fetch`.
const FETCH_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

impl Executor for BuiltinExecutor {
    fn execute(&self, tool: &str, arguments: &Value) -> Result<String, String> {
        match tool {
            "web_search" => {
                let query = arguments.get("query").and_then(Value::as_str).unwrap_or("");
                self.search(query)
            }
            "web_fetch" => {
                let url = arguments.get("url").and_then(Value::as_str).unwrap_or("");
                self.fetch(url, self.fetch_max)
            }
            other => Err(format!("unknown tool: {other}")),
        }
    }
}

impl BuiltinExecutor {
    fn search(&self, query: &str) -> Result<String, String> {
        let Some(base) = &self.searxng_url else {
            return Err("web_search needs tools.builtin.search.searxng_url".into());
        };
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(15))
            .build();
        let url = format!(
            "{}/search?q={}&format=json",
            base.trim_end_matches('/'),
            urlencoding(query)
        );
        let resp = agent.get(&url).call().map_err(|e| e.to_string())?;
        if resp.status() != 200 {
            return Err(format!("HTTP {}", resp.status()));
        }
        let body: Value = serde_json::from_str(&resp.into_string().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let results = body
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(results
            .iter()
            .take(8)
            .map(|r| {
                format!(
                    "{} — {} — {}",
                    r.get("title").and_then(Value::as_str).unwrap_or(""),
                    r.get("url").and_then(Value::as_str).unwrap_or(""),
                    r.get("content").and_then(Value::as_str).unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn fetch(&self, url: &str, max_length: usize) -> Result<String, String> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(15))
            // A browser UA: the bare ureq default 403s on half the web, and
            // the model asked for these pages — "HTTP 403" as a tool result
            // is fetch quality the 8-round cap then pays for.
            .user_agent(FETCH_USER_AGENT)
            .build();
        let resp = agent.get(url).call().map_err(|e| e.to_string())?;
        if resp.status() != 200 {
            return Err(format!("HTTP {}", resp.status()));
        }
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let text = strip_tags(&text);
        Ok(text.chars().take(max_length).collect())
    }
}

fn urlencoding(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".into(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Elements whose contents are code or data, never text: a `<`/`>` flip
/// keeps every JSON island, import map, and CSS rule inside them — every
/// modern page carries tens of KB of bootstrap, and GitHub's releases page
/// strips to a wall of `{"imports":...` that the fetch cap never lets the
/// model get past (splash.log: eight rounds of 20k-char fetch results, then
/// the cap — the model kept fetching because every fetch was a bootstrap).
/// Their contents drop with the tags.
const RAW_TEXT: [&str; 4] = ["script", "style", "noscript", "template"];

/// Crude tag stripper for web_fetch: keep the page's text, drop the markup —
/// tags, comments, and the raw-text elements' contents. The tag scan is
/// attribute-aware (a `>` inside quotes doesn't end a tag), common entities
/// and numeric references decode, and a `<` that opens no tag stays literal.
/// Crude is the point: no DOM, no crates — the model gets the page, not its
/// bootstrap.
fn strip_tags(html: &str) -> String {
    let b = html.as_bytes();
    let n = b.len();
    let mut out = String::with_capacity(html.len() / 4);
    let mut i = 0;
    while i < n {
        if b[i] == b'<'
            && i + 1 < n
            && (b[i + 1].is_ascii_alphabetic() || matches!(b[i + 1], b'/' | b'!' | b'?'))
        {
            // A comment — drop through its end (an unterminated one drops the rest).
            if html[i..].starts_with("<!--") {
                i += match html[i + 4..].find("-->") {
                    Some(k) => 4 + k + 3,
                    None => n - i,
                };
                continue;
            }
            let closing = b[i + 1] == b'/';
            let mut j = i + 1;
            if closing {
                j += 1;
            }
            let name_start = j;
            while j < n && (b[j].is_ascii_alphanumeric() || b[j] == b'-') {
                j += 1;
            }
            let name = html[name_start..j].to_ascii_lowercase();
            // Attributes — to the first `>` outside quotes.
            let mut quote = 0u8;
            while j < n {
                let q = b[j];
                if quote != 0 {
                    if q == quote {
                        quote = 0;
                    }
                } else if q == b'"' || q == b'\'' {
                    quote = q;
                } else if q == b'>' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            // A raw-text element — drop through its closing tag.
            if !closing && RAW_TEXT.contains(&name.as_str()) {
                i = find_close_tag(html, j, &name).unwrap_or(n);
                continue;
            }
            i = j;
            continue;
        }
        if b[i] == b'&' {
            match decode_entity(&html[i..]) {
                Some((ch, len)) => {
                    out.push(ch);
                    i += len;
                }
                None => {
                    out.push('&');
                    i += 1;
                }
            }
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The position just past `</name>` — a raw-text element's closing tag,
/// case-insensitive, at a name boundary. `None` when the element is never
/// closed (its contents run to the end).
fn find_close_tag(html: &str, from: usize, name: &str) -> Option<usize> {
    let b = html.as_bytes();
    let nb = name.as_bytes();
    let mut i = from;
    while i + 1 < b.len() {
        if b[i] == b'<' && b[i + 1] == b'/' {
            let mut j = i + 2;
            let mut k = 0;
            while k < nb.len() && j < b.len() && b[j].to_ascii_lowercase() == nb[k] {
                j += 1;
                k += 1;
            }
            if k == nb.len() {
                let boundary = b.get(j).copied();
                if boundary.is_none_or(|c| c.is_ascii_whitespace() || c == b'>' || c == b'/') {
                    return html[i..].find('>').map(|g| i + g + 1);
                }
            }
        }
        i += 1;
    }
    None
}

/// The entities and numeric references a page actually carries. Anything
/// else stays literal — a bare `&` is text.
fn decode_entity(s: &str) -> Option<(char, usize)> {
    for (name, ch) in [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&apos;", '\''),
        ("&nbsp;", ' '),
    ] {
        if s.starts_with(name) {
            return Some((ch, name.len()));
        }
    }
    let rest = s.strip_prefix("&#")?;
    let (radix, body) = match rest.as_bytes().first() {
        Some(b'x') | Some(b'X') => (16, &rest[1..]),
        _ => (10, rest),
    };
    let end = body.find(';')?;
    let v = u32::from_str_radix(&body[..end], radix).ok()?;
    let ch = char::from_u32(v)?;
    Some((ch, 2 + usize::from(radix == 16) + end + 1))
}

/// One plane candidate: list path, execute path, execute args key.
struct Plane {
    list: &'static str,
    execute: &'static str,
    args_key: &'static str,
}

const LLAMA: Plane = Plane {
    list: "/tools",
    execute: "/tools",
    args_key: "params",
};
const OMLX: Plane = Plane {
    list: "/v1/mcp/tools",
    execute: "/v1/mcp/execute",
    args_key: "arguments",
};

fn custom_plane(engine: &Engine) -> Option<(String, String, String)> {
    match &engine.tools {
        Some(EngineTools::Plane {
            list,
            execute,
            args_key,
        }) => {
            let list = list.clone().unwrap_or_else(|| "/tools".into());
            let execute = execute.clone().unwrap_or_else(|| "/tools".into());
            let args_key = args_key.clone().unwrap_or_else(|| "params".into());
            Some((list, execute, args_key))
        }
        _ => None,
    }
}

/// switchchat's own definitions. `web_search` exists only when a SearXNG
/// URL is armed; `web_fetch` always.
pub fn builtin_search_def() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "web_search",
            "description": "Search the web via SearXNG and return results.",
            "parameters": { "type": "object", "properties": { "query": { "type": "string" } }, "required": ["query"] }
        }
    })
}

pub fn builtin_fetch_def() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "web_fetch",
            "description": "Fetch a URL and return its text content (length-capped).",
            "parameters": { "type": "object", "properties": { "url": { "type": "string" } }, "required": ["url"] }
        }
    })
}

/// Normalize a plane's list body to OpenAI definitions.
/// llama/custom: `[{tool, definition, …}]` (or bare definitions).
/// oMLX: `{tools: [{name, description, parameters, …}]}`.
pub fn normalize_definitions(body: &Value) -> Vec<Value> {
    if let Some(arr) = body.as_array() {
        return arr
            .iter()
            .filter_map(|e| {
                if let Some(def) = e.get("definition") {
                    Some(def.clone())
                } else if e.get("function").is_some()
                    || e.get("name").is_some() && e.get("parameters").is_some()
                {
                    Some(e.clone())
                } else {
                    None
                }
            })
            .collect();
    }
    if let Some(arr) = body.get("tools").and_then(Value::as_array) {
        return arr.iter().filter_map(|e| {
            let name = e.get("name").and_then(Value::as_str)?.to_string();
            Some(json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": e.get("description").cloned().unwrap_or(Value::Null),
                    "parameters": e.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))
                }
            }))
        }).collect();
    }
    Vec::new()
}

/// A plane tool's parameters, per the schema the model actually sends: a
/// `query` parameter *is* the search capability, a `url` parameter *is*
/// the fetch capability. The name heuristic — "which plane tool *is* the
/// search one?" — would be the name game the design killed; the parameters
/// are what the model calls the tool with.
fn has_param(def: &Value, param: &str) -> bool {
    def["function"]["parameters"]["properties"][param].is_object()
}

fn is_search(def: &Value) -> bool {
    has_param(def, "query")
}

fn is_fetch(def: &Value) -> bool {
    has_param(def, "url")
}

/// The resolved picture for one engine: what the chat sees (`tools`), the
/// engine's own plane definitions as they are (`plane` — the drawer's
/// candidates), whether switchchat's search is armed, and where the list
/// came from.
pub struct ToolList {
    pub tools: Vec<Value>,
    pub plane: Vec<Value>,
    pub search_armed: bool,
    pub source: Source,
}

/// Resolve the tool list for `engine`: the engine's plane, switchchat's
/// own definitions, and the per-capability decision that picks the winner
/// of each. `(definitions, plane, armed, source)`.
///
/// Each capability is decided independently: the user's choice wins; with
/// none, the engine's tool is what's there when its plane exposes the
/// capability, switchchat's otherwise (search only when armed — fetch is
/// always supplied). The engine's remaining tools ride as they are. No
/// merge, no dedupe: the decision happens before the list is built, so
/// the two sources never meet in one list.
pub fn list_tools<H: Http>(cfg: &Config, engine: &Engine, http: &H, tc: &ToolConfig) -> ToolList {
    let key = cfg.api_key().ok().flatten();
    let plane = if engine.tools.as_ref().is_some_and(|t| t.is_off()) {
        Vec::new()
    } else {
        plane_list(cfg, engine, http, &key).unwrap_or_default()
    };
    let armed = effective_search_url(cfg, tc);
    let search_armed = armed.is_some();

    let plane_search = plane.iter().find(|d| is_search(d));
    let plane_fetch = plane.iter().find(|d| is_fetch(d));

    let mut defs = Vec::new();
    match tc.decision(CAP_SEARCH).unwrap_or("") {
        "switchchat" => {
            if search_armed {
                defs.push(builtin_search_def());
            }
        }
        "engine" => {
            if let Some(d) = plane_search {
                defs.push(d.clone());
            }
        }
        // No decision (or an unrecognized one): the engine's if it exposes
        // search, switchchat's when armed.
        _ => {
            if let Some(d) = plane_search {
                defs.push(d.clone());
            } else if search_armed {
                defs.push(builtin_search_def());
            }
        }
    }
    match tc.decision(CAP_FETCH).unwrap_or("") {
        "switchchat" => defs.push(builtin_fetch_def()),
        "engine" => {
            if let Some(d) = plane_fetch {
                defs.push(d.clone());
            }
        }
        _ => {
            if let Some(d) = plane_fetch {
                defs.push(d.clone());
            } else {
                defs.push(builtin_fetch_def());
            }
        }
    }
    // The engine's remaining tools ride as they are — nothing to decide.
    for d in &plane {
        if is_search(d) || is_fetch(d) {
            continue;
        }
        defs.push(d.clone());
    }

    let source = if plane.is_empty() {
        SRC_BUILTIN
    } else {
        SRC_ENGINE
    };
    ToolList {
        tools: defs,
        plane,
        search_armed,
        source,
    }
}

fn plane_list<H: Http>(
    cfg: &Config,
    engine: &Engine,
    http: &H,
    key: &Option<String>,
) -> Option<Vec<Value>> {
    let _ = cfg;
    let mut candidates: Vec<(String, String)> = Vec::new();
    if let Some((list, execute, _)) = custom_plane(engine) {
        candidates.push((list, execute));
    }
    candidates.push((LLAMA.list.into(), LLAMA.execute.into()));
    candidates.push((OMLX.list.into(), OMLX.execute.into()));
    for (list, _execute) in candidates {
        let url = format!("{}{list}", engine.base_url());
        if let Some(body) = http.get(&url, key.as_deref()) {
            let defs = normalize_definitions(&body);
            if !defs.is_empty() {
                return Some(defs);
            }
        }
    }
    None
}

/// Execute one tool call. `(content, is_error, source)`.
///
/// Name-based: switchchat's own tools (`web_search`, `web_fetch`) run on
/// the executor — unless the decision says the engine's does, or, undecided,
/// the engine's plane answers the name first (a 404 *is* the check).
/// Everything else runs on the engine's plane. An unknown tool is the last
/// resort's honest answer — no sibling to blame, no fall-through lie.
pub fn execute_tool<H: Http, E: Executor>(
    cfg: &Config,
    engine: &Engine,
    tool: &str,
    arguments: &Value,
    http: &H,
    executor: &E,
    tc: &ToolConfig,
) -> (String, bool, Source) {
    let key = cfg.api_key().ok().flatten();
    let off = engine.tools.as_ref().is_some_and(|t| t.is_off());

    if matches!(tool, "web_search" | "web_fetch") {
        let cap = if tool == "web_search" {
            CAP_SEARCH
        } else {
            CAP_FETCH
        };
        match tc.decision(cap).unwrap_or("") {
            "switchchat" => return builtin_result(executor, tool, arguments),
            // "engine" or undecided: the engine's plane first when it can
            // answer the name, switchchat's otherwise.
            _ => {
                if !off {
                    if let Some((content, is_error)) =
                        plane_execute(engine, tool, arguments, http, &key)
                    {
                        return (content, is_error, SRC_ENGINE);
                    }
                }
                return builtin_result(executor, tool, arguments);
            }
        }
    }
    // The engine's plane for everything else.
    if !off {
        if let Some((content, is_error)) = plane_execute(engine, tool, arguments, http, &key) {
            return (content, is_error, SRC_ENGINE);
        }
    }
    (format!("unknown tool: {tool}"), true, SRC_BUILTIN)
}

fn builtin_result<E: Executor>(
    executor: &E,
    tool: &str,
    arguments: &Value,
) -> (String, bool, Source) {
    match executor.execute(tool, arguments) {
        Ok(c) => (c, false, SRC_BUILTIN),
        Err(e) => (e, true, SRC_BUILTIN),
    }
}

fn plane_execute<H: Http>(
    engine: &Engine,
    tool: &str,
    arguments: &Value,
    http: &H,
    key: &Option<String>,
) -> Option<(String, bool)> {
    let mut candidates: Vec<(String, String)> = Vec::new();
    if let Some((_, execute, args_key)) = custom_plane(engine) {
        candidates.push((execute, args_key));
    }
    candidates.push((LLAMA.execute.into(), LLAMA.args_key.into()));
    candidates.push((OMLX.execute.into(), OMLX.args_key.into()));
    for (path, args_key) in candidates {
        let url = format!("{}{path}", engine.base_url());
        let body = if path == OMLX.execute {
            json!({ "tool_name": tool, "arguments": arguments })
        } else {
            let mut b = serde_json::Map::new();
            b.insert("tool".into(), json!(tool));
            b.insert(args_key, arguments.clone());
            Value::Object(b)
        };
        if let Some(resp) = http.post(&url, key.as_deref(), &body) {
            if let Some(text) = resp.get("plain_text_response").and_then(Value::as_str) {
                return Some((text.to_string(), false));
            }
            if let Some(text) = resp.get("content").and_then(Value::as_str) {
                let err = resp
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                return Some((text.to_string(), err));
            }
            // 200 with no result field: the plane answered, the tool ran,
            // and it failed — the error envelope (llama.cpp:
            // {"error": "Error executing tool fetch: …"}). Surface it as the
            // tool's error result. An unknown tool is a 404 (None before we
            // get here), so a fall-through still means "no plane here".
            // The old code dropped the envelope and fell through to the
            // builtin, which answered "unknown tool: fetch_fetch" — the
            // real reason (a failed fetch) swallowed, the model told the
            // harness didn't recognize the tool.
            if let Some(err) = resp.get("error") {
                let text = err
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| err.to_string());
                return Some((text, true));
            }
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Engine, ModelSource, Service};
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeHttp {
        gets: HashMap<String, Value>,
        posts: HashMap<String, Value>,
        post_log: Mutex<Vec<String>>,
    }
    impl FakeHttp {
        fn new() -> Self {
            Self {
                gets: HashMap::new(),
                posts: HashMap::new(),
                post_log: Mutex::new(vec![]),
            }
        }
    }
    impl Http for FakeHttp {
        fn get(&self, url: &str, _key: Option<&str>) -> Option<Value> {
            self.gets.get(url).cloned()
        }
        fn post(&self, url: &str, _key: Option<&str>, body: &Value) -> Option<Value> {
            self.post_log.lock().unwrap().push(format!("{url} {body}"));
            self.posts.get(url).cloned()
        }
    }

    struct FakeExecutor;
    impl Executor for FakeExecutor {
        fn execute(&self, tool: &str, arguments: &Value) -> Result<String, String> {
            match tool {
                "web_search" => Ok(format!(
                    "results for {}",
                    arguments.get("query").and_then(Value::as_str).unwrap_or("")
                )),
                "web_fetch" => Ok(format!(
                    "fetched {}",
                    arguments.get("url").and_then(Value::as_str).unwrap_or("")
                )),
                other => Err(format!("unknown tool: {other}")),
            }
        }
    }

    fn engine(name: &str, port: u16) -> Engine {
        Engine {
            name: name.into(),
            short: name.into(),
            host: "127.0.0.1".into(),
            port,
            models: ModelSource::Api("/v1/models".into()),
            service: Service::default(),
            state: None,
            log: None,
            post_swap: vec![],
            tools: None,
        }
    }

    fn cfg(engines: Vec<Engine>) -> Config {
        Config {
            listen: "127.0.0.1".into(),
            port: 0,
            token_file: None,
            api_key_file: None,
            tools: None,
            engines,
        }
    }

    /// A llama-shaped plane list with the two capability tools: a
    /// `query`-parameter search and a `url`-parameter fetch, plus a plain
    /// tool with neither.
    fn full_plane(search: &str, fetch: &str) -> Value {
        json!([
            { "tool": search, "definition": { "type": "function", "function": { "name": search, "parameters": { "type": "object", "properties": { "query": { "type": "string" } } } } } },
            { "tool": fetch, "definition": { "type": "function", "function": { "name": fetch, "parameters": { "type": "object", "properties": { "url": { "type": "string" } } } } } },
            { "tool": "notes", "definition": { "type": "function", "function": { "name": "notes" } } }
        ])
    }

    fn names(defs: &[Value]) -> Vec<String> {
        defs.iter()
            .map(|d| d["function"]["name"].as_str().unwrap_or("?").to_string())
            .collect()
    }

    #[test]
    fn normalizes_llama_and_omlx_shapes() {
        let llama = json!([{ "tool": "search", "definition": { "type": "function", "function": { "name": "search" } } }]);
        assert_eq!(normalize_definitions(&llama).len(), 1);
        let omlx = json!({ "tools": [{ "name": "web_search", "description": "search", "parameters": { "type": "object" } }] });
        let defs = normalize_definitions(&omlx);
        assert_eq!(defs[0]["function"]["name"], "web_search");
    }

    #[test]
    fn the_engine_plane_wins_and_no_sibling_leaks_in() {
        let llama = engine("LLAMA", 8080);
        let splash = engine("SPLASH", 8082);
        let c = cfg(vec![llama.clone(), splash.clone()]);
        // SPLASH's own plane answers.
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8082/tools".into(),
            json!([{ "tool": "t", "definition": { "type": "function" } }]),
        );
        let list = list_tools(&c, &splash, &http, &ToolConfig::default());
        assert_eq!(list.source, SRC_ENGINE);
        assert_eq!(list.plane.len(), 1);
        // A sibling answers — SPLASH's list is its own (the builtin) alone.
        let mut http2 = FakeHttp::new();
        http2.gets.insert(
            "http://127.0.0.1:8080/v1/mcp/tools".into(),
            json!({ "tools": [{ "name": "mcp_search", "parameters": {} }] }),
        );
        let list = list_tools(&c, &splash, &http2, &ToolConfig::default());
        assert_eq!(list.source, SRC_BUILTIN);
        assert!(list.plane.is_empty());
        assert!(
            list.tools
                .iter()
                .any(|d| d["function"]["name"] == "web_fetch")
        );
        // Nobody answers → builtin.
        let list = list_tools(&c, &splash, &FakeHttp::new(), &ToolConfig::default());
        assert_eq!(list.source, SRC_BUILTIN);
        assert!(
            list.tools
                .iter()
                .any(|d| d["function"]["name"] == "web_fetch")
        );
    }

    #[test]
    fn the_decision_picks_each_capabilities_source() {
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8080/tools".into(),
            full_plane("searxng_web_search", "fetch_fetch"),
        );
        let armed = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            ..Default::default()
        };
        // No decision: the engine's tools are what's there — both
        // capabilities, plus the plain tool riding along.
        let list = list_tools(&c, &llama, &http, &armed);
        assert_eq!(
            names(&list.tools),
            ["searxng_web_search", "fetch_fetch", "notes"]
        );
        assert_eq!(list.source, SRC_ENGINE);
        // fetch → switchchat: the engine's fetch leaves, web_fetch joins.
        let mut tc = armed.clone();
        tc.overrides = vec![("fetch".into(), "switchchat".into())];
        let list = list_tools(&c, &llama, &http, &tc);
        assert_eq!(
            names(&list.tools),
            ["searxng_web_search", "web_fetch", "notes"]
        );
        // search → switchchat: the engine's search leaves, web_search joins.
        tc.overrides = vec![("search".into(), "switchchat".into())];
        let list = list_tools(&c, &llama, &http, &tc);
        assert_eq!(names(&list.tools), ["web_search", "fetch_fetch", "notes"]);
        // Both → switchchat: the engine contributes nothing but `notes`.
        tc.overrides = vec![
            ("search".into(), "switchchat".into()),
            ("fetch".into(), "switchchat".into()),
        ];
        let list = list_tools(&c, &llama, &http, &tc);
        assert_eq!(names(&list.tools), ["web_search", "web_fetch", "notes"]);
    }

    #[test]
    fn an_engine_decision_with_no_engine_tool_leaves_the_capability_out() {
        // The decision is the resolver's only pruning rule: search →
        // engine, the plane exposes no search → search leaves. Fetch is
        // undecided and the plane's fetch_fetch (a url-param tool) is
        // what's there → it stays.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!([{ "tool": "fetch_fetch", "definition": { "type": "function", "function": { "name": "fetch_fetch", "parameters": { "type": "object", "properties": { "url": { "type": "string" } } } } } }]),
        );
        let tc = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            overrides: vec![("search".into(), "engine".into())],
            ..Default::default()
        };
        let list = list_tools(&c, &llama, &http, &tc);
        assert_eq!(names(&list.tools), ["fetch_fetch"]);
        // Tier 3 — no plane at all: the word "engine" on a capability the
        // engine can't do empties it. The drawer's row never disappears
        // (it renders capabilities, not the resolved list), so the flip is
        // reversible — the old one-way door.
        let list = list_tools(&c, &llama, &FakeHttp::new(), &tc);
        assert_eq!(list.source, SRC_BUILTIN);
        assert_eq!(names(&list.tools), ["web_fetch"]);
    }

    #[test]
    fn switchchat_fills_the_gaps_a_plane_leaves() {
        // The plane exposes one plain tool (no params — neither capability)
        // and search is armed: web_search joins (the engine exposes no
        // search), web_fetch joins (no url-param tool). Not armed → no
        // web_search; the plane's list alone plus fetch.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!([{ "tool": "fetch_fetch", "definition": { "type": "function", "function": { "name": "fetch_fetch" } } }]),
        );
        let armed = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            ..Default::default()
        };
        let list = list_tools(&c, &llama, &http, &armed);
        assert_eq!(list.source, SRC_ENGINE);
        assert_eq!(
            names(&list.tools),
            ["web_search", "web_fetch", "fetch_fetch"]
        );
        let list = list_tools(&c, &llama, &http, &ToolConfig::default());
        assert_eq!(names(&list.tools), ["web_fetch", "fetch_fetch"]);
    }

    #[test]
    fn tier3_search_is_gated_on_the_url() {
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let list = list_tools(&c, &llama, &FakeHttp::new(), &ToolConfig::default());
        assert!(
            !list
                .tools
                .iter()
                .any(|d| d["function"]["name"] == "web_search"),
            "no url anywhere — search stays off"
        );
        let tc = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            ..Default::default()
        };
        let list = list_tools(&c, &llama, &FakeHttp::new(), &tc);
        assert!(
            list.tools
                .iter()
                .any(|d| d["function"]["name"] == "web_search")
        );
        assert!(list.search_armed);
    }

    #[test]
    fn request_config_wins_over_engines_json() {
        let mut c = cfg(vec![]);
        c.tools = Some(crate::config::ToolsConfig {
            builtin: Some(crate::config::BuiltinTools {
                search: Some(crate::config::SearchTools {
                    searxng_url: "http://from-config:8080".into(),
                }),
                fetch: Some(crate::config::FetchTools { max_length: 5000 }),
            }),
        });
        let tc = ToolConfig {
            search_url: Some(" http://from-request:8080 ".into()),
            fetch_max: Some(9999),
            ..Default::default()
        };
        assert_eq!(
            effective_search_url(&c, &tc).as_deref(),
            Some("http://from-request:8080")
        );
        assert_eq!(effective_fetch_max(&c, &tc), 9999);
        let empty = ToolConfig::default();
        assert_eq!(
            effective_search_url(&c, &empty).as_deref(),
            Some("http://from-config:8080")
        );
        assert_eq!(effective_fetch_max(&c, &empty), 5000);
        // A blank request url falls back to config — not to "off".
        let blank = ToolConfig {
            search_url: Some("  ".into()),
            ..Default::default()
        };
        assert_eq!(
            effective_search_url(&c, &blank).as_deref(),
            Some("http://from-config:8080")
        );
    }

    #[test]
    fn execute_uses_llama_params_key_and_omlx_arguments() {
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.posts.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!({ "plain_text_response": "ok" }),
        );
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "notes",
            &json!({"query": "x"}),
            &http,
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!((content.as_str(), is_error, src), ("ok", false, SRC_ENGINE));
        assert!(http.post_log.lock().unwrap()[0].contains("\"params\""));
    }

    #[test]
    fn builtin_names_run_on_switchchat_unless_the_engine_answers() {
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        // No plane: web_search → the executor.
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "web_search",
            &json!({"query": "q"}),
            &FakeHttp::new(),
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!(
            (content.as_str(), is_error, src),
            ("results for q", false, SRC_BUILTIN)
        );
        // The plane exposes the name, undecided → the plane's answers first.
        let mut http = FakeHttp::new();
        http.posts.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!({ "plain_text_response": "plane did it" }),
        );
        let (content, _, src) = execute_tool(
            &c,
            &llama,
            "web_search",
            &json!({"query": "q"}),
            &http,
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!((content.as_str(), src), ("plane did it", SRC_ENGINE));
        // The decision switchchat → the executor's, the plane skipped.
        let tc = ToolConfig {
            overrides: vec![("search".into(), "switchchat".into())],
            ..Default::default()
        };
        let (content, _, src) = execute_tool(
            &c,
            &llama,
            "web_search",
            &json!({"query": "q"}),
            &http,
            &FakeExecutor,
            &tc,
        );
        assert_eq!((content.as_str(), src), ("results for q", SRC_BUILTIN));
        // The decision engine → the plane's.
        let tc = ToolConfig {
            overrides: vec![("search".into(), "engine".into())],
            ..Default::default()
        };
        let (content, _, src) = execute_tool(
            &c,
            &llama,
            "web_search",
            &json!({"query": "q"}),
            &http,
            &FakeExecutor,
            &tc,
        );
        assert_eq!((content.as_str(), src), ("plane did it", SRC_ENGINE));
    }

    #[test]
    fn a_non_builtin_name_runs_on_the_plane() {
        // The engine's own search tool — the name isn't switchchat's, so no
        // decision is consulted: the plane runs it.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.posts.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!({ "plain_text_response": "plane did it" }),
        );
        let (content, _, src) = execute_tool(
            &c,
            &llama,
            "searxng_web_search",
            &json!({"query": "q"}),
            &http,
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!((content.as_str(), src), ("plane did it", SRC_ENGINE));
    }

    #[test]
    fn a_plane_error_envelope_surfaces_instead_of_falling_through() {
        // llama.cpp answers 200 + {"error": …} when the tool ran and the
        // fetch failed. The envelope must become the tool's error result —
        // not fall through to the builtin, which would answer "unknown tool:
        // fetch_fetch" and swallow the real reason (the model saw exactly
        // that lie and reported the harness as broken).
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.posts.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!({ "error": "Error executing tool fetch: Failed to fetch robots.txt" }),
        );
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "fetch_fetch",
            &json!({"url": "https://x"}),
            &http,
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!(
            content,
            "Error executing tool fetch: Failed to fetch robots.txt"
        );
        assert!(is_error);
        assert_eq!(src, SRC_ENGINE);
        // The builtin never got a chance to say "unknown tool".
        assert!(!content.contains("unknown tool"));
    }

    #[test]
    fn a_silent_plane_still_falls_through_to_the_builtin() {
        // The other half of the contract: no plane answer at all (404s,
        // transport failure) is still "no plane here" — the executor's
        // honest "unknown tool" answers.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "nope",
            &json!({}),
            &FakeHttp::new(), // no rules — every plane silent
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!(
            (content.as_str(), is_error, src),
            ("unknown tool: nope", true, SRC_BUILTIN)
        );
    }

    /// The live shape of the cap bug: a page whose bootstrap is a JSON
    /// island. A `<`/`>` flip keeps the island's text, and the fetch cap
    /// means the model sees only the island — GitHub's releases page strips
    /// to `{"imports":...` and the model keeps fetching (splash.log: eight
    /// rounds of 20k-char fetch results, then the cap). The raw-text
    /// contents, the comment, and the attribute `>` all stay out; the page
    /// text survives; entities decode.
    #[test]
    fn strip_tags_drops_bootstrap_and_keeps_the_page() {
        let html = r#"<!DOCTYPE html>
<html><head>
<script type="importmap">{"imports":{"@github/wp-runtime":"https://x/y.js"}}</script>
<style>body{color:red}</style>
<meta charset="utf-8">
</head>
<body>
<!-- a comment with <markup> inside -->
<h1>Releases</h1>
<p>Latest stable: v1.2.0 &amp; nightlies — em&#8212;dash, apos&apos; and quot.&lt;tag&gt;</p>
<div title="attr &gt; leak">Body text.</div>
<script>var x = 1;</script>
<p>After the script.</p>
</body></html>"#;
        let text = strip_tags(html);
        assert!(
            !text.contains("imports"),
            "the import map is bootstrap, not text: {text}"
        );
        assert!(!text.contains("color:red"), "CSS is bootstrap, not text");
        assert!(!text.contains("a comment"), "comments are not text");
        assert!(!text.contains("<markup>"), "comment markup is not text");
        assert!(
            !text.contains("attr > leak"),
            "a quoted > doesn't end the tag"
        );
        assert!(!text.contains("DOCTYPE"), "the doctype is not text");
        assert!(text.contains("Releases"), "the page text survives");
        assert!(
            text.contains("Body text."),
            "text after an attribute-laden tag survives"
        );
        assert!(
            text.contains("After the script."),
            "text after a script survives"
        );
        assert!(
            text.contains("v1.2.0 & nightlies — em—dash, apos' and quot.<tag>"),
            "entities decode: {text}"
        );
    }

    #[test]
    fn builtin_search_and_fetch_execute() {
        let splash = engine("SPLASH", 8082);
        let c = cfg(vec![splash.clone()]);
        let (content, _, src) = execute_tool(
            &c,
            &splash,
            "web_search",
            &json!({"query": "weather"}),
            &FakeHttp::new(),
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!(
            (content.as_str(), src),
            ("results for weather", SRC_BUILTIN)
        );
        let (content, _, _) = execute_tool(
            &c,
            &splash,
            "web_fetch",
            &json!({"url": "http://x"}),
            &FakeHttp::new(),
            &FakeExecutor,
            &ToolConfig::default(),
        );
        assert_eq!(content, "fetched http://x");
    }
}

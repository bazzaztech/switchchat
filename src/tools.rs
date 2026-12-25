//! The tool plane (§4.10): a three-tier resolver — engine plane → sibling
//! plane → builtin — normalizing every shape to OpenAI function
//! definitions at the boundary.
//!
//! Planes probed, in order: a per-engine `tools` override (`{list, execute,
//! args_key}`), llama.cpp (`GET /tools`, `POST /tools {tool, params}` →
//! `plain_text_response`), oMLX (`GET /v1/mcp/tools`, `POST /v1/mcp/execute
//! {tool_name, arguments}` → `{content, is_error}`). First 200 wins.
//! Tier 3 is the builtin executor (`web_search` via SearXNG, `web_fetch`
//! length-capped) so tools work on any engine, plane or not.
//!
//! HTTP and builtin execution sit behind seams so tests assert sequences
//! against fakes, like `control.rs`.

use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Config, Engine, EngineTools};

/// Where a definition / execution came from.
pub type Source = &'static str;
pub const SRC_ENGINE: Source = "engine";
pub const SRC_SIBLING: Source = "sibling";
pub const SRC_BUILTIN: Source = "builtin";

/// HTTP seam for plane calls.
pub trait Http {
    fn get(&self, url: &str, key: Option<&str>) -> Option<Value>;
    fn post(&self, url: &str, key: Option<&str>, body: &Value) -> Option<Value>;
}

/// Builtin executor seam (tier 3). The v2 MCP host slots in here.
pub trait Builtin {
    fn search(&self, query: &str) -> Result<String, String>;
    fn fetch(&self, url: &str, max_length: usize) -> Result<String, String>;
}

/// Builtin tool config riding on the request (§4.10) — the browser's
/// settings: the SearXNG URL, the fetch cap, and the user-authored override
/// map (tool name → "search"|"fetch"). The request wins over engines.json,
/// which stays the headless default. The override map is *routing*: the
/// named plane tool keeps its definition (name, description, parameters)
/// and its execution moves to the builtin — the plane's schema is richer
/// than the builtin's, and `url`/`query` are the one argument both speak.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolConfig {
    pub search_url: Option<String>,
    pub fetch_max: Option<usize>,
    pub overrides: Vec<(String, String)>,
}

impl ToolConfig {
    /// The builtin kind the user routed this tool to, if any.
    pub fn override_kind(&self, tool: &str) -> Option<&str> {
        self.overrides
            .iter()
            .find(|(name, _)| name == tool)
            .map(|(_, kind)| kind.as_str())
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

pub struct RealBuiltin {
    pub searxng_url: Option<String>,
}
impl Builtin for RealBuiltin {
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

/// Crude tag stripper for web_fetch: keep text, drop markup.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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

/// The builtin definitions this config enables (§4.10 tier 3).
pub fn builtin_definitions(search_url: Option<&str>) -> Vec<Value> {
    let mut defs = Vec::new();
    if let Some(url) = search_url {
        if !url.trim().is_empty() {
            defs.push(json!({
                "type": "function",
                "function": {
                    "name": "web_search",
                    "description": "Search the web via SearXNG and return results.",
                    "parameters": { "type": "object", "properties": { "query": { "type": "string" } }, "required": ["query"] }
                }
            }));
        }
    }
    defs.push(json!({
        "type": "function",
        "function": {
            "name": "web_fetch",
            "description": "Fetch a URL and return its text content (length-capped).",
            "parameters": { "type": "object", "properties": { "url": { "type": "string" } }, "required": ["url"] }
        }
    }));
    defs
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

/// Resolve tool definitions for `engine`: its plane, then siblings', then
/// the builtin set. `(definitions, source)`.
pub fn list_tools<H: Http>(
    cfg: &Config,
    engine: &Engine,
    http: &H,
    tc: &ToolConfig,
) -> (Vec<Value>, Source, Option<String>) {
    if engine.tools.as_ref().is_some_and(|t| t.is_off()) {
        return (Vec::new(), SRC_BUILTIN, None);
    }
    let key = cfg.api_key().ok().flatten();
    // Tier 1: the engine itself.
    if let Some(defs) = plane_list(cfg, engine, http, &key, SRC_ENGINE) {
        return (
            with_builtin_search(defs, cfg, tc),
            SRC_ENGINE,
            Some(engine.name.clone()),
        );
    }
    // Tier 2: siblings in config order.
    for sib in &cfg.engines {
        if sib.name == engine.name || sib.tools.as_ref().is_some_and(|t| t.is_off()) {
            continue;
        }
        if let Some(defs) = plane_list(cfg, sib, http, &key, SRC_SIBLING) {
            return (
                with_builtin_search(defs, cfg, tc),
                SRC_SIBLING,
                Some(sib.name.clone()),
            );
        }
    }
    // Tier 3: builtin. The list is the only place `tc` touches here — the
    // override map routes *execution*; definitions are untouched. One
    // exception: "engine" on a builtin name means "the engine does it" —
    // and tier 3 has no engine tools, so the name leaves the list.
    let mut defs = builtin_definitions(effective_search_url(cfg, tc).as_deref());
    defs.retain(|d| {
        let n = d["function"]["name"].as_str().unwrap_or("");
        tc.override_kind(n) != Some("engine")
    });
    (defs, SRC_BUILTIN, None)
}

/// The floor (§4.10): a plane's list gains the builtin's `web_search`
/// when search is armed (a SearXNG url is configured). The override map
/// routes tools the engine *exposes* — but an engine that exposes no
/// search at all would otherwise never offer one, armed or not. Deduped
/// by name: a plane that exposes `web_search` introduces itself, and the
/// builtin's is redundant. `web_fetch` is NOT merged — it stays the
/// dark-plane floor, because merging it would put two fetches on every
/// plane'd machine; the one who wants builtin fetch routes an existing
/// tool instead.
///
/// "engine" on `web_search` suppresses the merge: the user said *the
/// engine does web_search here* — and where the engine has no search,
/// that means the tool leaves the list. Per-engine control of the armed
/// search, through the same map as everything else.
fn with_builtin_search(defs: Vec<Value>, cfg: &Config, tc: &ToolConfig) -> Vec<Value> {
    let Some(url) = effective_search_url(cfg, tc) else {
        return defs;
    };
    if tc.override_kind("web_search") == Some("engine") {
        return defs;
    }
    let has_search = defs.iter().any(|d| d["function"]["name"] == "web_search");
    if has_search {
        return defs;
    }
    let mut defs = defs;
    defs.extend(
        builtin_definitions(Some(&url))
            .into_iter()
            .filter(|d| d["function"]["name"] == "web_search"),
    );
    defs
}

fn plane_list<H: Http>(
    cfg: &Config,
    engine: &Engine,
    http: &H,
    key: &Option<String>,
    _src: Source,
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
pub fn execute_tool<H: Http, B: Builtin>(
    cfg: &Config,
    engine: &Engine,
    tool: &str,
    arguments: &Value,
    http: &H,
    builtin: &B,
    tc: &ToolConfig,
) -> (String, bool, Source) {
    // User-authored routing (§4.10): the name is in the override map → it
    // runs on switchchat, planes skipped. The builtin ignores arguments it
    // doesn't know; `url`/`query` are the one argument both speak. The map
    // is keyed on the exact name the model calls, so no definition swap is
    // needed — and no plane can win the name by accident.
    if let Some(kind) = tc.override_kind(tool) {
        let result = match kind {
            "search" => {
                let query = arguments.get("query").and_then(Value::as_str).unwrap_or("");
                builtin.search(query)
            }
            _ => {
                let url = arguments.get("url").and_then(Value::as_str).unwrap_or("");
                builtin.fetch(url, effective_fetch_max(cfg, tc))
            }
        };
        return match result {
            Ok(c) => (c, false, SRC_BUILTIN),
            Err(e) => (e, true, SRC_BUILTIN),
        };
    }
    let key = cfg.api_key().ok().flatten();
    let mut owners: Vec<(&Engine, Source)> = vec![(engine, SRC_ENGINE)];
    owners.extend(
        cfg.engines
            .iter()
            .filter(|e| e.name != engine.name)
            .map(|e| (e, SRC_SIBLING)),
    );
    for (owner, src) in owners {
        if owner.tools.as_ref().is_some_and(|t| t.is_off()) {
            continue;
        }
        if let Some((content, is_error)) = plane_execute(owner, tool, arguments, http, &key) {
            return (content, is_error, src);
        }
    }
    // Tier 3: builtin.
    match tool {
        "web_search" => {
            let query = arguments.get("query").and_then(Value::as_str).unwrap_or("");
            match builtin.search(query) {
                Ok(c) => (c, false, SRC_BUILTIN),
                Err(e) => (e, true, SRC_BUILTIN),
            }
        }
        "web_fetch" => {
            let url = arguments.get("url").and_then(Value::as_str).unwrap_or("");
            match builtin.fetch(url, effective_fetch_max(cfg, tc)) {
                Ok(c) => (c, false, SRC_BUILTIN),
                Err(e) => (e, true, SRC_BUILTIN),
            }
        }
        _ => (format!("unknown tool: {tool}"), true, SRC_BUILTIN),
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

    struct FakeBuiltin;
    impl Builtin for FakeBuiltin {
        fn search(&self, q: &str) -> Result<String, String> {
            Ok(format!("results for {q}"))
        }
        fn fetch(&self, url: &str, _max: usize) -> Result<String, String> {
            Ok(format!("fetched {url}"))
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

    #[test]
    fn normalizes_llama_and_omlx_shapes() {
        let llama = json!([{ "tool": "search", "definition": { "type": "function", "function": { "name": "search" } } }]);
        assert_eq!(normalize_definitions(&llama).len(), 1);
        let omlx = json!({ "tools": [{ "name": "web_search", "description": "search", "parameters": { "type": "object" } }] });
        let defs = normalize_definitions(&omlx);
        assert_eq!(defs[0]["function"]["name"], "web_search");
    }

    #[test]
    fn list_prefers_engine_plane_then_sibling_then_builtin() {
        let llama = engine("LLAMA", 8080);
        let splash = engine("SPLASH", 8082);
        let c = cfg(vec![llama.clone(), splash.clone()]);
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8082/tools".into(),
            json!([{ "tool": "t", "definition": { "type": "function" } }]),
        );
        let (defs, src, _) = list_tools(&c, &splash, &http, &ToolConfig::default());
        assert_eq!(src, SRC_ENGINE);
        assert_eq!(defs.len(), 1);
        // SPLASH down (no /tools), LLAMA sibling answers via oMLX shape.
        let mut http2 = FakeHttp::new();
        http2.gets.insert(
            "http://127.0.0.1:8080/v1/mcp/tools".into(),
            json!({ "tools": [{ "name": "mcp_search", "parameters": {} }] }),
        );
        let (defs, src, _) = list_tools(&c, &splash, &http2, &ToolConfig::default());
        assert_eq!(src, SRC_SIBLING);
        assert_eq!(defs[0]["function"]["name"], "mcp_search");
        // Nobody answers → builtin.
        let (defs, src, _) = list_tools(&c, &splash, &FakeHttp::new(), &ToolConfig::default());
        assert_eq!(src, SRC_BUILTIN);
        assert!(defs.iter().any(|d| d["function"]["name"] == "web_fetch"));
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
            "search",
            &json!({"query": "x"}),
            &http,
            &FakeBuiltin,
            &ToolConfig::default(),
        );
        assert_eq!((content.as_str(), is_error, src), ("ok", false, SRC_ENGINE));
        assert!(http.post_log.lock().unwrap()[0].contains("\"params\""));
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
            &FakeBuiltin,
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
    fn engine_option_suppresses_the_armed_search() {
        // "engine" on web_search = the engine does it. Merged path: the
        // builtin's doesn't join. Tier-3 path: with no engine tools behind
        // the word, the name leaves the list entirely — fetch stays.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!([{ "tool": "fetch_fetch", "definition": { "type": "function", "function": { "name": "fetch_fetch" } } }]),
        );
        let tc = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            overrides: vec![("web_search".into(), "engine".into())],
            ..Default::default()
        };
        let (defs, _, _) = list_tools(&c, &llama, &http, &tc);
        let names: Vec<&str> = defs
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["fetch_fetch"], "suppressed — the merge skipped");
        // Tier 3: no plane at all, suppressed → fetch stays, search leaves.
        let (defs, src, _) = list_tools(&c, &llama, &FakeHttp::new(), &tc);
        assert_eq!(src, SRC_BUILTIN);
        let names: Vec<&str> = defs
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["web_fetch"], "tier 3 keeps fetch, drops search");
    }

    #[test]
    fn armed_search_joins_a_planes_list() {
        // The floor (§4.10): search armed → web_search joins the plane's
        // list, so an engine that exposes no search still offers one.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.gets.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!([{ "tool": "fetch_fetch", "definition": { "type": "function", "function": { "name": "fetch_fetch" } } }]),
        );
        let tc = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            ..Default::default()
        };
        let (defs, src, _) = list_tools(&c, &llama, &http, &tc);
        assert_eq!(src, SRC_ENGINE);
        let names: Vec<&str> = defs
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["fetch_fetch", "web_search"]);
        // Not armed → the plane's list alone.
        let (defs, _, _) = list_tools(&c, &llama, &http, &ToolConfig::default());
        assert_eq!(defs.len(), 1);
        // The plane already exposes web_search → it introduces itself, no
        // duplicate appended.
        let mut http2 = FakeHttp::new();
        http2.gets.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!([
                { "tool": "fetch_fetch", "definition": { "type": "function", "function": { "name": "fetch_fetch" } } },
                { "tool": "web_search", "definition": { "type": "function", "function": { "name": "web_search" } } }
            ]),
        );
        let (defs, _, _) = list_tools(&c, &llama, &http2, &tc);
        assert_eq!(
            defs.iter()
                .filter(|d| d["function"]["name"] == "web_search")
                .count(),
            1
        );
    }

    #[test]
    fn a_user_override_routes_the_tool_to_the_builtin() {
        // The plane answers fetch_fetch with "ok" — and the user's override
        // map says fetch. The builtin wins: planes are skipped for the
        // named tool, and the plane's definition never changes (the map
        // routes execution; the model keeps the richer plane schema).
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let mut http = FakeHttp::new();
        http.posts.insert(
            "http://127.0.0.1:8080/tools".into(),
            json!({ "plain_text_response": "plane did it" }),
        );
        let tc = ToolConfig {
            overrides: vec![("fetch_fetch".into(), "fetch".into())],
            ..Default::default()
        };
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "fetch_fetch",
            &json!({"url": "https://x"}),
            &http,
            &FakeBuiltin,
            &tc,
        );
        assert_eq!(content, "fetched https://x"); // FakeBuiltin's fetch, not the plane's
        assert!(!is_error);
        assert_eq!(src, SRC_BUILTIN);
    }

    #[test]
    fn an_override_search_uses_the_builtin_search() {
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let tc = ToolConfig {
            overrides: vec![("searxng_web_search".into(), "search".into())],
            ..Default::default()
        };
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "searxng_web_search",
            &json!({"query": "q"}),
            &FakeHttp::new(),
            &FakeBuiltin,
            &tc,
        );
        assert_eq!(content, "results for q");
        assert!(!is_error);
        assert_eq!(src, SRC_BUILTIN);
    }

    #[test]
    fn tier3_search_is_gated_on_the_request_url() {
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let (defs, _, _) = list_tools(&c, &llama, &FakeHttp::new(), &ToolConfig::default());
        assert!(
            !defs.iter().any(|d| d["function"]["name"] == "web_search"),
            "no url anywhere — search stays off"
        );
        let tc = ToolConfig {
            search_url: Some("http://sxg:8080".into()),
            ..Default::default()
        };
        let (defs, _, _) = list_tools(&c, &llama, &FakeHttp::new(), &tc);
        assert!(defs.iter().any(|d| d["function"]["name"] == "web_search"));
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
    fn a_silent_plane_still_falls_through_to_the_builtin() {
        // The other half of the contract: no plane answer at all (404s,
        // transport failure) is still "no plane here" — the builtin answers.
        let llama = engine("LLAMA", 8080);
        let c = cfg(vec![llama.clone()]);
        let (content, is_error, src) = execute_tool(
            &c,
            &llama,
            "nope",
            &json!({}),
            &FakeHttp::new(), // no rules — every plane silent
            &FakeBuiltin,
            &ToolConfig::default(),
        );
        assert_eq!(
            (content.as_str(), is_error, src),
            ("unknown tool: nope", true, SRC_BUILTIN)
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
            &FakeBuiltin,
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
            &FakeBuiltin,
            &ToolConfig::default(),
        );
        assert_eq!(content, "fetched http://x");
    }
}

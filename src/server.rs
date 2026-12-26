//! The HTTP server: routing, the token gate, embedded assets, JSON.
//!
//! Deliberately small — no framework, no async. One thread per connection
//! (a chat server for a family and a LAN of one user is not a C10K problem),
//! a hand-rolled request-line parse, and a pure-pipe relay added in 2.3.
//!
//! Routes:
//!   GET /               the embedded web UI (public — it's inert bytes)
//!   GET /api/health     liveness (gated)
//!   GET /api/engines    the catalog (gated)
//!   POST /api/chat      the relay (gated, relay.rs)
//!   POST /api/engines/:name/:op   control (gated, control.rs)
//!     ops: start · stop · restart · swap {key} · load {model} · unload {model}

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::catalog::Catalog;
use crate::config::Config;
use crate::control::{Controller, default_swap_key};
use crate::relay;
use serde_json::{Value, json};

const INDEX_HTML: &str = include_str!("../web/index.html");
const STYLE_CSS: &str = include_str!("../web/style.css");
const APP_JS: &str = include_str!("../web/app.js");
const MARKED_JS: &[u8] = include_bytes!("../web/marked.min.js");
const FAVICON_SVG: &str = include_str!("../web/favicon.svg");
const FAVICON_PNG: &[u8] = include_bytes!("../web/switchchat.png");

/// Static assets embedded at compile time: path → (content type, bytes).
fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/" | "/index.html" => Some(("text/html; charset=utf-8", INDEX_HTML.as_bytes())),
        "/style.css" => Some(("text/css; charset=utf-8", STYLE_CSS.as_bytes())),
        "/app.js" => Some(("application/javascript; charset=utf-8", APP_JS.as_bytes())),
        "/marked.min.js" => Some(("application/javascript; charset=utf-8", MARKED_JS)),
        "/favicon.svg" => Some(("image/svg+xml", FAVICON_SVG.as_bytes())),
        "/favicon.png" => Some(("image/png", FAVICON_PNG)),
        "/switchchat.png" => Some(("image/png", FAVICON_PNG)),
        _ => None,
    }
}

/// An accepted-and-parsed HTTP request. Only what we need.
struct Request {
    method: String,
    target: String,
    /// header names lowercased
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Parse the request head: request line + headers up to the blank line.
/// The body (if any) is left for the reader to consume.
fn parse_request<R: BufRead>(reader: &mut R) -> std::io::Result<Option<Request>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None); // clean EOF before any request
    }
    let mut parts = line.trim_end().splitn(3, ' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut req = Request {
        method,
        target,
        headers: Vec::new(),
    };
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break; // end of head
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            req.headers
                .push((name.trim().to_lowercase(), value.trim().to_string()));
        }
    }
    Ok(Some(req))
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn json(stream: &mut TcpStream, status: &str, body: &str) {
    respond(stream, status, "application/json", body.as_bytes());
}

/// A JSON error body, escaped properly (never hand-format JSON).
fn json_err(stream: &mut TcpStream, status: &str, msg: &str) {
    json(stream, status, &json!({ "error": msg }).to_string());
}

/// Max request body (chat history / control params). Bounds the
/// `vec![0u8; len]` allocation a client can force via Content-Length.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Read a request body capped at `MAX_BODY_BYTES`. Err carries the
/// HTTP status line to answer with.
fn read_body<R: BufRead>(reader: &mut R, req: &Request) -> Result<Vec<u8>, &'static str> {
    let len: usize = req
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY_BYTES {
        return Err("413 Payload Too Large");
    }
    let mut body = vec![0u8; len];
    if len > 0 && reader.read_exact(&mut body).is_err() {
        return Err("400 Bad Request");
    }
    Ok(body)
}

/// The path part of a request target, sans query string / fragment.
fn path_of(target: &str) -> &str {
    target.split(['?', '#']).next().unwrap_or("/")
}

/// The query string of a request target, sans fragment.
fn query_of(target: &str) -> &str {
    target
        .split_once('?')
        .map(|(_, q)| q.split('#').next().unwrap_or(""))
        .unwrap_or("")
}

/// Percent-decode a query value (the browser's URLSearchParams encodes;
/// a hand-typed curl might not — both arrive here).
fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            ) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse the builtin tool config from a query string (§4.10):
/// `search_url=…&fetch_max=…&overrides=cap:source,cap:source` — the
/// per-engine decision map, capability (`search`|`fetch`) → source
/// (`engine`|`switchchat`).
fn tool_config_from_query(q: &str) -> crate::tools::ToolConfig {
    let mut tc = crate::tools::ToolConfig::default();
    for pair in q.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let v = pct_decode(v);
        match k {
            "search_url" => tc.search_url = Some(v),
            "fetch_max" => tc.fetch_max = v.parse().ok(),
            "overrides" => {
                for item in v.split(',') {
                    if let Some((name, kind)) = item.split_once(':') {
                        let name = name.trim();
                        let kind = kind.trim();
                        if !name.is_empty() && !kind.is_empty() {
                            tc.overrides.push((name.to_string(), kind.to_string()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    tc
}

// ── routes ────────────────────────────────────────────────────────────────

fn authorized(req: &Request, token: &str) -> bool {
    let Some(t) = req
        .header("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    // Constant-time compare: a plain `==` leaks the token byte-by-byte
    // via timing on a shared-LAN gate.
    if t.len() != token.len() {
        return false;
    }
    t.bytes()
        .zip(token.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// Route one request to completion. Returns after the response is flushed.
fn route(stream: &mut TcpStream, cfg: &Config, ctrl: &dyn Controller) {
    let mut reader = BufReader::new(stream.try_clone().expect("tcp clone"));
    let req = match parse_request(&mut reader) {
        Ok(Some(req)) => req,
        _ => {
            respond(stream, "400 Bad Request", "text/plain", b"bad request");
            return;
        }
    };

    let path = path_of(&req.target);

    // The UI itself is public: it's inert bytes. Everything under /api is
    // gated on the shared token. No token configured (file missing) → the
    // gate is open; that's the dev-mode escape hatch.
    if req.method == "GET" {
        if let Some((ctype, bytes)) = asset(path) {
            respond(stream, "200 OK", ctype, bytes);
            return;
        }
    }

    let token = cfg.token().ok().flatten();
    if let Some(token) = &token {
        if !authorized(&req, token) {
            json_err(stream, "401 Unauthorized", "unauthorized");
            return;
        }
    }

    // Tool plane (§4.10) — routed before the control matcher, which
    // swallows every POST /api/engines/:name/:op.
    if req.method == "GET" {
        if let Some(rest) = path.strip_prefix("/api/engines/") {
            if let Some(name) = rest.strip_suffix("/tools") {
                tools_list(stream, cfg, name, query_of(&req.target));
                return;
            }
        }
    }

    // POST /api/engines/:name/:op — the control seam's web face (4.2).
    if req.method == "POST" {
        if let Some(rest) = path.strip_prefix("/api/engines/") {
            let Some((name, op)) = rest.split_once('/') else {
                json_err(stream, "404 Not Found", "not found");
                return;
            };
            let body = match read_body(&mut reader, &req) {
                Ok(b) => b,
                Err(status) => {
                    json_err(stream, status, "bad body");
                    return;
                }
            };
            if op == "tool-execute" {
                tool_execute(stream, cfg, name, &body, query_of(&req.target));
                return;
            }
            control_op(stream, cfg, ctrl, name, op, &body);
            return;
        }
    }

    match (req.method.as_str(), path) {
        ("GET", "/api/health") => json(stream, "200 OK", r#"{"status":"ok"}"#),
        ("GET", "/api/engines") => {
            let catalog = Catalog::build(cfg);
            json(stream, "200 OK", &catalog.to_json());
        }
        ("POST", "/api/chat") => {
            let body = match read_body(&mut reader, &req) {
                Ok(b) => b,
                Err(status) => {
                    json_err(stream, status, "bad body");
                    return;
                }
            };
            relay::chat(cfg, stream, &body);
        }
        _ => json_err(stream, "404 Not Found", "not found"),
    }
}

/// `GET /api/engines/:name/tools` — the resolved picture (§4.10). `tools`
/// is what the chat sends: each capability's winner per the request's
/// decision map (search_url / fetch_max ride along; the request wins over
/// engines.json), plus the engine's remaining tools. `plane` is the engine's
/// own definitions as they are — the drawer's candidates. `search_armed`
/// is the effective SearXNG state (request or engines.json), so the drawer
/// never guesses it from the browser's settings alone.
fn tools_list(stream: &mut TcpStream, cfg: &Config, name: &str, query: &str) {
    let Some(engine) = cfg
        .engines
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
    else {
        json_err(stream, "404 Not Found", &format!("unknown engine: {name}"));
        return;
    };
    let tc = tool_config_from_query(query);
    let list = crate::tools::list_tools(cfg, engine, &crate::tools::RealHttp, &tc);
    json(
        stream,
        "200 OK",
        &json!({
            "engine": engine.name,
            "source": list.source,
            "tools": list.tools,
            "plane": list.plane,
            "search_armed": list.search_armed,
        })
        .to_string(),
    );
}

/// `POST /api/engines/:name/tool-execute` — `{tool, arguments}` →
/// `{content, is_error, source}` (§4.10). Name-based: switchchat's tools
/// run on the executor (built with the effective SearXNG URL and fetch
/// cap — the request wins over engines.json), everything else on the
/// engine's plane. The decision map shapes the list, not this.
fn tool_execute(stream: &mut TcpStream, cfg: &Config, name: &str, body: &[u8], query: &str) {
    let Some(engine) = cfg
        .engines
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
    else {
        json_err(stream, "404 Not Found", &format!("unknown engine: {name}"));
        return;
    };
    let params: Value = serde_json::from_slice(body).unwrap_or(json!({}));
    let Some(tool) = params.get("tool").and_then(Value::as_str) else {
        json_err(stream, "400 Bad Request", "needs a tool");
        return;
    };
    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
    let tc = tool_config_from_query(query);
    let executor = crate::tools::BuiltinExecutor {
        searxng_url: crate::tools::effective_search_url(cfg, &tc),
        fetch_max: crate::tools::effective_fetch_max(cfg, &tc),
    };
    let (content, is_error, source) = crate::tools::execute_tool(
        cfg,
        engine,
        tool,
        &arguments,
        &crate::tools::RealHttp,
        &executor,
        &tc,
    );
    json(stream, "200 OK", &json!({ "content": content, "is_error": is_error, "source": source, "engine": engine.name }).to_string());
}

/// `POST /api/engines/:name/:op` — resolve, validate, act, report. A failed
/// operation is a 502 with the controller's message (the switch-gate popup
/// shows it verbatim); a bad request is a 400; an unknown engine or op is a
/// 404. Elapsed seconds ride along — swaps and cold loads are patient ops.
fn control_op(
    stream: &mut TcpStream,
    cfg: &Config,
    ctrl: &dyn Controller,
    name: &str,
    op: &str,
    body: &[u8],
) {
    let engine = cfg
        .engines
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name));
    let Some(engine) = engine else {
        json_err(stream, "404 Not Found", &format!("unknown engine: {name}"));
        return;
    };
    let params: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(_) => {
                json(stream, "400 Bad Request", r#"{"error":"bad request body"}"#);
                return;
            }
        }
    };

    let started = std::time::Instant::now();
    let result = match op {
        "start" => ctrl.start(engine),
        "stop" => ctrl.stop(engine),
        "restart" => ctrl.restart(engine),
        "swap" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .map(String::from)
                .or_else(|| default_swap_key(engine));
            match key {
                Some(k) => ctrl.swap(engine, &k),
                None => {
                    json(stream, "400 Bad Request", r#"{"error":"swap needs a key"}"#);
                    return;
                }
            }
        }
        "load" | "unload" => {
            let model = params.get("model").and_then(Value::as_str);
            match model {
                Some(m) => {
                    if op == "load" {
                        ctrl.load_model(engine, m)
                    } else {
                        ctrl.unload_model(engine, m)
                    }
                }
                None => {
                    json(stream, "400 Bad Request", r#"{"error":"needs a model"}"#);
                    return;
                }
            }
        }
        _ => {
            json_err(stream, "404 Not Found", &format!("unknown op: {op}"));
            return;
        }
    };

    match result {
        Ok(()) => json(
            stream,
            "200 OK",
            &json!({
                "ok": true,
                "engine": engine.name,
                "op": op,
                "elapsed_s": started.elapsed().as_secs(),
            })
            .to_string(),
        ),
        Err(e) => json(
            stream,
            "502 Bad Gateway",
            &json!({ "error": e.to_string(), "engine": engine.name, "op": op }).to_string(),
        ),
    }
}

// ── the server ────────────────────────────────────────────────────────────

/// A running server (or one bound for testing). Dropping stops it.
pub struct Server {
    port: u16,
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Server {
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Bind and start accepting with a live controller. The accept thread exits
/// when `done` flips or the listener errors (Drop drops it, which closes the
/// listener).
fn start(cfg: Config, listener: TcpListener) -> Server {
    let ctrl: std::sync::Arc<dyn Controller> =
        std::sync::Arc::new(crate::control::Control::live(cfg.clone()));
    start_with(cfg, listener, ctrl)
}

/// …or with an injected controller (tests swap in a fake).
fn start_with(cfg: Config, listener: TcpListener, ctrl: std::sync::Arc<dyn Controller>) -> Server {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let done = Arc::new(AtomicBool::new(false));
    let cfg = Arc::new(cfg);
    let done_for_thread = Arc::clone(&done);
    let handle = std::thread::spawn(move || {
        // Poll so Drop's flag gets noticed; a blocking accept would pin
        // the thread until the next connection.
        listener
            .set_nonblocking(true)
            .expect("listener nonblocking");
        loop {
            if done_for_thread.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).expect("stream blocking");
                    // Bound a slow/dribbling request head; the relay sets
                    // its own (shorter) read timeout on the upstream.
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
                    let cfg = Arc::clone(&cfg);
                    let ctrl = Arc::clone(&ctrl);
                    std::thread::spawn(move || {
                        let mut stream = stream;
                        route(&mut stream, &cfg, &*ctrl);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
    Server {
        port,
        done,
        handle: Some(handle),
    }
}

/// The production entry point: generate the token on first run, bind
/// `cfg.port`, serve until killed.
pub fn serve(cfg: &Config) -> std::io::Result<()> {
    if let Ok(Some(token)) = crate::config::ensure_token(cfg) {
        let path = cfg.token_file.as_deref().unwrap_or("?");
        println!("switchchat: generated token → {path}");
        println!("switchchat: token: {token}");
        println!("switchchat: (the browser will ask for it once)");
    }
    let listener = TcpListener::bind((cfg.listen.as_str(), cfg.port))?;
    let server = start(cfg.clone(), listener);
    println!(
        "switchchat listening on {}:{} (pid {})",
        cfg.listen,
        server.port(),
        std::process::id()
    );
    // Block forever; Ctrl-C ends the process. A clean shutdown hook
    // (drop the listener, drain in-flight) can come with Phase 4.
    loop {
        std::thread::park();
    }
}

// ── tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Engine;
    use crate::mock::{MockConfig, MockEngine};
    use std::io::Read;
    use std::sync::Mutex;

    const TOKEN: &str = "test-token";

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A config pointing at a mock engine (optionally) plus one dead engine.
    fn test_config(mock: Option<&MockEngine>) -> (Config, TempDir) {
        // Unique per test thread: cargo runs tests in parallel in one process,
        // and a shared dir means one test's Drop deletes another's token file.
        let name = std::thread::current()
            .name()
            .unwrap_or("t")
            .replace(':', "_");
        let dir =
            std::env::temp_dir().join(format!("switchchat-server-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        let mut engines = Vec::new();
        if let Some(m) = mock {
            let addr = m.base_url();
            let addr = addr.trim_start_matches("http://");
            let (host, port) = addr.split_once(':').unwrap();
            engines.push(crate::config::Engine {
                name: "MOCK".into(),
                short: "m".into(),
                host: host.into(),
                port: port.trim_end_matches('/').parse().unwrap(),
                models: crate::config::ModelSource::Api("/v1/models".into()),
                service: crate::config::Service::default(),
                state: None,
                log: None,
                post_swap: vec![],
                tools: None,
            });
        }
        // Always a dead engine: port 9 (discard), nothing listening.
        engines.push(crate::config::Engine {
            name: "DEAD".into(),
            short: "d".into(),
            host: "127.0.0.1".into(),
            port: 9,
            models: crate::config::ModelSource::Api("/v1/models".into()),
            service: crate::config::Service::default(),
            state: None,
            log: None,
            post_swap: vec![],
            tools: None,
        });
        (
            Config {
                listen: "127.0.0.1".into(),
                port: 0,
                token_file: Some(dir.join("token").to_string_lossy().into_owned()),
                api_key_file: None,
                tools: None,
                engines,
            },
            TempDir(dir),
        )
    }

    /// Minimal HTTP client for assertions.
    fn get(port: u16, path: &str, token: Option<&str>) -> (u16, String) {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut stream = stream;
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(t) = token {
            req.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, body.to_string())
    }

    #[test]
    fn health_and_gate() {
        let (cfg, _dir) = test_config(None);
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let (status, body) = get(server.port(), "/api/health", Some(TOKEN));
        assert_eq!(status, 200);
        assert_eq!(body, r#"{"status":"ok"}"#);

        let (status, _) = get(server.port(), "/api/health", None);
        assert_eq!(status, 401);

        let (status, _) = get(server.port(), "/api/health", Some("wrong"));
        assert_eq!(status, 401);

        let (status, body) = get(server.port(), "/api/nope", Some(TOKEN));
        assert_eq!(status, 404);
        assert!(body.contains("not found"));
    }

    #[test]
    fn index_is_public_html() {
        let (cfg, _dir) = test_config(None);
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let (status, body) = get(server.port(), "/", None);
        assert_eq!(status, 200);
        assert!(body.contains("<!doctype html>"));

        // Every embedded asset answers without a token.
        for path in ["/style.css", "/app.js", "/marked.min.js"] {
            let (status, _) = get(server.port(), path, None);
            assert_eq!(status, 200, "{path}");
        }
    }

    #[test]
    fn engines_endpoint_lists_mock_and_dead() {
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model", "status": {"value": "loaded"}})],
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let (status, body) = get(server.port(), "/api/engines", Some(TOKEN));
        assert_eq!(status, 200, "body: {body}");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();

        let engines = value["engines"].as_array().unwrap();
        assert_eq!(engines.len(), 2);

        let mock_engine = &engines[0];
        assert_eq!(mock_engine["name"], "MOCK");
        assert_eq!(mock_engine["up"], true);
        assert_eq!(mock_engine["models"][0]["id"], "mock-model");
        assert_eq!(mock_engine["models"][0]["state"], "loaded");

        let dead = &engines[1];
        assert_eq!(dead["name"], "DEAD");
        assert_eq!(dead["up"], false);
        assert_eq!(dead["models"].as_array().unwrap().len(), 0);
    }

    // ── relay (2.3 / 2.4) ────────────────────────────────────────────────────

    /// POST /api/chat, return the open stream (caller reads / drops at will).
    fn post_chat(port: u16, body: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let req = format!(
            "POST /api/chat HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        stream
    }

    /// Read until the accumulated bytes contain `needle` (or EOF).
    fn read_until(stream: &mut TcpStream, needle: &str) -> String {
        let mut acc = String::new();
        let mut buf = [0u8; 4096];
        while !acc.contains(needle) {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            acc.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        acc
    }

    /// Wait for in-flight relays to drain (up to ~5s).
    fn relays_drain() -> bool {
        for _ in 0..50 {
            if crate::relay::active_relays() == 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    }

    fn chat_body(engine: &str) -> String {
        format!(
            r#"{{"engine":"{engine}","model":"mock-model","messages":[{{"role":"user","content":"hi"}}],"params":{{"temperature":0.5}}}}"#
        )
    }

    #[test]
    fn chat_streams_the_full_stream() {
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas: vec![
                serde_json::json!({"reasoning_content": "hmm "}),
                serde_json::json!({"content": "hello "}),
                serde_json::json!({"content": "world"}),
            ],
            timings: Some(serde_json::json!({"predicted_per_second": 42.0})),
            ..Default::default()
        });
        relay_full_stream_assertions(mock);
    }

    /// Chunked transfer-encoding, head + chunks in one write — the single
    /// segment a fast llama.cpp router produces. Regression: the relay's
    /// chunk-header parser used raw `read`, so the payload got swallowed
    /// into the size line and the stream died silently in ~0.2s.
    #[test]
    fn chat_streams_a_chunked_stream() {
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas: vec![
                serde_json::json!({"reasoning_content": "hmm "}),
                serde_json::json!({"content": "hello "}),
                serde_json::json!({"content": "world"}),
            ],
            timings: Some(serde_json::json!({"predicted_per_second": 42.0})),
            chunked: true,
            ..Default::default()
        });
        relay_full_stream_assertions(mock);
    }

    fn relay_full_stream_assertions(mock: MockEngine) {
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let mut stream = post_chat(server.port(), &chat_body("MOCK"));
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();

        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "head: {head}");
        assert!(head.contains("text/event-stream"));
        // Byte-for-byte: every event arrives, in order, terminated by [DONE].
        let r = body.find("hmm ").unwrap();
        let h = body.find("hello ").unwrap();
        let w = body.find("world").unwrap();
        assert!(r < h && h < w, "order: {r} {h} {w}");
        assert!(body.contains("predicted_per_second"));
        assert!(body.trim_end().ends_with("data: [DONE]"), "body: {body}");
        assert!(relays_drain());
    }

    /// The usage chunk (§4.6): the engine reports token usage in a final
    /// chunk with empty `choices`; the relay ferries it like any bytes.
    #[test]
    fn chat_relays_the_usage_chunk() {
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas: vec![serde_json::json!({"content": "hello"})],
            usage: Some(serde_json::json!({
                "prompt_tokens": 120,
                "completion_tokens": 5,
                "total_tokens": 125
            })),
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let mut stream = post_chat(server.port(), &chat_body("MOCK"));
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();

        let (_head, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(body.contains("prompt_tokens"), "body: {body}");
        let u = body.find("prompt_tokens").unwrap();
        let d = body.find("data: [DONE]").unwrap();
        assert!(u < d, "usage chunk must precede [DONE]");
        assert!(relays_drain());
    }

    /// The engine dies mid-reply: head + deltas, then the socket closes with
    /// no terminator — no final chunk, no `[DONE]`. The relay ferries what
    /// arrived and leaves. (The pump saw an EOF — in chunked framing that
    /// earns the log line; this mock is close-delimited, where EOF is the
    /// terminator shape, so the *browser's* missing `[DONE]` is the witness.)
    /// From the browser's side the reader simply ends: the only signal is
    /// the *missing* finish_reason, which is why the frontend tracks it
    /// (§4.6 stream integrity).
    #[test]
    fn chat_survives_an_engine_that_dies_mid_stream() {
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas: vec![
                serde_json::json!({"content": "half "}),
                serde_json::json!({"content": "a thought"}),
            ],
            cut_mid_stream: true,
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let mut stream = post_chat(server.port(), &chat_body("MOCK"));
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap(); // clean EOF — that's the bug

        let (_head, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(
            body.contains("half ") && body.contains("a thought"),
            "body: {body}"
        );
        assert!(
            !body.contains("[DONE]"),
            "the cut stream must not end in [DONE]"
        );
        assert!(relays_drain(), "relay never noticed the dead engine");
    }

    #[test]
    fn chat_rejects_bad_requests() {
        let (cfg, _dir) = test_config(None);
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        // No model/messages (engine exists → validation reaches the body).
        let mut stream = post_chat(server.port(), r#"{"engine":"DEAD"}"#);
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 400"), "raw: {raw}");

        // Unknown engine.
        let mut stream = post_chat(server.port(), &chat_body("NOPE"));
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 404"), "raw: {raw}");
        assert!(raw.contains("unknown engine"));
    }

    #[test]
    fn chat_abort_mid_stream_breaks_the_pipe() {
        // 20 events, 60ms apart: the client reads a couple, hangs up. The
        // relay's next write hits EPIPE; the relay must leave within seconds.
        let deltas: Vec<_> = (0..20)
            .map(|i| serde_json::json!({"content": format!("tok {i} ")}))
            .collect();
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas,
            chunk_delay: std::time::Duration::from_millis(60),
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let mut stream = post_chat(server.port(), &chat_body("MOCK"));
        let got = read_until(&mut stream, "tok 2 ");
        assert!(got.contains("tok 0"), "saw: {got}");
        drop(stream); // the user hits stop

        assert!(relays_drain(), "relay never noticed the broken pipe");
    }

    #[test]
    fn chat_cold_load_disconnect_is_polled_away() {
        // Engine goes silent for 6s (cold load). The client reads the head,
        // hangs up. No write will ever happen, so only the polled probe can
        // discover the dead browser — within one POLL_READ tick.
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas: vec![serde_json::json!({"content": "late"})],
            cold_load: std::time::Duration::from_secs(6),
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let mut stream = post_chat(server.port(), &chat_body("MOCK"));
        let head = read_until(&mut stream, "\r\n\r\n");
        assert!(head.starts_with("HTTP/1.1 200"));
        drop(stream);

        // First poll tick is ≤2s out; allow slack for loaded machines.
        assert!(relays_drain(), "relay survived the whole cold load");
    }

    #[test]
    fn chat_slow_client_loses_nothing() {
        // 60 events, 8ms apart; the client stalls 300ms before reading.
        // Kernel buffers absorb it — everything must still arrive, in order.
        let deltas: Vec<_> = (0..60)
            .map(|i| serde_json::json!({"content": format!("t{i} ")}))
            .collect();
        let mock = MockEngine::start(MockConfig {
            models: vec![serde_json::json!({"id": "mock-model"})],
            deltas,
            timings: Some(serde_json::json!({"predicted_per_second": 7.0})),
            chunk_delay: std::time::Duration::from_millis(8),
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let mut stream = post_chat(server.port(), &chat_body("MOCK"));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();

        let (_head, body) = raw.split_once("\r\n\r\n").unwrap();
        for i in 0..60 {
            assert!(body.contains(&format!("t{i} ")), "missing token {i}");
        }
        assert_eq!(body.matches("data: ").count(), 62); // 60 + timings + [DONE]
    }

    // ── control endpoints (4.2) ────────────────────────────────────────────

    /// A scripted controller: records "op ENGINE arg", optionally fails.
    struct FakeController {
        log: Arc<Mutex<Vec<String>>>,
        fail: Mutex<std::collections::BTreeMap<String, String>>,
    }

    impl FakeController {
        fn new() -> (FakeController, Arc<Mutex<Vec<String>>>) {
            let log = Arc::new(Mutex::new(Vec::new()));
            (
                FakeController {
                    log: log.clone(),
                    fail: Mutex::new(std::collections::BTreeMap::new()),
                },
                log,
            )
        }
        fn fail_with(&mut self, key: &str, msg: &str) {
            self.fail
                .lock()
                .unwrap()
                .insert(key.to_string(), msg.to_string());
        }
        fn rec(&self, op: &str, engine: &Engine, arg: &str) -> crate::config::Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{op} {} {arg}", engine.name));
            match self
                .fail
                .lock()
                .unwrap()
                .get(&format!("{}:{op}", engine.name))
            {
                Some(msg) => Err(msg.as_str().into()),
                None => Ok(()),
            }
        }
    }

    impl Controller for FakeController {
        fn start(&self, e: &Engine) -> crate::config::Result<()> {
            self.rec("start", e, "")
        }
        fn stop(&self, e: &Engine) -> crate::config::Result<()> {
            self.rec("stop", e, "")
        }
        fn restart(&self, e: &Engine) -> crate::config::Result<()> {
            self.rec("restart", e, "")
        }
        fn swap(&self, e: &Engine, key: &str) -> crate::config::Result<()> {
            self.rec("swap", e, key)
        }
        fn load_model(&self, e: &Engine, model: &str) -> crate::config::Result<()> {
            self.rec("load", e, model)
        }
        fn unload_model(&self, e: &Engine, model: &str) -> crate::config::Result<()> {
            self.rec("unload", e, model)
        }
    }

    /// Config with a SPLASH registry engine (temp registry + key file) and
    /// an LLAMA api engine; token gate on.
    fn control_fixture(tag: &str) -> (Config, TempDir) {
        use crate::config::{Engine, ModelSource, Service};
        let dir =
            std::env::temp_dir().join(format!("switchchat-ctl-web-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("registry.json"),
            serde_json::json!({
                "default": "alpha",
                "models": {
                    "alpha": { "model": "local/alpha", "served_name": "Alpha" },
                    "beta":  { "model": "local/beta",  "served_name": "Beta" }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("token"), format!("{TOKEN}\n")).unwrap();
        let cfg = Config {
            listen: "127.0.0.1".into(),
            port: 0,
            token_file: Some(dir.join("token").display().to_string()),
            api_key_file: None,
            tools: None,
            engines: vec![
                Engine {
                    name: "SPLASH".into(),
                    short: "s".into(),
                    host: "localhost".into(),
                    port: 8082,
                    models: ModelSource::Registry {
                        file: dir.join("registry.json").display().to_string(),
                        current_key_file: Some(dir.join("current-key").display().to_string()),
                    },
                    service: Service {
                        launchd: Some("com.local.splash-server".into()),
                        systemd: None,
                    },
                    state: None,
                    log: None,
                    post_swap: vec![],
                    tools: None,
                },
                Engine {
                    name: "LLAMA.CPP".into(),
                    short: "l".into(),
                    host: "localhost".into(),
                    port: 8080,
                    models: ModelSource::Api("/v1/models".into()),
                    service: Service {
                        launchd: Some("com.local.llama-server".into()),
                        systemd: None,
                    },
                    state: None,
                    log: None,
                    post_swap: vec![],
                    tools: None,
                },
            ],
        };
        (cfg, TempDir(dir))
    }

    fn post_json(port: u16, path: &str, body: &str, token: Option<&str>) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            token
                .map(|t| format!("Authorization: Bearer {t}\r\n"))
                .unwrap_or_default(),
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, body.to_string())
    }

    #[test]
    fn control_ops_route_and_record() {
        let (cfg, _dir) = control_fixture("ops");
        let (ctrl, log) = FakeController::new();
        let server = start_with(
            cfg,
            TcpListener::bind("127.0.0.1:0").unwrap(),
            Arc::new(ctrl),
        );

        for op in ["start", "stop", "restart"] {
            let (status, body) = post_json(
                server.port(),
                &format!("/api/engines/LLAMA.CPP/{op}"),
                "",
                Some(TOKEN),
            );
            assert_eq!(status, 200, "{op}: {body}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["op"], op);
            assert_eq!(v["engine"], "LLAMA.CPP");
        }
        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                "start LLAMA.CPP ".to_string(),
                "stop LLAMA.CPP ".to_string(),
                "restart LLAMA.CPP ".to_string(),
            ]
        );
    }

    #[test]
    fn swap_carries_the_key_or_defaults() {
        let (cfg, _dir) = control_fixture("swap");
        let (ctrl, log) = FakeController::new();
        let server = start_with(
            cfg,
            TcpListener::bind("127.0.0.1:0").unwrap(),
            Arc::new(ctrl),
        );

        let (status, _) = post_json(
            server.port(),
            "/api/engines/SPLASH/swap",
            r#"{"key":"beta"}"#,
            Some(TOKEN),
        );
        assert_eq!(status, 200);
        let (status, _) = post_json(server.port(), "/api/engines/SPLASH/swap", "{}", Some(TOKEN));
        assert_eq!(status, 200);

        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                "swap SPLASH beta".to_string(),
                "swap SPLASH alpha".to_string()
            ]
        );
    }

    #[test]
    fn load_unload_need_a_model() {
        let (cfg, _dir) = control_fixture("load");
        let (ctrl, log) = FakeController::new();
        let server = start_with(
            cfg,
            TcpListener::bind("127.0.0.1:0").unwrap(),
            Arc::new(ctrl),
        );

        let (status, body) = post_json(
            server.port(),
            "/api/engines/LLAMA.CPP/load",
            "{}",
            Some(TOKEN),
        );
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("needs a model"));

        let (status, _) = post_json(
            server.port(),
            "/api/engines/LLAMA.CPP/load",
            r#"{"model":"m1"}"#,
            Some(TOKEN),
        );
        assert_eq!(status, 200);
        let (status, _) = post_json(
            server.port(),
            "/api/engines/LLAMA.CPP/unload",
            r#"{"model":"m1"}"#,
            Some(TOKEN),
        );
        assert_eq!(status, 200);

        assert_eq!(
            log.lock().unwrap().clone(),
            vec![
                "load LLAMA.CPP m1".to_string(),
                "unload LLAMA.CPP m1".to_string()
            ]
        );
    }

    #[test]
    fn control_404s_and_the_gate() {
        let (cfg, _dir) = control_fixture("404");
        let (ctrl, _log) = FakeController::new();
        let server = start_with(
            cfg,
            TcpListener::bind("127.0.0.1:0").unwrap(),
            Arc::new(ctrl),
        );

        // unknown engine
        let (status, body) = post_json(server.port(), "/api/engines/NOPE/start", "", Some(TOKEN));
        assert_eq!(status, 404);
        assert!(body.contains("unknown engine"));

        // unknown op
        let (status, body) = post_json(
            server.port(),
            "/api/engines/LLAMA.CPP/frobnicate",
            "",
            Some(TOKEN),
        );
        assert_eq!(status, 404);
        assert!(body.contains("unknown op"));

        // the gate applies
        let (status, _) = post_json(server.port(), "/api/engines/LLAMA.CPP/start", "", None);
        assert_eq!(status, 401);
    }

    #[test]
    fn tools_endpoints_resolve_and_execute() {
        let mock = MockEngine::start(MockConfig {
            tools: Some(serde_json::json!([{
                "tool": "search",
                "definition": { "type": "function", "function": { "name": "search" } }
            }])),
            ..Default::default()
        });
        let (cfg, _dir) = test_config(Some(&mock));
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());

        let (status, body) = get(server.port(), "/api/engines/MOCK/tools", Some(TOKEN));
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["source"], "engine");
        // The plane rides as candidates; the resolved list is the engine's
        // plain tool plus switchchat's fetch (the plane exposes no
        // capability tools, and search is not armed).
        assert_eq!(v["plane"][0]["function"]["name"], "search");
        let names: Vec<&str> = v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["web_fetch", "search"]);
        assert_eq!(v["search_armed"], false);

        let (status, body) = post_json(
            server.port(),
            "/api/engines/MOCK/tool-execute",
            r#"{"tool":"search","arguments":{"query":"weather"}}"#,
            Some(TOKEN),
        );
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["source"], "engine");
        assert!(v["content"].as_str().unwrap().contains("search"));
    }

    #[test]
    fn a_failed_op_is_a_502_with_the_message() {
        let (cfg, _dir) = control_fixture("fail");
        let mut ctrl = FakeController::new().0;
        ctrl.fail_with("SPLASH:swap", "Beta-Served did not announce within 300s");
        let server = start_with(
            cfg,
            TcpListener::bind("127.0.0.1:0").unwrap(),
            Arc::new(ctrl),
        );
        let (status, body) = post_json(
            server.port(),
            "/api/engines/SPLASH/swap",
            r#"{"key":"beta"}"#,
            Some(TOKEN),
        );
        assert_eq!(status, 502);
        assert!(body.contains("did not announce"), "{body}");
        assert!(body.contains("\"op\":\"swap\""));
    }

    #[test]
    fn query_string_still_serves_assets() {
        let (cfg, _dir) = test_config(None);
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());
        let (status, body) = get(server.port(), "/?v=1", None);
        assert_eq!(status, 200);
        assert!(body.contains("<!doctype html>"));
        let (status, _) = get(server.port(), "/api/health?x=1", Some(TOKEN));
        assert_eq!(status, 200);
    }

    #[test]
    fn oversized_body_is_a_413_not_an_allocation() {
        let (cfg, _dir) = test_config(None);
        let server = start(cfg, TcpListener::bind("127.0.0.1:0").unwrap());
        // Declare a body far over the cap but send nothing: the server
        // must answer 413 from the header alone, not block on the body.
        let stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        let mut stream = stream;
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let req = format!(
            "POST /api/chat HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(raw.contains("413"), "{raw}");
    }
}

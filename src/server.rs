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
//!   POST /api/chat      the relay (gated, 2.3)

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::catalog::Catalog;
use crate::config::Config;

const INDEX_HTML: &str = include_str!("../web/index.html");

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
    match reader.read_line(&mut line)? {
        0 => return Ok(None), // clean EOF before any request
        _ => {}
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

// ── routes ────────────────────────────────────────────────────────────────

fn authorized(req: &Request, token: &str) -> bool {
    req.header("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| t == token)
}

/// Route one request to completion. Returns after the response is flushed.
fn route(stream: &mut TcpStream, cfg: &Config) {
    let mut reader = BufReader::new(stream.try_clone().expect("tcp clone"));
    let req = match parse_request(&mut reader) {
        Ok(Some(req)) => req,
        _ => {
            respond(stream, "400 Bad Request", "text/plain", b"bad request");
            return;
        }
    };

    // The UI itself is public: it's inert bytes. Everything under /api is
    // gated on the shared token.
    if req.method == "GET" && (req.target == "/" || req.target == "/index.html") {
        respond(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            INDEX_HTML.as_bytes(),
        );
        return;
    }

    // The UI itself is public: it's inert bytes. Everything under /api is
    // gated on the shared token. No token configured (file missing) → the
    // gate is open; that's the dev-mode escape hatch.
    let token = cfg.token().ok().flatten();
    if let Some(token) = &token {
        if !authorized(&req, token) {
            json(stream, "401 Unauthorized", r#"{"error":"unauthorized"}"#);
            return;
        }
    }

    match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/api/health") => json(stream, "200 OK", r#"{"status":"ok"}"#),
        ("GET", "/api/engines") => {
            let catalog = Catalog::build(cfg);
            json(stream, "200 OK", &catalog.to_json());
        }
        _ => json(stream, "404 Not Found", r#"{"error":"not found"}"#),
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

/// Bind and start accepting. The accept thread exits when `done` flips or
/// the listener errors (Drop drops it, which closes the listener).
fn start(cfg: Config, listener: TcpListener) -> Server {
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
                    let cfg = Arc::clone(&cfg);
                    std::thread::spawn(move || {
                        let mut stream = stream;
                        route(&mut stream, &cfg);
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

/// The production entry point: bind `cfg.port`, serve until killed.
pub fn serve(cfg: &Config) -> std::io::Result<()> {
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
    use crate::mock::{MockConfig, MockEngine};
    use std::io::Write as _;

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
                log: None,
                post_swap: vec![],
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
            log: None,
            post_swap: vec![],
        });
        (
            Config {
                listen: "127.0.0.1".into(),
                port: 0,
                token_file: Some(dir.join("token").to_string_lossy().into_owned()),
                api_key_file: None,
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
}

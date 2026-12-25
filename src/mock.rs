//! A mock inference engine — test harness (design.md §9).
//!
//! A tiny `std::net::TcpListener` that speaks just enough HTTP/1.1 for the
//! engine module and (later) the relay:
//!
//! - `GET /v1/models`            → a canned model list
//! - `POST /v1/chat/completions` → a canned SSE stream (reasoning / content /
//!   timings / `[DONE]`) with a configurable cold-load delay + per-chunk delay
//!
//! Binds an ephemeral port (127.0.0.1:0), runs in a background thread, and shuts
//! down on `Drop`. Tests point an `Engine` at `base_url()` and exercise the real
//! HTTP path — no GPU, no model, no launchd.
//!
//! This module is `#[cfg(test)]`-only; it never ships in the binary.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// What the mock serves.
#[derive(Clone, Default)]
pub struct MockConfig {
    /// Model entries for `GET /v1/models` (each a JSON object, e.g.
    /// `{"id": "...", "status": {"value": "loaded"}}`).
    pub models: Vec<Value>,
    /// `choices[0].delta` objects for `POST /v1/chat/completions`, in order —
    /// each becomes one SSE event (e.g. `{"reasoning_content": "..."}`).
    pub deltas: Vec<Value>,
    /// A final `timings` chunk, appended before `[DONE]`.
    pub timings: Option<Value>,
    /// Sleep before the first SSE byte (cold-load simulation).
    pub cold_load: Duration,
    /// Sleep between SSE events (abort / backpressure timing).
    pub chunk_delay: Duration,
    /// Answer `POST /v1/chat/completions` with `Transfer-Encoding: chunked`
    /// instead of close-delimited — and in a **single write**, head and all.
    /// That single segment is the pattern a fast llama.cpp router actually
    /// produces, and the one that killed the relay's read-based chunk-header
    /// parser (payload swallowed into the size line). Regression coverage.
    pub chunked: bool,
    /// `GET /v1/models/status` payload (oMLX shape: `{"models": [{"id",
    /// "loaded", "is_loading"}]}`). `None` → the mock 404s, like an engine
    /// without the endpoint.
    pub model_status: Option<Value>,
    /// `GET /tools` payload (llama.cpp shape: `[{tool, definition, …}]`).
    /// `None` → 404, like a plane-less engine (Splash).
    pub tools: Option<Value>,
    /// A final `usage` chunk (OpenAI shape: empty `choices`, `usage` object),
    /// appended before `[DONE]`. `None` → the engine doesn't report usage.
    pub usage: Option<Value>,
    /// Die mid-stream: send the head + deltas, then close with **no
    /// terminator** — no final chunk, no `[DONE]`. The engine-crash shape
    /// the frontend must detect (stream ended without finish_reason).
    pub cut_mid_stream: bool,
}

/// A running mock engine on an ephemeral port. Shuts down on drop.
pub struct MockEngine {
    port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockEngine {
    /// Start the mock on 127.0.0.1:0 and return its handle.
    pub fn start(cfg: MockConfig) -> MockEngine {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("local_addr").port();

        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            loop {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        let cfg = cfg.clone();
                        thread::spawn(move || handle_conn(stream, cfg));
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        MockEngine {
            port,
            shutdown,
            handle: Some(handle),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for MockEngine {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

// ----------------------------------------------------------------- request ----

/// Read one HTTP/1.1 request (request line + headers + body) and route it.
fn handle_conn(mut stream: TcpStream, cfg: MockConfig) {
    // The listener is nonblocking for its poll-accept loop, and the accepted
    // socket can inherit O_NONBLOCK — which would make these reads return
    // WouldBlock and read_line bail early (no response → the client sees a
    // reset). Force the handler socket back to blocking.
    let _ = stream.set_nonblocking(false);
    let mut reader = BufReader::new(stream.try_clone().expect("try_clone"));

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 {
            break;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break; // end of headers
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }

    let route = path.split('?').next().unwrap_or("");
    match (method.as_str(), route) {
        ("GET", "/v1/models") => respond_models(&mut stream, &cfg),
        ("GET", "/v1/models/status") => match &cfg.model_status {
            Some(body) => {
                let text = body.to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    text.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(text.as_bytes());
                let _ = stream.flush();
            }
            None => {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
            }
        },
        ("GET", "/tools") => match &cfg.tools {
            Some(body) => {
                let text = body.to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    text.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(text.as_bytes());
                let _ = stream.flush();
            }
            None => {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
            }
        },
        ("POST", "/tools") => {
            // llama.cpp execute: {tool, params} → {plain_text_response}
            let req: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
            let tool = req.get("tool").and_then(Value::as_str).unwrap_or("?");
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let text = json!({ "plain_text_response": format!("{tool}({params})") }).to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                text.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
        }
        ("POST", "/v1/chat/completions") => respond_chat(&mut stream, &cfg),
        _ => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
        }
    }
}

// ---------------------------------------------------------------- responses ----

fn respond_models(stream: &mut TcpStream, cfg: &MockConfig) {
    let body = json!({ "object": "list", "data": cfg.models.clone() }).to_string();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn respond_chat(stream: &mut TcpStream, cfg: &MockConfig) {
    if cfg.chunked {
        respond_chat_chunked(stream, cfg);
        return;
    }
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let _ = stream.flush();

    // cold-load simulation — nothing flows until this elapses
    if cfg.cold_load > Duration::ZERO {
        thread::sleep(cfg.cold_load);
    }

    for delta in &cfg.deltas {
        let chunk = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": null }]
        });
        if stream
            .write_all(format!("data: {chunk}\n\n").as_bytes())
            .is_err()
        {
            return; // client gone — this is the abort path
        }
        let _ = stream.flush();
        if cfg.chunk_delay > Duration::ZERO {
            thread::sleep(cfg.chunk_delay);
        }
    }

    if let Some(timings) = &cfg.timings {
        let chunk = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
            "timings": timings
        });
        let _ = stream.write_all(format!("data: {chunk}\n\n").as_bytes());
        let _ = stream.flush();
    }

    if cfg.cut_mid_stream {
        return; // the engine died — no final chunk, no [DONE]
    }

    if let Some(usage) = &cfg.usage {
        let chunk = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [],
            "usage": usage
        });
        let _ = stream.write_all(format!("data: {chunk}\n\n").as_bytes());
        let _ = stream.flush();
    }

    let _ = stream.write_all(b"data: [DONE]\n\n");
    let _ = stream.flush();
}

/// Chunked variant: every event framed as a chunk, and the whole response
/// (head + chunks + terminator) in ONE write — the single-segment burst a
/// fast router produces.
fn respond_chat_chunked(stream: &mut TcpStream, cfg: &MockConfig) {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    let frame = |event: &str, out: &mut Vec<u8>| {
        out.extend_from_slice(format!("{:x}\r\n{event}\r\n", event.len()).as_bytes());
    };

    for delta in &cfg.deltas {
        let chunk = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": null }]
        });
        frame(&format!("data: {chunk}\n\n"), &mut out);
    }
    if let Some(timings) = &cfg.timings {
        let chunk = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
            "timings": timings
        });
        frame(&format!("data: {chunk}\n\n"), &mut out);
    }
    if let Some(usage) = &cfg.usage {
        let chunk = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "mock",
            "choices": [],
            "usage": usage
        });
        frame(&format!("data: {chunk}\n\n"), &mut out);
    }
    frame("data: [DONE]\n\n", &mut out);
    out.extend_from_slice(b"0\r\n\r\n");

    let _ = stream.write_all(&out); // one segment, head included
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Engine, ModelSource};
    use crate::engine::{ModelState, probe};

    #[test]
    fn probe_the_mock() {
        let mock = MockEngine::start(MockConfig {
            models: vec![
                json!({ "id": "loaded-model", "status": { "value": "loaded" } }),
                json!({ "id": "cold-model", "status": { "value": "unloaded" } }),
            ],
            ..Default::default()
        });
        let engine = Engine {
            name: "MOCK".into(),
            short: "MOCK".into(),
            host: "127.0.0.1".into(),
            port: mock.port(),
            models: ModelSource::Api("api".into()),
            service: Default::default(),
            state: None,
            log: None,
            post_swap: vec![],
            tools: None,
        };
        let status = probe(&engine, None);
        assert!(status.up);
        assert_eq!(status.models.len(), 2);
        assert_eq!(status.models[0].state, ModelState::Loaded);
        assert_eq!(status.models[1].state, ModelState::Cold);
    }

    #[test]
    fn streams_sse_with_cold_load() {
        let mock = MockEngine::start(MockConfig {
            deltas: vec![
                json!({ "reasoning_content": "thinking…" }),
                json!({ "content": "hello" }),
            ],
            timings: Some(json!({ "predicted_per_second": 311.0 })),
            cold_load: Duration::from_millis(150),
            ..Default::default()
        });
        let start = Instant::now();
        let resp = ureq::post(&format!("{}/v1/chat/completions", mock.base_url()))
            .send_string("{}")
            .unwrap();
        let mut buf = String::new();
        resp.into_reader().read_to_string(&mut buf).unwrap();
        let elapsed = start.elapsed();

        assert!(buf.contains("reasoning_content"));
        assert!(buf.contains("hello"));
        assert!(buf.contains("predicted_per_second"));
        assert!(buf.contains("data: [DONE]"));
        assert!(
            elapsed >= Duration::from_millis(150),
            "cold-load delay not respected: {elapsed:?}"
        );
    }
}

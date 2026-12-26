//! `POST /api/chat` — the pure-pipe SSE relay (design.md §6).
//!
//! The rule: **the relay streams bytes; it does not re-serialize.** The browser
//! parses SSE; the relay ferries. The only things it inspects are the response
//! *head* (to forward status/content-type and pick a body framing) and the
//! engine's end-of-stream.
//!
//! The machinery:
//! - **Pure pipe** — body bytes go from upstream socket to downstream socket
//!   unmodified. Chunked transfer-encoding is *transport* framing (decoded),
//!   SSE payloads are data (passed through).
//! - **Flush per chunk** — every read is written and flushed immediately; a
//!   buffered relay adds latency to every token.
//! - **Polled read** — the upstream socket carries a 2s read timeout, so
//!   `read` ticks `WouldBlock` while the engine is silent (cold load). On each
//!   tick we probe the *downstream* socket: browser gone (EOF) → break; alive →
//!   keep waiting. Patience through a multi-minute load, abortability between
//!   chunks.
//! - **Abort = broken pipe** — the user's stop hits the next
//!   `downstream.write` as EPIPE; the failed write *is* the cancel signal. The
//!   upstream response drops, the engine sees its client leave. No cancel
//!   plumbing anywhere.
//! - **Backpressure** — a slow browser blocks `write` → the relay stops reading
//!   → TCP backpressure reaches the engine. No unbounded buffer.

use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::Config;

/// Upstream connect deadline.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The poll interval: how long upstream reads block before we probe downstream.
const POLL_READ: Duration = Duration::from_millis(2000);

/// In-flight relays — observable by tests (no other consumer; it's the only
/// way to assert "the relay thread noticed and left").
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
pub(crate) fn active_relays() -> usize {
    ACTIVE.load(Ordering::SeqCst)
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

/// Handle one `POST /api/chat` to completion: resolve, connect, pipe.
pub fn chat(cfg: &Config, out: &mut TcpStream, body: &[u8]) {
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    chat_inner(cfg, out, body);
    ACTIVE.fetch_sub(1, Ordering::SeqCst);
}

/// Body framing of the upstream response.
enum Mode {
    /// Chunked transfer-encoding: decode chunk sizes, pass payloads through.
    Chunked,
    /// Fixed length: pass at most N bytes.
    Length(usize),
    /// Until EOF — the close-delimited framing (no chunked, no
    /// content-length; Splash's SSE). EOF *is* the terminator here: every
    /// completed stream ends this way.
    Eof,
}

fn chat_inner(cfg: &Config, out: &mut TcpStream, body: &[u8]) {
    // ── parse the browser's request ───────────────────────────────────────
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => {
            fail(out, "400 Bad Request", r#"{"error":"bad request body"}"#);
            return;
        }
    };
    let engine_name = req.get("engine").and_then(Value::as_str).unwrap_or("");
    let model = req.get("model").and_then(Value::as_str).unwrap_or("");
    let messages = req.get("messages").and_then(Value::as_array);
    let engine = cfg
        .engines
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(engine_name));
    let Some(engine) = engine else {
        fail(
            out,
            "404 Not Found",
            &json!({ "error": format!("unknown engine: {engine_name}") }).to_string(),
        );
        return;
    };
    if model.is_empty() || messages.is_none() {
        fail(
            out,
            "400 Bad Request",
            r#"{"error":"need model + messages"}"#,
        );
        return;
    }

    // ── build the upstream body: {model, messages, stream:true, …params} ──
    let mut up = serde_json::Map::new();
    up.insert("model".into(), json!(model));
    up.insert("messages".into(), json!(messages.unwrap()));
    up.insert("stream".into(), json!(true));
    if let Some(params) = req.get("params").and_then(Value::as_object) {
        for (k, v) in params {
            up.insert(k.clone(), v.clone());
        }
    }
    // Tools (§4.10): pass through untouched — the browser drives the loop.
    // `stream_options` (§4.6): the browser asks the engine for a final
    // `usage` chunk; the relay ferries it like any other bytes.
    for key in ["tools", "tool_choice", "stream_options"] {
        if let Some(v) = req.get(key) {
            up.insert(key.into(), v.clone());
        }
    }
    let up_body = Value::Object(up).to_string();

    // ── connect upstream ──────────────────────────────────────────────────
    let addr = format!("{}:{}", engine.host, engine.port);
    let sa = addr.to_socket_addrs().ok().and_then(|mut it| it.next());
    let connected = match sa {
        Some(sa) => TcpStream::connect_timeout(&sa, CONNECT_TIMEOUT),
        None => Err(io::Error::new(ErrorKind::AddrNotAvailable, "no address")),
    };
    let stream = match connected {
        Ok(s) => s,
        Err(e) => {
            fail(
                out,
                "502 Bad Gateway",
                &json!({ "error": format!("engine unreachable: {e}"), "engine": engine.name })
                    .to_string(),
            );
            return;
        }
    };
    stream.set_nonblocking(false).ok();
    // The poll mechanism: every read ticks WouldBlock after POLL_READ, and the
    // pump loop turns each tick into a downstream-liveness probe.
    stream.set_read_timeout(Some(POLL_READ)).ok();

    // Downstream probe: a dup'd fd; nonblocking flag is shared on BSD, so
    // restore it after each probe. Ok(0) = browser sent FIN = dead.
    let mut probe = out.try_clone().expect("probe clone");
    let mut alive = || {
        probe.set_nonblocking(true).ok();
        let mut b = [0u8; 1];
        let res = probe.read(&mut b);
        probe.set_nonblocking(false).ok();
        match res {
            Ok(0) => false,
            Ok(_) => true, // unexpected data — treat as alive
            Err(e) if is_timeout(&e) => true,
            Err(_) => false,
        }
    };

    // ── send the upstream request ─────────────────────────────────────────
    let mut upw = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut head = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        up_body.len()
    );
    if let Ok(Some(key)) = cfg.api_key() {
        head.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    head.push_str("\r\n");
    if upw
        .write_all(head.as_bytes())
        .and_then(|_| upw.write_all(up_body.as_bytes()))
        .and_then(|_| upw.flush())
        .is_err()
    {
        fail(out, "502 Bad Gateway", r#"{"error":"engine write failed"}"#);
        return;
    }

    // ── read the upstream response head (polled: cold engines are silent) ─
    let mut reader = BufReader::new(stream.try_clone().expect("reader clone"));
    let mut status_line = String::new();
    loop {
        status_line.clear();
        match reader.read_line(&mut status_line) {
            Ok(0) => {
                fail(
                    out,
                    "502 Bad Gateway",
                    r#"{"error":"engine closed before headers"}"#,
                );
                return;
            }
            Ok(_) => break,
            Err(e) if is_timeout(&e) => {
                if !alive() {
                    return;
                }
            }
            Err(_) => {
                fail(
                    out,
                    "502 Bad Gateway",
                    r#"{"error":"engine header read failed"}"#,
                );
                return;
            }
        }
    }
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("502")
        .to_string();

    let mut content_type = None;
    let mut chunked = false;
    let mut length = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((name, value)) = trimmed.split_once(':') {
                    let (name, value) = (name.trim().to_lowercase(), value.trim().to_string());
                    match name.as_str() {
                        "content-type" => content_type = Some(value),
                        "transfer-encoding" if value.contains("chunked") => chunked = true,
                        "content-length" => length = value.parse().ok(),
                        _ => {}
                    }
                }
            }
            Err(e) if is_timeout(&e) => {
                if !alive() {
                    return;
                }
            }
            Err(_) => break,
        }
    }

    // ── downstream response head ──────────────────────────────────────────
    let ctype = content_type.unwrap_or_else(|| "text/event-stream".into());
    let down_head = format!(
        "HTTP/1.1 {status_code}\r\nContent-Type: {ctype}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
    );
    if out
        .write_all(down_head.as_bytes())
        .and_then(|_| out.flush())
        .is_err()
    {
        return; // browser gone before we said a word
    }

    // ── pump ──────────────────────────────────────────────────────────────
    let mode = if chunked {
        Mode::Chunked
    } else if let Some(n) = length {
        Mode::Length(n)
    } else {
        Mode::Eof
    };
    // Never swallow a pump end silently again — a dead stream with no
    // log line is how the chunked-header bug hid in production, and how an
    // engine dying mid-reply used to leave zero trace. Clean ends (zero
    // chunk, length done, close-delimited EOF) stay quiet; the browser
    // leaving is normal abort.
    match pump(&mut reader, out, mode, &mut alive) {
        Ok(PumpEnd::UpstreamEof) => {
            eprintln!(
                "switchchat: relay pump ({engine_name}): upstream closed mid-stream — reply truncated?"
            );
        }
        Ok(_) => {}
        Err(e) => eprintln!("switchchat: relay pump ({engine_name}): {e}"),
    }
}

/// Why the pump stopped. Only `UpstreamEof` is worth a log line: the engine
/// hung up before a proper end-of-stream (zero chunk / `[DONE]`'s framing) —
/// the browser sees a clean `done` and has to detect the truncation itself.
#[derive(Debug, PartialEq)]
enum PumpEnd {
    /// Proper end: zero-size chunk, the fixed length was delivered, or the
    /// close-delimited stream reached its natural end (EOF *is* the
    /// terminator in Eof mode — the browser's `[DONE]` witness is what
    /// separates a clean end from a real truncation).
    Clean,
    /// The upstream socket EOF'd mid-stream — engine died, crashed, or
    /// restarted under us. The reply is short; nothing else says so.
    UpstreamEof,
    /// The browser hung up (abort / tab closed). Normal.
    DownstreamGone,
}

/// Ferry bytes upstream → downstream until end-of-stream, downstream death, or
/// a write error. Read ticks (`WouldBlock`) become liveness probes.
fn pump(
    reader: &mut BufReader<TcpStream>,
    out: &mut TcpStream,
    mode: Mode,
    alive: &mut dyn FnMut() -> bool,
) -> io::Result<PumpEnd> {
    let mut buf = [0u8; 8192];
    // Chunked state: None = not chunking; Some(0) = expect a chunk-header line;
    // Some(n>0) = n payload bytes owed.
    let mut chunk: Option<usize> = match mode {
        Mode::Chunked => Some(0),
        _ => None,
    };
    let mut sent = 0usize;

    loop {
        // Chunk header line (hex size, extensions and CRLFs stripped).
        // read_until — not read — because a raw read returns arbitrary
        // segments: a fast engine answers head+chunk+chunk in one burst,
        // and a read-based "line" swallows payload into the size parse.
        if matches!(chunk, Some(0)) {
            let mut line: Vec<u8> = Vec::new();
            loop {
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => return Ok(PumpEnd::UpstreamEof), // EOF mid-framing
                    Ok(_) => {
                        if line.ends_with(b"\n") {
                            break;
                        }
                    }
                    Err(e) if is_timeout(&e) => {
                        if !alive() {
                            return Ok(PumpEnd::DownstreamGone);
                        }
                        // read_until keeps its partial data across ticks
                    }
                    Err(e) => return Err(e),
                }
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.split(';').next().unwrap_or("").trim();
            if text.is_empty() {
                continue; // the CRLF that terminates the previous payload
            }
            let size = usize::from_str_radix(text, 16).map_err(|e| {
                io::Error::new(ErrorKind::InvalidData, format!("chunk size '{text}': {e}"))
            })?;
            if size == 0 {
                return Ok(PumpEnd::Clean); // done; ignore trailers
            }
            chunk = Some(size);
            continue;
        }

        // Payload (chunked or plain).
        let want = match chunk {
            Some(n) => n,
            None => match mode {
                Mode::Length(n) => n - sent,
                _ => usize::MAX,
            },
        };
        if want == 0 && matches!(mode, Mode::Length(_)) {
            return Ok(PumpEnd::Clean);
        }
        let take = want.min(buf.len());
        match reader.read(&mut buf[..take]) {
            Ok(0) => {
                // EOF. Chunked/length modes promise a terminator (zero
                // chunk / delivered length) — EOF without it is the engine
                // dying mid-reply, and the log line earns its keep. Eof
                // mode (close-delimited — Splash's SSE) *is* terminated by
                // EOF: every completed stream ends this way, and calling
                // each one "truncated?" was the console's steady lie.
                return Ok(match mode {
                    Mode::Eof => PumpEnd::Clean,
                    _ => PumpEnd::UpstreamEof,
                });
            }
            Ok(n) => {
                sent += n;
                out.write_all(&buf[..n])?;
                out.flush()?; // per chunk — the latency contract
                if let Some(c) = chunk.as_mut() {
                    *c -= n;
                }
            }
            Err(e) if is_timeout(&e) => {
                if !alive() {
                    return Ok(PumpEnd::DownstreamGone);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn fail(out: &mut TcpStream, status: &str, body: &str) {
    let _ = write!(
        out,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = out.flush();
}

// ── tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// One framing's pump end: a listener writes `body` (head + bytes, the
    /// mock's shape), then closes; the client pumps with `mode`.
    fn pump_end(mode: Mode, body: &[u8]) -> PumpEnd {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let writer = {
            let body = body.to_vec();
            std::thread::spawn(move || {
                let (s, _) = listener.accept().unwrap();
                let mut s = s;
                let _ = s.write_all(&body);
                let _ = s.flush();
            })
        };
        let up = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut down = up.try_clone().unwrap();
        let mut reader = BufReader::new(up.try_clone().unwrap());
        // Consume the head the way chat_inner does — the pump starts at
        // the body, not the request's twin.
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line.trim_end().is_empty() {
                break;
            }
        }
        let end = pump(&mut reader, &mut down, mode, &mut || true).unwrap();
        writer.join().unwrap();
        end
    }

    #[test]
    fn a_close_delimited_stream_ends_clean() {
        // Splash's framing: no chunked, no content-length, Connection:
        // close — EOF *is* the terminator. Every completed stream ended
        // this way, and the pump called each one "truncated?" — the
        // console's steady SPLASH lie (the mock's default framing is the
        // same shape, so the line fired under cargo test too).
        let body = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Connection: close\r\n\r\ndata: {\"x\":1}\n\ndata: [DONE]\n\n";
        assert_eq!(pump_end(Mode::Eof, body), PumpEnd::Clean);
    }

    #[test]
    fn a_chunked_stream_with_its_terminator_ends_clean() {
        let body = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                     5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(pump_end(Mode::Chunked, body), PumpEnd::Clean);
    }

    #[test]
    fn a_chunked_stream_without_its_terminator_is_a_truncation() {
        // The engine died under a live reply: a chunk, then EOF — no zero
        // chunk. The one end that earns the log line.
        let body = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n";
        assert_eq!(pump_end(Mode::Chunked, body), PumpEnd::UpstreamEof);
    }
}

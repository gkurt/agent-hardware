//! The page's side of the probe: a loopback HTTP server that serves the page, collects what
//! it observes (`POST /event`) and hands it commands (`GET /command`, long-polled).
//!
//! HTTP/1.1 by hand, one request per connection, because the page is the only client and
//! the protocol is three routes: a dependency would be bigger than this file.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const INDEX: &str = include_str!("../web/index.html");
const SCRIPT: &str = include_str!("../web/probe.js");

/// How long `GET /command` holds a request open when there is nothing to send.
const LONG_POLL: Duration = Duration::from_secs(20);
/// The largest body accepted; the page's biggest is a device list.
const MAX_BODY: usize = 1 << 20;

#[derive(Default)]
struct Log {
    events: Vec<Value>,
    commands: Vec<Value>,
}

/// Events from the page and commands for it, each numbered from 1 in arrival order.
#[derive(Default)]
pub struct Shared {
    log: Mutex<Log>,
    changed: Condvar,
}

impl Shared {
    /// Record an event from the page, giving it the next `seq`.
    pub fn push_event(&self, mut event: Value) -> u64 {
        let mut log = self.log.lock().unwrap();
        let seq = log.events.len() as u64 + 1;
        if let Value::Object(map) = &mut event {
            map.insert("seq".into(), json!(seq));
        }
        log.events.push(event);
        self.changed.notify_all();
        seq
    }

    /// Queue a command for the page, giving it the next `seq`.
    pub fn push_command(&self, mut command: Value) -> u64 {
        let mut log = self.log.lock().unwrap();
        let seq = log.commands.len() as u64 + 1;
        if let Value::Object(map) = &mut command {
            map.insert("seq".into(), json!(seq));
        }
        log.commands.push(command);
        self.changed.notify_all();
        seq
    }

    /// The `seq` of the newest event, 0 before the first.
    pub fn last_event(&self) -> u64 {
        self.log.lock().unwrap().events.len() as u64
    }

    /// Events newer than `seq`.
    pub fn events_since(&self, seq: u64) -> Vec<Value> {
        let log = self.log.lock().unwrap();
        log.events.iter().skip(seq as usize).cloned().collect()
    }

    /// The first event newer than `since` that `pred` accepts, waiting up to `timeout`.
    pub fn wait_event(
        &self,
        since: u64,
        timeout: Duration,
        pred: impl Fn(&Value) -> bool,
    ) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        let mut checked = since as usize;
        let mut log = self.log.lock().unwrap();
        loop {
            if let Some(found) = log.events[checked..].iter().find(|e| pred(e)) {
                return Some(found.clone());
            }
            checked = log.events.len();
            let left = deadline.checked_duration_since(Instant::now())?;
            log = self.changed.wait_timeout(log, left).unwrap().0;
        }
    }

    /// Commands newer than `after`, waiting up to `timeout` for one if there are none.
    fn commands_after(&self, after: u64, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        let mut log = self.log.lock().unwrap();
        loop {
            if log.commands.len() as u64 > after {
                return log.commands[after as usize..].to_vec();
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Vec::new();
            };
            log = self.changed.wait_timeout(log, left).unwrap().0;
        }
    }

    fn last_command(&self) -> u64 {
        self.log.lock().unwrap().commands.len() as u64
    }
}

/// Serve on `listener` from a background thread, a thread per connection. With `echo`,
/// print each event as a JSON line on stdout as it arrives.
pub fn spawn(listener: TcpListener, shared: Arc<Shared>, echo: bool) {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let _ = handle(stream, &shared, port, echo);
            });
        }
    });
}

/// One HTTP request.
pub struct Request {
    pub method: String,
    pub target: String,
    /// The Host header, in lower case.
    pub host: String,
    pub body: Vec<u8>,
}

impl Request {
    /// Read the request on `stream`, or `None` for one with a body over [`MAX_BODY`].
    pub fn read(stream: &TcpStream) -> std::io::Result<Option<Request>> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut parts = line.split_whitespace().map(str::to_string);
        let (method, target) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );

        let mut length = 0usize;
        let mut host = String::new();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                match name.trim().to_ascii_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().unwrap_or(0),
                    "host" => host = value.trim().to_ascii_lowercase(),
                    _ => {}
                }
            }
        }
        if length > MAX_BODY {
            return Ok(None);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        Ok(Some(Request {
            method,
            target,
            host,
            body,
        }))
    }
}

fn handle(stream: TcpStream, shared: &Shared, port: u16, echo: bool) -> std::io::Result<()> {
    let request = Request::read(&stream)?;
    let mut out = &stream;
    let Some(Request {
        method,
        target,
        host,
        body,
    }) = request
    else {
        return respond(&mut out, 413, "text/plain", b"too large");
    };
    // Only the probe's own origin: a page elsewhere that reaches this port through DNS
    // rebinding would carry its own host name, and could otherwise feed the runner events.
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return respond(&mut out, 403, "text/plain", b"wrong host");
    }

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    match (method.as_str(), path) {
        ("GET", "/") => respond(&mut out, 200, "text/html; charset=utf-8", INDEX.as_bytes()),
        ("GET", "/probe.js") => respond(
            &mut out,
            200,
            "text/javascript; charset=utf-8",
            SCRIPT.as_bytes(),
        ),
        // Where a freshly loaded page starts reading commands, so a reload never replays old ones.
        ("GET", "/hello") => {
            let body = json!({ "after": shared.last_command() }).to_string();
            respond(&mut out, 200, "application/json", body.as_bytes())
        }
        ("GET", "/command") => {
            let after = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("after="))
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| shared.last_command());
            let body = Value::Array(shared.commands_after(after, LONG_POLL)).to_string();
            respond(&mut out, 200, "application/json", body.as_bytes())
        }
        ("POST", "/event") => match serde_json::from_slice::<Value>(&body) {
            Ok(event @ Value::Object(_)) => {
                let seq = shared.push_event(event.clone());
                if echo {
                    let mut event = event;
                    event["seq"] = json!(seq);
                    println!("{event}");
                }
                respond(&mut out, 204, "text/plain", b"")
            }
            _ => respond(&mut out, 400, "text/plain", b"not a JSON object"),
        },
        _ => respond(&mut out, 404, "text/plain", b"not found"),
    }
}

pub fn respond(out: &mut impl Write, status: u16, kind: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        413 => "Payload Too Large",
        _ => "Not Found",
    };
    write!(
        out,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    out.write_all(body)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_event_sees_only_newer_events() {
        let shared = Shared::default();
        shared.push_event(json!({"type": "a"}));
        let mark = shared.last_event();
        assert!(shared
            .wait_event(mark, Duration::from_millis(10), |e| e["type"] == "a")
            .is_none());
        shared.push_event(json!({"type": "a"}));
        let found = shared
            .wait_event(mark, Duration::from_millis(10), |e| e["type"] == "a")
            .unwrap();
        assert_eq!(found["seq"], 2);
    }
}

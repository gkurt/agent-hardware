//! `expect` on a network adapter: wait for something the host did on the network.
//!
//! The far side keeps an event for each DNS answer, new flow and HTTP request, as one line of
//! text (`dns A api.net1.test -> 198.18.0.20`, `flow tcp 198.18.0.20:443 (api) refused`,
//! `http GET http://api/x -> 200`). As with MIDI, `expect` matches those lines and consumes
//! through the match, so each event is reported once, and its wait polls rather than holds
//! the far side, which goes on serving the host meanwhile.

use crate::serial::{Matcher, MAX_WAIT_MS, POLL};
use agent_hardware_core::{Error, ErrorCode, NetEvent, NetworkPort, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::Instant;

/// How many unread events a timed-out `expect` reports.
const TAIL: usize = 64;

/// Wait until the host does something whose event line matches `pattern`: ignoring case, or
/// a regular expression with `regex`. Consume through that event.
pub async fn expect(port: &dyn NetworkPort, pattern: &str, regex: bool, timeout_ms: u64) -> Result<Value> {
    if timeout_ms > MAX_WAIT_MS {
        return Err(Error::invalid(format!("--timeout is at most {MAX_WAIT_MS} ms")));
    }
    let matcher = if regex { Matcher::new(pattern, true)? } else { Matcher::new(&pattern.to_ascii_lowercase(), false)? };
    let line = |e: &NetEvent| if regex { e.line.clone() } else { e.line.to_ascii_lowercase() };
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    // The first event not searched yet: each is searched once.
    let mut next: u64 = 0;
    loop {
        let events = port.events();
        let found = events.iter().filter(|e| e.seq >= next).find_map(|e| matcher.find(line(e).as_bytes()).map(|(_, _, groups)| (e, groups)));
        if let Some((matched, groups)) = found {
            port.consume_events(matched.seq);
            let before: Vec<&Value> = events.iter().take_while(|e| e.seq < matched.seq).map(|e| &e.json).collect();
            let mut v = json!({
                "matched": matched.json,
                "line": matched.line,
                "before": before,
                "waited_ms": started.elapsed().as_millis() as u64,
                "remaining": events.iter().filter(|e| e.seq > matched.seq).count(),
            });
            if regex {
                v["groups"] = json!(groups);
            }
            return Ok(v);
        }
        next = events.last().map_or(next, |e| e.seq + 1);
        if Instant::now() >= deadline {
            let tail: Vec<&str> = events.iter().rev().take(TAIL).rev().map(|e| e.line.as_str()).collect();
            return Err(Error::new(ErrorCode::Timeout, format!("the host did nothing matching '{pattern}' on the network within {timeout_ms} ms"))
                .with_details(json!({ "unread": tail, "unread_events": events.len() })));
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{Capture, Uplink};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Events(Mutex<Vec<NetEvent>>);

    impl Events {
        fn push(&self, line: &str) {
            let mut events = self.0.lock().unwrap();
            let seq = events.last().map_or(0, |e| e.seq + 1);
            events.push(NetEvent { seq, line: line.into(), json: json!({ "line": line }) });
        }
    }

    impl NetworkPort for Events {
        fn start_recording(&self) {}
        fn stop_recording(&self) -> Option<Capture> {
            None
        }
        fn set_uplink(&self, _: Box<dyn Uplink>) {}
        fn events(&self) -> Vec<NetEvent> {
            self.0.lock().unwrap().clone()
        }
        fn consume_events(&self, seq: u64) {
            self.0.lock().unwrap().retain(|e| e.seq > seq);
        }
    }

    #[tokio::test]
    async fn expect_consumes_through_the_match() {
        let port = Events::default();
        port.push("dns A api.net1.test -> 198.18.0.10");
        port.push("flow tcp 198.18.0.10:443 (api, api.net1.test) refused");
        port.push("http GET http://api/x -> 200");
        let v = expect(&port, "FLOW TCP 198.18.0.10:443", false, 0).await.unwrap();
        assert_eq!((v["before"].as_array().map(Vec::len), v["remaining"].as_u64()), (Some(1), Some(1)));
        let v = expect(&port, r"^http (\w+) \S+ -> (\d+)", true, 0).await.unwrap();
        assert_eq!(v["groups"], json!(["GET", "200"]));
        assert!(port.events().is_empty());

        port.push("dns AAAA api.net1.test -> fd00::a");
        let e = expect(&port, "flow udp", false, 30).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Timeout);
        assert_eq!(e.details.unwrap()["unread"][0], "dns AAAA api.net1.test -> fd00::a");
        assert_eq!(port.events().len(), 1, "a timed-out expect consumes nothing");
    }
}

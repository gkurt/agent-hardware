//! `send`, `read` and `expect` on a serial port.
//!
//! The port's inbox fills as the host writes; `read` and `expect` consume from its front, so
//! each byte the host wrote is reported once. Waits poll the inbox rather than hold it, so a
//! `send` (or a `get`) on the same port goes through while an `expect` waits.

use agent_hardware_core::{
    find, parse_hex, to_hex, unescape, Error, ErrorCode, Result, SerialPort, MAX_SEND, MAX_UNREAD,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::Instant;

pub(crate) const POLL: Duration = Duration::from_millis(10);
/// The longest any wait may be: ten minutes.
pub const MAX_WAIT_MS: u64 = 600_000;
/// How much of the unread data a timed-out `expect` reports.
const TAIL: usize = 4096;
/// Regexes are compiled with this size limit, so a pathological pattern fails fast.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Bytes as JSON: the text (invalid UTF-8 replaced), and hex as well when it is not UTF-8.
pub fn bytes_json(bytes: &[u8]) -> Value {
    let mut v = json!({ "text": String::from_utf8_lossy(bytes), "bytes": bytes.len() });
    if std::str::from_utf8(bytes).is_err() {
        v["hex"] = json!(to_hex(bytes));
    }
    v
}

pub fn send(port: &dyn SerialPort, data: &str, hex: bool) -> Result<usize> {
    let bytes = if hex {
        parse_hex(data)?
    } else {
        unescape(data)?
    };
    if bytes.is_empty() {
        return Err(Error::invalid("nothing to send"));
    }
    if bytes.len() > MAX_SEND {
        return Err(Error::invalid(format!("at most {MAX_SEND} bytes per send")));
    }
    port.send(&bytes);
    Ok(bytes.len())
}

/// Take what the host wrote, waiting up to `wait_ms` for the first byte.
pub async fn read(port: &dyn SerialPort, wait_ms: u64, max: Option<usize>) -> Result<Value> {
    if wait_ms > MAX_WAIT_MS {
        return Err(Error::invalid(format!(
            "--wait is at most {MAX_WAIT_MS} ms"
        )));
    }
    let max = match max {
        Some(0) => return Err(Error::invalid("--max must be at least 1")),
        Some(m) => m.min(MAX_UNREAD),
        None => MAX_UNREAD,
    };
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        {
            let mut inbox = port.inbox();
            if !inbox.is_empty() || Instant::now() >= deadline {
                let n = inbox.len().min(max);
                let taken = inbox.unread()[..n].to_vec();
                inbox.consume(n);
                let mut v = bytes_json(&taken);
                v["remaining"] = json!(inbox.len());
                return Ok(v);
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

/// A literal (with C escapes) or a regular expression, as `expect` takes it.
pub(crate) enum Matcher {
    Literal(Vec<u8>),
    Regex(regex::bytes::Regex),
}

impl Matcher {
    pub(crate) fn new(pattern: &str, regex: bool) -> Result<Matcher> {
        if regex {
            let re = regex::bytes::RegexBuilder::new(pattern)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|e| Error::invalid(format!("bad regex: {e}")))?;
            return Ok(Matcher::Regex(re));
        }
        let needle = unescape(pattern)?;
        if needle.is_empty() {
            return Err(Error::invalid("expect needs a non-empty pattern"));
        }
        Ok(Matcher::Literal(needle))
    }

    /// Start and end of the first match, and a regex's groups.
    pub(crate) fn find(&self, hay: &[u8]) -> Option<(usize, usize, Vec<Value>)> {
        match self {
            Matcher::Literal(needle) => {
                find(hay, needle).map(|at| (at, at + needle.len(), Vec::new()))
            }
            Matcher::Regex(re) => re.captures(hay).map(|c| {
                let whole = c.get(0).expect("group 0 always matches");
                let groups = c
                    .iter()
                    .skip(1)
                    .map(|g| {
                        g.map_or(Value::Null, |m| {
                            json!(String::from_utf8_lossy(m.as_bytes()))
                        })
                    })
                    .collect();
                (whole.start(), whole.end(), groups)
            }),
        }
    }
}

/// Wait until the host's writes contain `pattern`; consume through the match.
pub async fn expect(
    port: &dyn SerialPort,
    pattern: &str,
    regex: bool,
    timeout_ms: u64,
) -> Result<Value> {
    if timeout_ms > MAX_WAIT_MS {
        return Err(Error::invalid(format!(
            "--timeout-ms is at most {MAX_WAIT_MS}"
        )));
    }
    let matcher = Matcher::new(pattern, regex)?;
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    // Search again only when something new arrived.
    let mut searched_at = None;
    loop {
        {
            let mut inbox = port.inbox();
            let received = inbox.received();
            if searched_at != Some(received) {
                searched_at = Some(received);
                if let Some((start, end, groups)) = matcher.find(inbox.unread()) {
                    let unread = inbox.unread();
                    let mut v = json!({
                        "matched": bytes_json(&unread[start..end]),
                        "before": bytes_json(&unread[..start]),
                        "waited_ms": started.elapsed().as_millis() as u64,
                    });
                    if regex {
                        v["groups"] = json!(groups);
                    }
                    inbox.consume(end);
                    v["remaining"] = json!(inbox.len());
                    return Ok(v);
                }
            }
            if Instant::now() >= deadline {
                let unread = inbox.unread();
                let tail = &unread[unread.len().saturating_sub(TAIL)..];
                return Err(Error::new(
                    ErrorCode::Timeout,
                    format!("no match for '{pattern}' within {timeout_ms} ms"),
                )
                .with_details(
                    json!({ "unread": bytes_json(tail), "unread_bytes": unread.len() }),
                ));
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::Inbox;
    use std::sync::{Mutex, MutexGuard};

    #[derive(Default)]
    struct Loop {
        inbox: Mutex<Inbox>,
    }

    impl SerialPort for Loop {
        fn send(&self, data: &[u8]) {
            self.inbox().push(data);
        }
        fn inbox(&self) -> MutexGuard<'_, Inbox> {
            self.inbox.lock().unwrap()
        }
        fn signal(
            &self,
            _: agent_hardware_core::ModemLines,
            _: &[agent_hardware_core::LineEvent],
        ) -> agent_hardware_core::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn expect_consumes_through_the_match() {
        let port = Loop::default();
        send(&port, r"boot\r\nlogin: ", false).unwrap();
        let v = expect(&port, "login: ", false, 0).await.unwrap();
        assert_eq!(v["before"]["text"], "boot\r\n");
        assert_eq!(v["remaining"], 0);

        send(&port, "ip=10.0.0.7 up", false).unwrap();
        let v = expect(&port, r"ip=(\S+)", true, 0).await.unwrap();
        assert_eq!(v["groups"][0], "10.0.0.7");
        assert_eq!(v["remaining"], 3);

        let e = expect(&port, "nope", false, 30).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Timeout);
        assert_eq!(e.details.unwrap()["unread"]["text"], " up");
        let v = read(&port, 0, None).await.unwrap();
        assert_eq!(v["text"], " up", "a timed-out expect consumes nothing");

        send(&port, "ff 00", true).unwrap();
        let v = read(&port, 0, Some(1)).await.unwrap();
        assert_eq!(
            (v["hex"].as_str(), v["remaining"].as_u64()),
            (Some("ff"), Some(1))
        );
        assert!(expect(&port, "(", true, 0).await.is_err());
    }

    #[tokio::test]
    async fn read_waits_for_the_first_byte() {
        let port = std::sync::Arc::new(Loop::default());
        let writer = port.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            writer.send(b"late");
        });
        let v = read(port.as_ref(), 2000, None).await.unwrap();
        assert_eq!(v["text"], "late");
        assert_eq!(read(port.as_ref(), 0, None).await.unwrap()["bytes"], 0);
    }
}

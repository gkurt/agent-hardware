//! `read` and `expect` on a MIDI device: what the host played to it, as messages.
//!
//! As with a serial port, the device's inbox fills as the host plays; `read` and `expect`
//! consume from its front, so each message is reported once, and their waits poll the inbox
//! rather than hold it, so a `midi` or `play` on the same device goes through meanwhile.
//! `expect` matches a message's one-line text (`note-on C4 100 channel=1`), which is also
//! what `midi` takes, so an agent writes both the same way.

use crate::serial::{Matcher, MAX_WAIT_MS, POLL};
use agent_hardware_core::{Error, ErrorCode, MidiEvent, MidiPort, Result, MAX_UNREAD_MESSAGES};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::Instant;

/// How many unread messages a timed-out `expect` reports.
const TAIL: usize = 64;

fn events_json(events: &[MidiEvent]) -> Value {
    json!(events.iter().map(MidiEvent::json).collect::<Vec<_>>())
}

/// Take what the host played, waiting up to `wait_ms` for the first message.
pub async fn read(port: &dyn MidiPort, wait_ms: u64, max: Option<usize>) -> Result<Value> {
    if wait_ms > MAX_WAIT_MS {
        return Err(Error::invalid(format!(
            "--wait is at most {MAX_WAIT_MS} ms"
        )));
    }
    let max = match max {
        Some(0) => return Err(Error::invalid("--max must be at least 1")),
        Some(m) => m.min(MAX_UNREAD_MESSAGES),
        None => MAX_UNREAD_MESSAGES,
    };
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        {
            let mut inbox = port.inbox();
            if !inbox.is_empty() || Instant::now() >= deadline {
                let taken = inbox.take(max);
                return Ok(
                    json!({ "messages": events_json(&taken), "count": taken.len(), "remaining": inbox.len() }),
                );
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Wait until the host plays a message whose text matches `pattern`; consume through it. A
/// literal ignores case, so `note-on c4` finds `note-on C4 100 channel=1`.
pub async fn expect(
    port: &dyn MidiPort,
    pattern: &str,
    regex: bool,
    timeout_ms: u64,
) -> Result<Value> {
    if timeout_ms > MAX_WAIT_MS {
        return Err(Error::invalid(format!(
            "--timeout-ms is at most {MAX_WAIT_MS}"
        )));
    }
    let matcher = if regex {
        Matcher::new(pattern, true)?
    } else {
        Matcher::new(&pattern.to_ascii_lowercase(), false)?
    };
    let line = |e: &MidiEvent| {
        if regex {
            e.line()
        } else {
            e.line().to_ascii_lowercase()
        }
    };
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    // The next message to search, counted from the first the host sent: readers take turns,
    // so the unread ones change only by the host's adding (and the oldest going past the
    // limit), and each is searched once.
    let mut next: u64 = 0;
    loop {
        {
            let mut inbox = port.inbox();
            let first = inbox.received() - inbox.len() as u64;
            let from = next.saturating_sub(first) as usize;
            if from < inbox.len() {
                next = inbox.received();
                let found = inbox
                    .unread()
                    .iter()
                    .enumerate()
                    .skip(from)
                    .find_map(|(i, e)| {
                        matcher
                            .find(line(e).as_bytes())
                            .map(|(_, _, groups)| (i, groups))
                    });
                if let Some((i, groups)) = found {
                    let mut taken = inbox.take(i + 1);
                    let matched = taken.pop().expect("the match is taken");
                    let mut v = json!({
                        "matched": matched.json(),
                        "before": events_json(&taken),
                        "waited_ms": started.elapsed().as_millis() as u64,
                        "remaining": inbox.len(),
                    });
                    if regex {
                        v["groups"] = json!(groups);
                    }
                    return Ok(v);
                }
            }
            if Instant::now() >= deadline {
                let unread: Vec<MidiEvent> = inbox
                    .unread()
                    .iter()
                    .rev()
                    .take(TAIL)
                    .rev()
                    .cloned()
                    .collect();
                return Err(Error::new(ErrorCode::Timeout, format!("the host played nothing matching '{pattern}' within {timeout_ms} ms"))
                    .with_details(json!({ "unread": unread.iter().map(MidiEvent::line).collect::<Vec<_>>(), "unread_messages": inbox.len() })));
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{MidiInbox, MidiMessage};
    use std::sync::{Mutex, MutexGuard};

    /// A port whose host plays back whatever the agent sends.
    #[derive(Default)]
    struct Loop {
        inbox: Mutex<MidiInbox>,
    }

    impl MidiPort for Loop {
        fn ports(&self) -> u8 {
            2
        }
        fn send(&self, port: u8, messages: &[MidiMessage]) -> Result<()> {
            for m in messages {
                self.inbox().push(MidiEvent {
                    ms: 0,
                    port,
                    message: m.clone(),
                });
            }
            Ok(())
        }
        fn inbox(&self) -> MutexGuard<'_, MidiInbox> {
            self.inbox.lock().unwrap()
        }
    }

    fn on(note: u8) -> MidiMessage {
        MidiMessage::NoteOn {
            channel: 0,
            note,
            velocity: 100,
        }
    }

    #[tokio::test]
    async fn expect_consumes_through_the_match() {
        let port = Loop::default();
        port.send(
            1,
            &[
                MidiMessage::Clock,
                on(60),
                MidiMessage::ControlChange {
                    channel: 3,
                    controller: 7,
                    value: 99,
                },
            ],
        )
        .unwrap();
        let v = expect(&port, "NOTE-ON c4", false, 0).await.unwrap();
        assert_eq!(
            (
                v["matched"]["note"].as_u64(),
                v["before"][0]["type"].as_str(),
                v["remaining"].as_u64()
            ),
            (Some(60), Some("clock"), Some(1))
        );
        let v = expect(&port, r"cc (\d+) (\d+) channel=4", true, 0)
            .await
            .unwrap();
        assert_eq!(v["groups"], json!(["7", "99"]));

        port.send(2, &[on(62)]).unwrap();
        let e = expect(&port, "note-on E4", false, 30).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Timeout);
        assert_eq!(
            e.details.unwrap()["unread"][0],
            "note-on D4 100 channel=1 port=2"
        );
        let v = read(&port, 0, None).await.unwrap();
        assert_eq!(
            (v["count"].as_u64(), v["messages"][0]["port"].as_u64()),
            (Some(1), Some(2)),
            "a timed-out expect consumes nothing"
        );
    }

    #[tokio::test]
    async fn expect_finds_what_comes_while_it_waits() {
        let port = std::sync::Arc::new(Loop::default());
        port.send(1, &[on(60), on(61)]).unwrap();
        let player = port.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            player.send(1, &[on(64)]).unwrap();
        });
        let v = expect(port.as_ref(), "note-on e4", false, 2000)
            .await
            .unwrap();
        assert_eq!(v["before"].as_array().unwrap().len(), 2);
        assert_eq!(read(port.as_ref(), 0, Some(5)).await.unwrap()["count"], 0);
    }
}

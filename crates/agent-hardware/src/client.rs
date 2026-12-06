use crate::paths;
use agent_hardware_core::{Envelope, Error, ErrorCode, Request};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};

/// Send `request` to the session's daemon, starting the daemon if it isn't running.
pub fn send(session: &str, request: &Request) -> Envelope {
    let command = request.command();
    if let Err(e) = paths::validate_session(session) {
        return Envelope::err(command, e);
    }
    let stream = match connect(session) {
        Some(s) => s,
        // `stop` with no daemon running has nothing to stop.
        None if matches!(request, Request::Stop) => {
            return Envelope::ok(command, serde_json::json!({ "stopped": false, "unplugged": [] }));
        }
        None => match start_daemon(session) {
            Ok(s) => s,
            Err(e) => return Envelope::err(command, e),
        },
    };
    exchange(stream, request).unwrap_or_else(|e| Envelope::err(command, e))
}

fn connect(session: &str) -> Option<UnixStream> {
    UnixStream::connect(paths::socket(session)).ok()
}

fn start_daemon(session: &str) -> Result<UnixStream, Error> {
    let unavailable = |msg: String| {
        Error::new(ErrorCode::DaemonUnavailable, msg).with_details(serde_json::json!({ "log": paths::log(session) }))
    };
    paths::ensure_runtime_dir().map_err(|e| unavailable(format!("creating {}: {e}", paths::runtime_dir().display())))?;
    let exe = std::env::current_exe().map_err(|e| unavailable(format!("locating this executable: {e}")))?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths::log(session))
        .map_err(|e| unavailable(format!("opening the daemon log: {e}")))?;
    let log_err = log.try_clone().map_err(|e| unavailable(format!("opening the daemon log: {e}")))?;
    std::process::Command::new(exe)
        .args(["--session", session, "daemon"])
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log_err)
        // Its own process group, so a Ctrl+C aimed at the agent's shell doesn't take it down.
        .process_group(0)
        .spawn()
        .map_err(|e| unavailable(format!("starting the daemon: {e}")))?;

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Some(s) = connect(session) {
            return Ok(s);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(unavailable("the daemon did not start within 5 seconds; see its log".into()))
}

fn exchange(mut stream: UnixStream, request: &Request) -> Result<Envelope, Error> {
    let io = |e: std::io::Error| Error::new(ErrorCode::DaemonUnavailable, format!("talking to the daemon: {e}"));
    let mut line = serde_json::to_vec(request).map_err(|e| Error::internal(e.to_string()))?;
    line.push(b'\n');
    stream.write_all(&line).map_err(io)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).map_err(io)?;
    if reply.is_empty() {
        return Err(Error::new(ErrorCode::DaemonUnavailable, "the daemon closed the connection without answering")
            .unsafe_retry());
    }
    serde_json::from_str(&reply).map_err(|e| Error::internal(format!("unreadable reply from the daemon: {e}")))
}

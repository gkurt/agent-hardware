use crate::paths;
use agent_hardware_core::{Envelope, Error, ErrorCode, Request};
use std::io::{BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

/// The connection to the daemon: its Unix socket, or on Windows its named pipe, which a
/// client opens as a file.
#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Stream = std::fs::File;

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
            return Envelope::ok(
                command,
                serde_json::json!({ "stopped": false, "unplugged": [] }),
            );
        }
        None => match start_daemon(session) {
            Ok(s) => s,
            Err(e) => return Envelope::err(command, e),
        },
    };
    exchange(stream, request).unwrap_or_else(|e| Envelope::err(command, e))
}

#[cfg(unix)]
fn connect(session: &str) -> Option<Stream> {
    Stream::connect(paths::socket(session)).ok()
}

#[cfg(windows)]
fn connect(session: &str) -> Option<Stream> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Pipes::WaitNamedPipeW;
    const ERROR_PIPE_BUSY: i32 = 231;
    let name = paths::pipe(session);
    // Every instance busy: another client is between connecting and the daemon making the
    // next instance. Wait for one, briefly, as WaitNamedPipe is meant to be used.
    for _ in 0..50 {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
        {
            Ok(f) => return Some(f),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
                // SAFETY: `wide` is NUL-terminated and outlives the call.
                let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 100) };
            }
            Err(_) => return None,
        }
    }
    None
}

fn start_daemon(session: &str) -> Result<Stream, Error> {
    let unavailable = |msg: String| {
        Error::new(ErrorCode::DaemonUnavailable, msg)
            .with_details(serde_json::json!({ "log": paths::log(session) }))
    };
    paths::ensure_runtime_dir()
        .map_err(|e| unavailable(format!("creating {}: {e}", paths::runtime_dir().display())))?;
    let exe = std::env::current_exe()
        .map_err(|e| unavailable(format!("locating this executable: {e}")))?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths::log(session))
        .map_err(|e| unavailable(format!("opening the daemon log: {e}")))?;
    let log_err = log
        .try_clone()
        .map_err(|e| unavailable(format!("opening the daemon log: {e}")))?;
    let mut command = std::process::Command::new(exe);
    command
        .args(["--session", session, "daemon"])
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log_err);
    spawn_detached(command).map_err(|e| unavailable(format!("starting the daemon: {e}")))?;

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Some(s) = connect(session) {
            return Ok(s);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(unavailable(
        "the daemon did not start within 5 seconds; see its log".into(),
    ))
}

/// Start the daemon so that it outlives this process and the agent's shell.
#[cfg(unix)]
fn spawn_detached(mut command: std::process::Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    // Its own process group, so a Ctrl+C aimed at the agent's shell doesn't take it down.
    command.process_group(0).spawn().map(drop)
}

#[cfg(windows)]
fn spawn_detached(mut command: std::process::Command) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    // No console (nothing to show, and closing the agent's would close it), its own process
    // group so a Ctrl+C aimed at the agent's console doesn't reach it, and out of the job
    // the agent's terminal may run in, whose closing would otherwise kill it. A job that
    // forbids breaking away refuses the whole spawn, so then it is spawned inside the job.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
    // CreateProcess hands the child every inheritable handle, not just the three it is given,
    // so a daemon would hold the agent's stdout pipe open and `agent-hardware status | jq`
    // would never see EOF. This process never spawns anything else that needs them.
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{
            SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
        };
        let std_handles = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in std_handles {
            // A detached or redirected-to-nothing handle just fails; nothing to undo then.
            let _ = unsafe {
                SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            };
        }
    }
    command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
    match command.spawn() {
        Ok(_) => Ok(()),
        Err(_) => command.creation_flags(flags).spawn().map(drop),
    }
}

fn exchange(mut stream: Stream, request: &Request) -> Result<Envelope, Error> {
    let io = |e: std::io::Error| {
        Error::new(
            ErrorCode::DaemonUnavailable,
            format!("talking to the daemon: {e}"),
        )
    };
    let mut line = serde_json::to_vec(request).map_err(|e| Error::internal(e.to_string()))?;
    line.push(b'\n');
    stream.write_all(&line).map_err(io)?;
    let mut reply = String::new();
    let mut reader = BufReader::new(Read::by_ref(&mut stream));
    reader.read_line(&mut reply).map_err(io)?;
    if matches!(request, Request::Stop) {
        // The daemon closes this connection once it is done. A command sent sooner would reach
        // the daemon that is going, and get no answer. Windows reports the close as an error.
        let _ = reader.read_to_end(&mut Vec::new());
    }
    if reply.is_empty() {
        return Err(Error::new(
            ErrorCode::DaemonUnavailable,
            "the daemon closed the connection without answering",
        )
        .unsafe_retry());
    }
    serde_json::from_str(&reply)
        .map_err(|e| Error::internal(format!("unreadable reply from the daemon: {e}")))
}

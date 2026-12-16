use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// Stable, machine-readable failure classes. Agents branch on these, never on `message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// The command line or request was malformed (unknown key name, bad number, ...).
    InvalidArgs,
    /// No plugged device has that id.
    UnknownDevice,
    /// No running VM has that name.
    UnknownVm,
    /// The device exists but this action means nothing for its kind (`stick` on a keyboard).
    WrongKind,
    /// No backend on this machine can provide what was asked, at least not yet.
    Unsupported,
    /// A backend exists for this OS but is not ready (module not loaded, no permission).
    /// `fix` says how to make it ready.
    BackendUnavailable,
    /// The OS refused an operation the backend is otherwise able to do.
    PermissionDenied,
    /// The CLI could not reach or start the daemon.
    DaemonUnavailable,
    /// The device went away underneath us (the OS detached it).
    DeviceGone,
    /// A wait ran out (`expect` saw no match in time). Nothing was consumed.
    Timeout,
    /// A package manager command `install` or `uninstall` ran failed; `details` has its
    /// command and output.
    InstallFailed,
    /// The command would make this computer act on itself: a battery at the OS's critical
    /// level makes it sleep, hibernate or shut down. Refused unless asked for explicitly.
    Disruptive,
    /// A BLE peripheral needs a Bluetooth adapter to be in range of, and the session has none.
    /// `fix` says what to plug.
    NoAdapter,
    /// A Bluetooth keyboard or mouse has no host to send its input to: none is connected, or
    /// the host has not paired or subscribed to its reports yet. Nothing was sent.
    NotConnected,
    /// A bug or an unexpected OS answer.
    Internal,
}

/// Whether repeating the same command can make things worse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Retry {
    /// Nothing happened, or repeating it is idempotent.
    Safe,
    /// Part of the command may have taken effect; inspect with `get` / `list` first.
    Unsafe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disposition {
    pub retry: Retry,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    pub disposition: Disposition,
    /// What to run or change to get past this error, when there is something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let retry = match code {
            // A failed install may have installed part of what it was asked for.
            ErrorCode::DeviceGone | ErrorCode::InstallFailed | ErrorCode::Internal => Retry::Unsafe,
            _ => Retry::Safe,
        };
        Self {
            code,
            message: message.into(),
            disposition: Disposition { retry },
            fix: None,
            details: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgs, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn unsafe_retry(mut self) -> Self {
        self.disposition.retry = Retry::Unsafe;
        self
    }

    /// Classify an OS error from a backend: EACCES/EPERM become `PERMISSION_DENIED`.
    pub fn from_io(context: &str, err: &std::io::Error) -> Self {
        let code = match err.kind() {
            std::io::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
            _ => ErrorCode::Internal,
        };
        Self::new(code, format!("{context}: {err}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;

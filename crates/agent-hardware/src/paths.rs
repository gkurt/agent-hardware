use agent_hardware_core::{Error, Result};
use std::path::{Path, PathBuf};

/// Per-user directory for daemon sockets, logs and VM state. Unix:
/// `$XDG_RUNTIME_DIR/agent-hardware`, else `/tmp/agent-hardware-<uid>`, created 0700.
/// Windows: `%LOCALAPPDATA%\agent-hardware\run`, which the profile's ACL already keeps to
/// the user.
pub fn runtime_dir() -> PathBuf {
    #[cfg(unix)]
    {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir).join("agent-hardware"),
            // SAFETY: getuid has no preconditions.
            None => PathBuf::from(format!("/tmp/agent-hardware-{}", unsafe { libc::getuid() })),
        }
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("agent-hardware").join("run")
    }
}

/// Per-user directory for what must outlive a logout or a reboot: the host settings a daemon
/// changed and has not put back. Unix: `$XDG_STATE_HOME/agent-hardware`, else
/// `~/.local/state/agent-hardware`. Windows: `%LOCALAPPDATA%\agent-hardware\state`.
pub fn state_dir() -> PathBuf {
    #[cfg(unix)]
    {
        match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir).join("agent-hardware"),
            None => match std::env::var_os("HOME").filter(|v| !v.is_empty()) {
                Some(home) => PathBuf::from(home).join(".local/state/agent-hardware"),
                None => runtime_dir().join("state"),
            },
        }
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("agent-hardware").join("state")
    }
}

pub fn validate_session(session: &str) -> Result<()> {
    let ok = !session.is_empty()
        && session.len() <= 64
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "session name '{session}' must be 1-64 letters, digits, '-' or '_'"
        )))
    }
}

/// The daemon's Unix socket.
#[cfg(unix)]
pub fn socket(session: &str) -> PathBuf {
    runtime_dir().join(format!("{session}.sock"))
}

/// The daemon's named pipe. Pipe names are machine-wide, so the user's name is part of it;
/// the pipe's DACL, not its name, is what keeps other users out.
#[cfg(windows)]
pub fn pipe(session: &str) -> String {
    let user: String = std::env::var("USERNAME")
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(r"\\.\pipe\agent-hardware-{user}-{session}")
}

pub fn log(session: &str) -> PathBuf {
    runtime_dir().join(format!("{session}.log"))
}

pub fn ensure_runtime_dir() -> std::io::Result<()> {
    private_dir(&runtime_dir(), true)
}

/// A directory only this user can open: 0700 on Unix. On Windows a directory under the
/// user's profile inherits an ACL that already admits only the user, SYSTEM and
/// administrators.
pub fn private_dir(dir: &Path, recursive: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(recursive)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        std::fs::DirBuilder::new().recursive(recursive).create(dir)
    }
}

/// Open options for a file only this user can read: 0600 on Unix; on Windows, files in the
/// user's temporary and runtime directories inherit their private ACL.
pub fn private_file() -> std::fs::OpenOptions {
    #[allow(unused_mut)]
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Where the daemon listens, for `status`.
pub fn endpoint(session: &str) -> String {
    #[cfg(unix)]
    {
        socket(session).display().to_string()
    }
    #[cfg(windows)]
    {
        pipe(session)
    }
}

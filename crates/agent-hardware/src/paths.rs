use agent_hardware_core::{Error, Result};
use std::path::PathBuf;

/// Per-user directory for daemon sockets and logs: `$XDG_RUNTIME_DIR/agent-hardware`, else
/// `/tmp/agent-hardware-<uid>`. Created 0700.
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("agent-hardware"),
        // SAFETY: getuid has no preconditions.
        None => PathBuf::from(format!("/tmp/agent-hardware-{}", unsafe { libc::getuid() })),
    }
}

pub fn validate_session(session: &str) -> Result<()> {
    let ok = !session.is_empty()
        && session.len() <= 64
        && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!("session name '{session}' must be 1-64 letters, digits, '-' or '_'")))
    }
}

pub fn socket(session: &str) -> PathBuf {
    runtime_dir().join(format!("{session}.sock"))
}

pub fn log(session: &str) -> PathBuf {
    runtime_dir().join(format!("{session}.log"))
}

pub fn ensure_runtime_dir() -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = runtime_dir();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
}

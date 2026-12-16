//! Finding the filter DLL a build ships, and putting a copy of it where COM loads it from.
//!
//! **What is registered is a copy, never the shipped file.** A DLL loaded into another
//! process cannot be replaced while that process lives, and apps keep a camera's server
//! loaded long after they finished with it, so registering the file beside the executable
//! would leave every upgrade, and every `cargo build`, unable to overwrite it. The copy
//! lives in `%LOCALAPPDATA%\agent-hardware\vcam` and is named after the file's contents,
//! so a build that changes the DLL installs a new copy beside whatever is still loaded
//! instead of fighting it.
//!
//! Where the shipped DLL is looked for, first found wins:
//!
//! 1. `AGENT_HARDWARE_VCAM_DLL`, a path, for packagers and tests;
//! 2. beside the running executable: a release ships `agent_hardware_vcam.dll` next to
//!    `agent-hardware.exe`;
//! 3. the executable's `deps\` directory, and its parent: where cargo leaves the cdylib in
//!    a dev build (`target\debug\deps\` when it is built as a dependency, `target\debug\`
//!    when built with `-p agent-hardware-vcam`; a test binary runs from `deps\` itself).

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The COM server's file name, as cargo names the cdylib (`[lib] name` in Cargo.toml).
pub const DLL_NAME: &str = "agent_hardware_vcam.dll";

/// The environment variable that overrides where the shipped DLL is.
pub const DLL_ENV: &str = "AGENT_HARDWARE_VCAM_DLL";

/// The DLL this build ships, or `None` with the places looked in.
pub fn shipped() -> std::result::Result<PathBuf, Vec<PathBuf>> {
    let mut looked = Vec::new();
    if let Some(path) = std::env::var_os(DLL_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        if path.is_file() {
            return Ok(path);
        }
        looked.push(path);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let mut dirs = vec![dir.clone(), dir.join("deps")];
        dirs.extend(dir.parent().map(Path::to_path_buf));
        for candidate in dirs.into_iter().map(|d| d.join(DLL_NAME)) {
            if candidate.is_file() {
                return Ok(candidate);
            }
            looked.push(candidate);
        }
    }
    Err(looked)
}

/// `%LOCALAPPDATA%\agent-hardware\vcam`: local, not roaming, because a COM server is
/// registered by absolute path on this machine.
pub fn server_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(local).join("agent-hardware").join("vcam"))
}

/// Copy `source` into the server directory, or find an identical copy already there, and
/// return the copy's path. An identical copy is left alone: whatever has it loaded goes on
/// working. The copy is written under a temporary name and renamed, so a half-written DLL
/// is never at the path a registration names.
pub fn install(source: &Path) -> std::io::Result<PathBuf> {
    let bytes = std::fs::read(source)?;
    let digest = Sha256::digest(&bytes);
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let dir = server_dir().ok_or_else(|| std::io::Error::other("LOCALAPPDATA is not set"))?;
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(format!("agent_hardware_vcam-{hex}.dll"));
    if dest.is_file() {
        return Ok(dest);
    }
    let temp = dir.join(format!(
        "agent_hardware_vcam-{hex}.{}.tmp",
        std::process::id()
    ));
    std::fs::write(&temp, &bytes)?;
    if let Err(e) = std::fs::rename(&temp, &dest) {
        let _ = std::fs::remove_file(&temp);
        // Another daemon may have installed the same copy meanwhile.
        if !dest.is_file() {
            return Err(e);
        }
    }
    Ok(dest)
}

/// Delete copies no registration names any more. One an app still has loaded refuses to
/// go, which the digest in the name makes harmless; a later sweep takes it. Only our own
/// `.dll` names are touched: a `.tmp` may be another daemon's install in progress.
pub fn sweep(keep: &[PathBuf]) {
    let Some(dir) = server_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let ours = name.starts_with("agent_hardware_vcam-") && name.ends_with(".dll");
        if ours && !keep.iter().any(|k| k.eq(&path)) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

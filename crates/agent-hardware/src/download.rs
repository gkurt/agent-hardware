//! Installing an [`Install::Download`](agent_hardware_core::Install::Download): a vendor's zip
//! fetched over HTTPS, checked against its pinned SHA-256, its installer unpacked, checked
//! against its own pin, and run unattended.
//!
//! The installer runs elevated, so everything it is made from lives in a directory only
//! administrators can write (under Program Files): were it in the user's own temp directory, an
//! unelevated program could swap the file between the check and the run. curl and tar are
//! Windows' own, from System32, never from PATH, for the same reason.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// A download's pins, from its requirement.
pub struct Pinned<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub sha256: &'a str,
    pub installer: &'a str,
    pub installer_sha256: &'a str,
    pub args: &'a [&'a str],
}

/// SHA-256 of a file, lower-case hex.
fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Whether a file's contents are the ones pinned; the hash found, for the report, either way.
fn matches(path: &Path, pinned: &str) -> std::io::Result<(bool, String)> {
    let found = sha256_of(path)?;
    Ok((found.eq_ignore_ascii_case(pinned), found))
}

/// Where a download is unpacked and run: `Program Files\agent-hardware\downloads\<name>`.
#[cfg(windows)]
fn work_dir(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles"))?;
    Some(
        PathBuf::from(base)
            .join("agent-hardware")
            .join("downloads")
            .join(name),
    )
}

#[cfg(not(windows))]
fn work_dir(_name: &str) -> Option<PathBuf> {
    None
}

/// A tool of Windows' own: `%SystemRoot%\System32\<exe>`.
#[cfg(windows)]
fn system_tool(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(exe)
}

#[cfg(not(windows))]
fn system_tool(exe: &str) -> PathBuf {
    PathBuf::from(exe)
}

/// Run a program captured, as `install::run_command` does, but from a path.
fn run(program: &Path, args: &[String]) -> Result<std::process::Output, String> {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{} did not start: {e}", program.display()))
}

/// Fetch, check, unpack, check, run. The result entry is `install`'s, plus each stage's
/// outcome; the working directory is removed afterwards, whatever happened.
pub fn install(p: &Pinned) -> (bool, Value) {
    let mut stages: Vec<Value> = Vec::new();
    let dir = work_dir(p.name);
    let outcome = match &dir {
        Some(dir) => install_in(p, dir, &mut stages),
        None => Err("downloaded installers are run only on Windows".into()),
    };
    if let Some(dir) = &dir {
        let _ = std::fs::remove_dir_all(dir);
        // `downloads`, then `agent-hardware`, if nothing else is in them (remove_dir takes
        // only an empty directory; setup's broker and camera live beside `downloads`).
        for parent in dir.ancestors().skip(1).take(2) {
            let _ = std::fs::remove_dir(parent);
        }
    }
    let (ok, output, error) = match outcome {
        Ok(out) => (
            out.status.success(),
            crate::install::tail(&out.stdout, &out.stderr),
            None,
        ),
        Err(e) => (false, Vec::new(), Some(e)),
    };
    (
        ok,
        json!({ "name": p.name, "url": p.url, "ok": ok, "stages": stages, "output": output, "error": error }),
    )
}

fn install_in(
    p: &Pinned,
    dir: &Path,
    stages: &mut Vec<Value>,
) -> Result<std::process::Output, String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let zip = dir.join(agent_hardware_core::Install::download_name(p.url));

    // Redirects (SourceForge sends one to a mirror) must stay on HTTPS too.
    let fetch = run(
        &system_tool("curl.exe"),
        &[
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-filesize",
            "268435456",
            "--output",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain([zip.display().to_string(), p.url.to_string()])
        .collect::<Vec<_>>(),
    )?;
    if !fetch.status.success() {
        return Err(format!(
            "download failed: {}",
            crate::install::tail(&fetch.stdout, &fetch.stderr).join(" ")
        ));
    }
    let (ok, found) =
        matches(&zip, p.sha256).map_err(|e| format!("cannot read the download: {e}"))?;
    stages.push(json!({ "stage": "download", "sha256": found, "pinned": p.sha256, "ok": ok }));
    if !ok {
        return Err(format!(
            "the file at {} is not the one pinned (sha256 {found}, pinned {}); nothing from it ran",
            p.url, p.sha256
        ));
    }

    let unpack = run(
        &system_tool("tar.exe"),
        &[
            "-x".to_string(),
            "-f".to_string(),
            zip.display().to_string(),
            "-C".to_string(),
            dir.display().to_string(),
            p.installer.to_string(),
        ],
    )?;
    if !unpack.status.success() {
        return Err(format!(
            "unpacking {} failed: {}",
            p.installer,
            crate::install::tail(&unpack.stdout, &unpack.stderr).join(" ")
        ));
    }
    let installer = dir.join(p.installer);
    let (ok, found) = matches(&installer, p.installer_sha256)
        .map_err(|e| format!("cannot read {}: {e}", p.installer))?;
    stages.push(json!({ "stage": "installer", "file": p.installer, "sha256": found, "pinned": p.installer_sha256, "ok": ok }));
    if !ok {
        return Err(format!(
            "{} is not the one pinned (sha256 {found}, pinned {}); it did not run",
            p.installer, p.installer_sha256
        ));
    }

    let args: Vec<String> = p.args.iter().map(|s| s.to_string()).collect();
    let out = run(&installer, &args)?;
    stages.push(json!({ "stage": "run", "command": std::iter::once(p.installer.to_string()).chain(args).collect::<Vec<_>>(), "exit": out.status.code() }));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_lower_case_hex_of_the_contents() {
        let dir = std::env::temp_dir().join(format!("agent-hardware-sha-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc");
        std::fs::write(&f, b"abc").unwrap();
        // FIPS 180-2, appendix B.1: SHA-256("abc").
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_of(&f).unwrap(), abc);
        assert!(matches(&f, &abc.to_ascii_uppercase()).unwrap().0);
        assert!(!matches(&f, &"0".repeat(64)).unwrap().0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Fetches com0com's real zip, checks its pin and unpacks the installer, with the
    /// installer's pin made wrong so nothing runs: the stop before running is what is checked.
    /// Needs the network (`cargo test -p agent-hardware -- --ignored download`).
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn download_checks_the_zip_then_refuses_an_installer_that_is_not_pinned() {
        let real = agent_hardware_windows::setup::requirements()
            .into_iter()
            .find(|r| r.name == "com0com")
            .unwrap();
        let agent_hardware_core::Install::Download {
            url,
            sha256,
            installer,
            installer_sha256: pinned,
            ..
        } = real.install
        else {
            panic!("com0com is a download")
        };
        let wrong = "0".repeat(64);
        let p = Pinned {
            name: "com0com-test",
            url,
            sha256,
            installer,
            installer_sha256: &wrong,
            args: &["/S"],
        };
        let dir =
            std::env::temp_dir().join(format!("agent-hardware-download-{}", std::process::id()));
        let mut stages = Vec::new();
        let err = install_in(&p, &dir, &mut stages).unwrap_err();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(stages[0]["stage"], "download");
        assert_eq!(stages[0]["ok"], true, "{stages:?}");
        assert_eq!(stages[1]["stage"], "installer");
        assert_eq!(stages[1]["ok"], false);
        // ...while the file unpacked is the one the real pin names.
        assert_eq!(stages[1]["sha256"], pinned);
        assert_eq!(stages.len(), 2, "nothing ran");
        assert!(err.contains("did not run"), "{err}");
    }
}

//! Compiles the audio HAL plug-in (drivers/macos-audio) into OUT_DIR, universal (arm64 and
//! x86_64), so the binary carries it and `agent-hardware setup` can install it without a
//! separate download. Without the macOS SDK (no Xcode Command Line Tools) the build goes on
//! with an empty plug-in, and `setup` and the `hal` backend say what is missing.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let driver = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../drivers/macos-audio");
    let source = driver.join("AgentHardwareAudio.c");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", driver.join("Info.plist").display());
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("AgentHardwareAudio");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if let Err(why) = compile(&source, &out) {
        println!("cargo:warning=the audio HAL plug-in was not built ({why}); `--via hal` will be unavailable");
        std::fs::write(&out, []).expect("writing an empty plug-in");
    }
}

fn xcrun(args: &[&str]) -> Result<String, String> {
    let o = Command::new("xcrun").args(args).output().map_err(|e| format!("running xcrun: {e}"))?;
    if !o.status.success() {
        return Err(format!("xcrun {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn compile(source: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    let cc = xcrun(&["--sdk", "macosx", "--find", "clang"])?;
    let sdk = xcrun(&["--sdk", "macosx", "--show-sdk-path"])?;
    // -Wfunction-effects checks the IO callbacks against their realtime (`nonblocking`)
    // claim; a clang that predates it would fail on the unknown option under -Werror.
    let probe = Command::new(&cc).args(["-xc", "-Wfunction-effects", "-fsyntax-only", "/dev/null"]).output();
    let effects = probe.is_ok_and(|o| !String::from_utf8_lossy(&o.stderr).contains("unknown warning option"));
    let mut cmd = Command::new(&cc);
    cmd.args(["-isysroot", &sdk, "-bundle", "-arch", "arm64", "-arch", "x86_64", "-mmacosx-version-min=11.0", "-O2"])
        .args(["-Wall", "-Wextra", "-Werror", "-fvisibility=hidden"])
        .args(["-framework", "CoreAudio", "-framework", "CoreFoundation"]);
    if effects {
        cmd.arg("-Wfunction-effects");
    }
    let o = cmd.arg(source).arg("-o").arg(out).output().map_err(|e| format!("running clang: {e}"))?;
    if !o.status.success() {
        return Err(format!("clang failed: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(())
}

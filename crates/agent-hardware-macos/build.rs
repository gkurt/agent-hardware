//! Compiles the audio HAL plug-in (drivers/macos-audio) and the smart card reader driver
//! (drivers/macos-smartcard) into OUT_DIR, universal (arm64 and x86_64), so the binary carries
//! them and `agent-hardware setup` can install them without a separate download. Without the
//! macOS SDK (no Xcode Command Line Tools) the build goes on with empty files, and `setup`
//! and the `hal` and `ifd` backends say what is missing.
//!
//! The camera extension (drivers/macos-camera), the network extension (drivers/macos-network)
//! and the Ethernet driver (drivers/macos-ethernet) are compiled too, though the binary carries
//! none of them: packaging/macos/build-app.sh builds them into the app bundle, signed, as a
//! system extension must be. Compiling them here checks them on every build. The driver needs
//! Xcode's DriverKit SDK, which the Command Line Tools lack; without it the build goes on, and
//! says so.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    build(
        "macos-audio",
        "AgentHardwareAudio.c",
        "11.0",
        &[
            "-bundle",
            "-framework",
            "CoreAudio",
            "-framework",
            "CoreFoundation",
        ],
        "the audio HAL plug-in",
        "hal",
    );
    // A fixed install name: -dynamiclib would record the output path, which differs per
    // build directory, so builds of the same source would not match setup's stamp.
    build(
        "macos-smartcard",
        "AgentHardwareCard.c",
        "11.0",
        &["-dynamiclib", "-install_name", "@rpath/AgentHardwareCard"],
        "the smart card reader driver",
        "ifd",
    );
    // CMIOExtension begins in macOS 12.3. Its protocols' methods take parameters a camera has
    // no use for, hence -Wno-unused-parameter.
    build(
        "macos-camera",
        "AgentHardwareCamera.m",
        "12.3",
        &[
            "-fobjc-arc",
            "-Wno-unused-parameter",
            "-framework",
            "Foundation",
            "-framework",
            "CoreMediaIO",
            "-framework",
            "CoreMedia",
            "-framework",
            "CoreVideo",
        ],
        "the camera extension",
        "cmio",
    );
    build(
        "macos-network",
        "AgentHardwareTunnel.m",
        "11.0",
        &[
            "-fobjc-arc",
            "-Wno-unused-parameter",
            "-framework",
            "Foundation",
            "-framework",
            "NetworkExtension",
        ],
        "the network extension",
        "tunnel",
    );
    driver();
}

/// Build the Ethernet driver with its own script, as build-app.sh does, for this target's
/// architecture only.
fn driver() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../drivers/macos-ethernet");
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        println!("cargo:rerun-if-changed={}", entry.path().display());
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if let Err(why) = xcrun(&["--sdk", "driverkit", "--show-sdk-path"]) {
        println!("cargo:warning=the Ethernet driver was not built (no DriverKit SDK: it comes with Xcode; {why}); `--via dext` needs it");
        return;
    }
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        _ => "x86_64",
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let o = Command::new(dir.join("build.sh"))
        .arg(&out)
        .arg("dev.agent-hardware.cli.ethernet")
        .arg(arch)
        .output();
    match o {
        Ok(o) if o.status.success() => {}
        Ok(o) => panic!(
            "the Ethernet driver failed to build:\n{}",
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => panic!("running drivers/macos-ethernet/build.sh: {e}"),
    }
}

fn build(dir: &str, file: &str, min: &str, link: &[&str], what: &str, via: &str) {
    let driver = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../drivers")
        .join(dir);
    let source = driver.join(file);
    let name = file.rsplit_once('.').map_or(file, |(n, _)| n);
    println!("cargo:rerun-if-changed={}", source.display());
    println!(
        "cargo:rerun-if-changed={}",
        driver.join("Info.plist").display()
    );
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join(name);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if let Err(why) = compile(&source, &out, min, link) {
        println!("cargo:warning={what} was not built ({why}); `--via {via}` will be unavailable");
        std::fs::write(&out, []).expect("writing an empty driver");
    }
}

fn xcrun(args: &[&str]) -> Result<String, String> {
    let o = Command::new("xcrun")
        .args(args)
        .output()
        .map_err(|e| format!("running xcrun: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "xcrun {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn compile(
    source: &std::path::Path,
    out: &std::path::Path,
    min: &str,
    link: &[&str],
) -> Result<(), String> {
    let cc = xcrun(&["--sdk", "macosx", "--find", "clang"])?;
    let sdk = xcrun(&["--sdk", "macosx", "--show-sdk-path"])?;
    // -Wfunction-effects checks the IO callbacks against their realtime (`nonblocking`)
    // claim; a clang that predates it would fail on the unknown option under -Werror.
    let probe = Command::new(&cc)
        .args(["-xc", "-Wfunction-effects", "-fsyntax-only", "/dev/null"])
        .output();
    let effects = source.extension().is_some_and(|e| e == "c")
        && probe
            .is_ok_and(|o| !String::from_utf8_lossy(&o.stderr).contains("unknown warning option"));
    let mut cmd = Command::new(&cc);
    cmd.args([
        "-isysroot",
        &sdk,
        "-arch",
        "arm64",
        "-arch",
        "x86_64",
        &format!("-mmacosx-version-min={min}"),
        "-O2",
    ])
    .args(["-Wall", "-Wextra", "-Werror", "-fvisibility=hidden"])
    .args(link);
    if effects {
        cmd.arg("-Wfunction-effects");
    }
    let o = cmd
        .arg(source)
        .arg("-o")
        .arg(out)
        .output()
        .map_err(|e| format!("running clang: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "clang failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(())
}

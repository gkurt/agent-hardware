//! Windows gives the main thread 1 MiB of stack, where Linux gives 8; clap's parser for this
//! many subcommands needs more than 1 MiB in a debug build. Ask the linker for 8 MiB, as on
//! Linux, rather than moving `main` onto a thread of its own.

fn main() {
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") if windows => println!("cargo:rustc-link-arg-bins=/STACK:8388608"),
        Ok("gnu") if windows => println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608"),
        _ => {}
    }
}

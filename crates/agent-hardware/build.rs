//! Two things for the Windows linker.
//!
//! Windows gives the main thread 1 MiB of stack, where Linux gives 8; clap's parser for this
//! many subcommands needs more than 1 MiB in a debug build. Ask the linker for 8 MiB, as on
//! Linux, rather than moving `main` onto a thread of its own.
//!
//! The app icon (packaging/icons/agent-hardware.ico), which Explorer, the taskbar and Task
//! Manager show for agent-hardware.exe. It goes in as a compiled resource file (.res), which
//! link.exe and lld-link take as an input like an object file, so no resource compiler is
//! needed: this writes the .res itself. GNU ld takes only objects, so a windows-gnu build has
//! no icon.

use std::path::Path;

fn main() {
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") if windows => {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
            let ico = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packaging/icons/agent-hardware.ico");
            println!("cargo:rerun-if-changed={}", ico.display());
            let ico = std::fs::read(&ico).expect("packaging/icons/agent-hardware.ico");
            let res = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("icon.res");
            std::fs::write(&res, icon_res(&ico)).expect("writing icon.res");
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
        Ok("gnu") if windows => println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608"),
        _ => {}
    }
}

/// RT_ICON and RT_GROUP_ICON, from winuser.h.
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

/// A .res holding the icon `ico`: each of its images as an RT_ICON, numbered from 1, and an
/// RT_GROUP_ICON, number 1, listing them. Explorer shows the group with the lowest number.
/// The group is the .ico's directory with each image's 4-byte file offset replaced by its
/// 2-byte RT_ICON number (GRPICONDIRENTRY, in Microsoft's "Icons" docs).
fn icon_res(ico: &[u8]) -> Vec<u8> {
    let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!(
        (u16_at(0), u16_at(2)),
        (0, 1),
        "agent-hardware.ico is not an icon"
    );
    let count = u16_at(4);
    // A .res starts with an empty entry, which marks it as 32-bit.
    let mut res = resource_entry(0, 0, &[]);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let entry = 6 + 16 * usize::from(i);
        let (size, offset) = (u32_at(entry + 8), u32_at(entry + 12));
        res.extend(resource_entry(RT_ICON, i + 1, &ico[offset..offset + size]));
        group.extend(&ico[entry..entry + 12]);
        group.extend((i + 1).to_le_bytes());
    }
    res.extend(resource_entry(RT_GROUP_ICON, 1, &group));
    res
}

/// One resource of a .res, named by numbers: RESOURCEHEADER, the data, and padding to 4 bytes
/// (Microsoft's "Resource File Formats").
fn resource_entry(kind: u16, name: u16, data: &[u8]) -> Vec<u8> {
    // Moveable, pure and discardable, as rc.exe marks icons; nothing for the empty first entry.
    let flags: u16 = if kind == 0 { 0 } else { 0x1030 };
    // en-US, as rc.exe's default; nothing for the empty first entry.
    let language: u16 = if kind == 0 { 0 } else { 0x0409 };
    let mut entry = Vec::with_capacity(32 + data.len() + 3);
    entry.extend((data.len() as u32).to_le_bytes()); // DataSize
    entry.extend(32u32.to_le_bytes()); // HeaderSize
    entry.extend(
        [0xFFFF, kind, 0xFFFF, name]
            .iter()
            .flat_map(|n: &u16| n.to_le_bytes()),
    ); // TYPE, NAME as ordinals
    entry.extend(0u32.to_le_bytes()); // DataVersion
    entry.extend(flags.to_le_bytes()); // MemoryFlags
    entry.extend(language.to_le_bytes()); // LanguageId
    entry.extend(0u32.to_le_bytes()); // Version
    entry.extend(0u32.to_le_bytes()); // Characteristics
    entry.extend(data);
    entry.resize(entry.len().next_multiple_of(4), 0);
    entry
}

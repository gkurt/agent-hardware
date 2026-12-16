//! Disk images for storage devices: a new FAT image, blank or holding a directory's files, and
//! the files on an image afterwards, whatever the host did to them.
//!
//! The image is a "superfloppy": one FAT filesystem across the whole disk, no partition table,
//! which Linux, Windows and macOS all mount from removable media. `fatfs` picks FAT12, 16 or
//! 32 by size, as `mkfs.fat` does. A new image is a sparse temporary file, removed when the
//! device is unplugged.

use agent_hardware_core::{disk_bytes, Error, ErrorCode, Result, DEFAULT_DISK_BYTES};
use serde::Serialize;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The volume label of a new disk (11 bytes, space padded).
const LABEL: [u8; 11] = *b"AGENT HW   ";
/// Room a FAT filesystem takes beyond its files: tables, directories, partly used clusters.
const OVERHEAD: f64 = 1.15;
const SLACK_BYTES: u64 = 4 << 20;
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 32;

/// A disk image file. A temporary one is deleted when dropped.
pub struct Image {
    pub path: PathBuf,
    temporary: bool,
}

impl Drop for Image {
    fn drop(&mut self) {
        if self.temporary {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Image {
    /// An existing image, used in place: the host's writes change it.
    pub fn existing(path: PathBuf) -> Result<Image> {
        let len = std::fs::metadata(&path)
            .map_err(|e| Error::from_io(&format!("reading {}", path.display()), &e))?
            .len();
        if !path.is_file() || len < 512 {
            return Err(Error::invalid(format!(
                "{} is not a disk image",
                path.display()
            )));
        }
        Ok(Image {
            path,
            temporary: false,
        })
    }

    /// A new FAT image of `size` bytes (default: 64 MiB, or more if `from` needs it), holding a
    /// copy of the files under `from`.
    pub fn create(name: &str, size: Option<u64>, from: Option<&Path>) -> Result<Image> {
        let needed = match from {
            Some(dir) => {
                if !dir.is_dir() {
                    return Err(Error::invalid(format!(
                        "{} is not a directory",
                        dir.display()
                    )));
                }
                (tree_bytes(dir, 0)? as f64 * OVERHEAD) as u64 + SLACK_BYTES
            }
            None => 0,
        };
        let bytes = match size {
            Some(s) if s < needed => {
                return Err(Error::invalid(format!(
                    "{} needs a disk of about {} MiB; --size is {} MiB",
                    from.map(|d| d.display().to_string()).unwrap_or_default(),
                    needed.div_ceil(1 << 20),
                    s >> 20
                )))
            }
            Some(s) => disk_bytes(s)?,
            None => disk_bytes(DEFAULT_DISK_BYTES.max(needed.div_ceil(1 << 20) << 20))?,
        };

        let path =
            std::env::temp_dir().join(format!("agent-hardware-{name}-{}.img", std::process::id()));
        let file = crate::paths::private_file()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| Error::from_io(&format!("creating {}", path.display()), &e))?;
        // From here the file is removed again if anything fails.
        let image = Image {
            path,
            temporary: true,
        };
        let io = |what: &str| {
            let what = what.to_string();
            move |e: std::io::Error| Error::internal(format!("{what}: {e}"))
        };
        file.set_len(bytes).map_err(io("sizing the image"))?;
        let mut file = file;
        fatfs::format_volume(
            &mut file,
            fatfs::FormatVolumeOptions::new().volume_label(LABEL),
        )
        .map_err(io("formatting"))?;
        if let Some(dir) = from {
            file.seek(SeekFrom::Start(0)).map_err(io("rewinding"))?;
            let fs = fatfs::FileSystem::new(&mut file, fatfs::FsOptions::new())
                .map_err(io("mounting the new image"))?;
            copy_in(dir, &fs.root_dir(), 0)?;
            fs.unmount().map_err(io("finishing the image"))?;
        }
        Ok(image)
    }
}

/// Bytes of regular files under `dir` (symlinks are not followed).
fn tree_bytes(dir: &Path, depth: usize) -> Result<u64> {
    if depth > MAX_DEPTH {
        return Err(Error::invalid(format!(
            "{} is nested too deep",
            dir.display()
        )));
    }
    let mut total = 0;
    for entry in std::fs::read_dir(dir)
        .map_err(|e| Error::from_io(&format!("reading {}", dir.display()), &e))?
        .flatten()
    {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            total += tree_bytes(&entry.path(), depth + 1)?;
        } else if ft.is_file() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    Ok(total)
}

fn copy_in<T: fatfs::ReadWriteSeek>(
    src: &Path,
    dst: &fatfs::Dir<'_, T>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(Error::invalid(format!(
            "{} is nested too deep",
            src.display()
        )));
    }
    let read =
        |e: std::io::Error, p: &Path| Error::from_io(&format!("reading {}", p.display()), &e);
    for entry in std::fs::read_dir(src).map_err(|e| read(e, src))?.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(Error::invalid(format!(
                "{} has a name that is not UTF-8",
                entry.path().display()
            )));
        };
        let write =
            |e: std::io::Error| Error::internal(format!("writing {name} to the disk image: {e}"));
        if ft.is_dir() {
            copy_in(
                &entry.path(),
                &dst.create_dir(name).map_err(write)?,
                depth + 1,
            )?;
        } else if ft.is_file() {
            let mut from = std::fs::File::open(entry.path()).map_err(|e| read(e, &entry.path()))?;
            let mut to = dst.create_file(name).map_err(write)?;
            std::io::copy(&mut from, &mut to).map_err(write)?;
            to.flush().map_err(write)?;
        }
    }
    Ok(())
}

/// The image, for reading only. `fatfs` writes only when something changes, and reading
/// changes nothing (accessed dates are off by default); refusing writes makes sure, since the
/// host may be using the disk at the same time.
struct ReadOnly(std::fs::File);

impl Read for ReadOnly {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for ReadOnly {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl Write for ReadOnly {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the disk is read for listing only",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct Entry {
    /// Relative to the root, `/`-separated.
    pub path: String,
    /// `file` or `dir`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub size: u64,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub label: String,
    pub capacity: u64,
    pub free: u64,
    pub entries: Vec<Entry>,
    /// More than 10,000 entries: the rest are not listed (or copied).
    pub truncated: bool,
}

fn mount(path: &Path) -> Result<fatfs::FileSystem<ReadOnly>> {
    let file = std::fs::File::open(path)
        .map_err(|e| Error::from_io(&format!("opening {}", path.display()), &e))?;
    fatfs::FileSystem::new(ReadOnly(file), fatfs::FsOptions::new()).map_err(|e| {
        Error::new(ErrorCode::Unsupported, format!("the disk holds no FAT filesystem this can read ({e}); the host may have reformatted it"))
    })
}

/// List the disk's files and directories; with `out`, copy them there too.
pub fn files(image: &Path, out: Option<&Path>) -> Result<Listing> {
    let fs = mount(image)?;
    if let Some(o) = out {
        std::fs::create_dir_all(o)
            .map_err(|e| Error::from_io(&format!("creating {}", o.display()), &e))?;
    }
    let io = |e: std::io::Error| Error::internal(format!("reading the disk: {e}"));
    let stats = fs.stats().map_err(io)?;
    let mut listing = Listing {
        label: fs.volume_label().trim_end().to_string(),
        capacity: stats.total_clusters() as u64 * stats.cluster_size() as u64,
        free: stats.free_clusters() as u64 * stats.cluster_size() as u64,
        entries: Vec::new(),
        truncated: false,
    };
    walk(&fs.root_dir(), "", out, &mut listing, 0)?;
    Ok(listing)
}

fn walk(
    dir: &fatfs::Dir<'_, ReadOnly>,
    prefix: &str,
    out: Option<&Path>,
    listing: &mut Listing,
    depth: usize,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    for entry in dir.iter() {
        let entry = entry.map_err(|e| Error::internal(format!("reading the disk: {e}")))?;
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        if listing.entries.len() >= MAX_ENTRIES {
            listing.truncated = true;
            return Ok(());
        }
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        // FAT names cannot hold '/', '\' or NUL, and '.'/'..' were skipped, so a path stays
        // inside `out`.
        let target = out.map(|o| o.join(&path));
        if entry.is_dir() {
            if let Some(t) = &target {
                std::fs::create_dir_all(t)
                    .map_err(|e| Error::from_io(&format!("creating {}", t.display()), &e))?;
            }
            listing.entries.push(Entry {
                path: path.clone(),
                kind: "dir",
                size: 0,
            });
            walk(&entry.to_dir(), &path, out, listing, depth + 1)?;
        } else {
            if let Some(t) = &target {
                let mut to = std::fs::File::create(t)
                    .map_err(|e| Error::from_io(&format!("creating {}", t.display()), &e))?;
                std::io::copy(&mut entry.to_file(), &mut to)
                    .map_err(|e| Error::internal(format!("copying {path}: {e}")))?;
            }
            listing.entries.push(Entry {
                path,
                kind: "file",
                size: entry.len(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_an_image() {
        let base = std::env::temp_dir().join(format!("ah-disk-test-{}", std::process::id()));
        let src = base.join("src");
        std::fs::create_dir_all(src.join("docs")).unwrap();
        std::fs::write(src.join("hello.txt"), b"hello").unwrap();
        std::fs::write(
            src.join("docs").join("A long file name.md"),
            vec![b'x'; 70_000],
        )
        .unwrap();

        let image = Image::create("test", None, Some(&src)).unwrap();
        assert_eq!(
            std::fs::metadata(&image.path).unwrap().len(),
            DEFAULT_DISK_BYTES
        );
        let out = base.join("out");
        let listing = files(&image.path, Some(&out)).unwrap();
        assert_eq!(listing.label, "AGENT HW");
        let mut paths: Vec<_> = listing
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.size))
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                ("docs", "dir", 0),
                ("docs/A long file name.md", "file", 70_000),
                ("hello.txt", "file", 5)
            ]
        );
        assert_eq!(std::fs::read(out.join("hello.txt")).unwrap(), b"hello");
        assert_eq!(
            std::fs::read(out.join("docs/A long file name.md"))
                .unwrap()
                .len(),
            70_000
        );
        assert!(listing.free > 60 << 20);

        let path = image.path.clone();
        drop(image);
        assert!(!path.exists(), "a temporary image goes with its device");
        assert!(
            Image::create("small", Some(1 << 20), Some(&src)).is_err(),
            "too small for the files"
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}

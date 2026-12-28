//! Moves files to the trash. This is the only place where data of an agent is removed.
//! <https://specifications.freedesktop.org/trash-spec/latest/>

use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{self, Path, PathBuf};
use std::{env, mem, ptr};

/// What it is called.
pub const NAME: &str = "Trash";

/// Moves files and folders to the trash, or nothing if the first one cannot be moved. An error is
/// a message for you.
pub fn recycle(files: &[PathBuf]) -> Result<(), String> {
    let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = data.filter(|dir| dir.is_absolute());
    let data = data.or_else(|| Some(env::home_dir()?.join(".local/share")));
    let data = data.ok_or("Nothing is deleted: home folder not found")?;
    move_all(files, &data.join("Trash"))
}

fn move_all(files: &[PathBuf], trash: &Path) -> Result<(), String> {
    let nothing = |e| format!("Nothing is deleted: {e}");
    for file in files {
        file.symlink_metadata().map_err(nothing)?;
    }
    for (n, file) in files.iter().enumerate() {
        put(file, trash).map_err(|e| match n {
            0 => nothing(e),
            _ => format!("Only a part is in the {NAME}: {e}"),
        })?;
    }
    Ok(())
}

fn put(file: &Path, trash: &Path) -> io::Result<()> {
    let file = path::absolute(file)?;
    match put_in(trash, &file, &file) {
        // Each disk has a trash of its own, and the paths in it begin there.
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            let top = top(&file)?;
            // SAFETY: it only gives a number.
            let user = unsafe { libc::getuid() };
            let short = file.strip_prefix(&top).unwrap_or(&file);
            put_in(&top.join(format!(".Trash-{user}")), &file, short)
        }
        result => result,
    }
}

/// The folder where the disk with this file begins.
fn top(file: &Path) -> io::Result<PathBuf> {
    let disk = file.symlink_metadata()?.dev();
    let is_same = |dir: &&Path| dir.metadata().is_ok_and(|about| about.dev() == disk);
    let top = file.ancestors().skip(1).take_while(is_same).last();
    Ok(top.ok_or(ErrorKind::NotFound)?.to_owned())
}

/// `noted` is what the path of the file is called there.
fn put_in(trash: &Path, file: &Path, noted: &Path) -> io::Result<()> {
    let [files, notes] = ["files", "info"].map(|name| trash.join(name));
    for dir in [&files, &notes] {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let name = file.file_name().ok_or(ErrorKind::InvalidInput)?;
    // Something with the same name may be there already.
    for n in 1_u32.. {
        let mut name = name.to_owned();
        if n > 1 {
            name.push(format!(".{n}"));
        }
        let place = files.join(&name);
        name.push(".trashinfo");
        let note = notes.join(name);
        let mut new = match File::create_new(&note) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            new => new?,
        };
        let is_free = place.symlink_metadata().is_err();
        let result = match is_free {
            true => about(noted)
                .and_then(|about| new.write_all(about.as_bytes()))
                .and_then(|()| new.sync_all())
                .and_then(|()| fs::rename(file, &place)),
            false => Err(ErrorKind::AlreadyExists.into()),
        };
        if result.is_ok() || is_free {
            if result.is_err() {
                let _ = fs::remove_file(note);
            }
            return result;
        }
        let _ = fs::remove_file(note);
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Where the file was and when it was deleted.
fn about(file: &Path) -> io::Result<String> {
    let mut path = String::new();
    for &byte in file.as_os_str().as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                path.push(byte.into());
            }
            _ => write!(path, "%{byte:02X}").map_err(io::Error::other)?,
        }
    }
    // SAFETY: the first pointer may be null, all zeros are a valid time, and it is valid for writing.
    let now = unsafe {
        let mut now: libc::tm = mem::zeroed();
        libc::localtime_r(&libc::time(ptr::null_mut()), &mut now);
        now
    };
    Ok(format!(
        "[Trash Info]\nPath={path}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        now.tm_year + 1900,
        now.tm_mon + 1,
        now.tm_mday,
        now.tm_hour,
        now.tm_min,
        now.tm_sec,
    ))
}

/// Nothing gets into your trash here, each test has a folder of its own for it.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn everything_can_be_restored() {
        let dir = TempDir::new("trash");
        let trash = dir.0.join("Trash");
        let (log, folder) = (dir.0.join("log 100%.jsonl"), dir.0.join("сесія"));
        for text in ["one", "two"] {
            fs::write(&log, text).unwrap();
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("inside"), text).unwrap();
            move_all(&[log.clone(), folder.clone()], &trash).unwrap();
            assert!(!log.exists() && !folder.exists());
        }
        let read = |path: &str| fs::read_to_string(trash.join(path)).unwrap();
        assert_eq!(read("files/log 100%.jsonl"), "one");
        assert_eq!(read("files/log 100%.jsonl.2"), "two");
        assert_eq!(read("files/сесія.2/inside"), "two");
        let about = read("info/log 100%.jsonl.2.trashinfo");
        let [head, path, date] = about.lines().collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(head, "[Trash Info]");
        let expected = format!("Path={}/log%20100%25.jsonl", dir.0.display());
        assert_eq!(path, expected);
        assert_eq!(date.len(), "DeletionDate=2026-12-27T23:59:59".len());
        assert!(read("info/сесія.trashinfo").contains("%D1%81"));
        // Others may not look into it.
        assert_eq!(trash.metadata().unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn a_missing_file_stops_everything() {
        let dir = TempDir::new("trash-missing");
        let (file, trash) = (dir.0.join("file"), dir.0.join("Trash"));
        fs::write(&file, "text").unwrap();
        let error = move_all(&[file.clone(), dir.0.join("missing")], &trash).unwrap_err();
        assert!(error.starts_with("Nothing is deleted: "), "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "text");
        // The trash cannot be there.
        fs::write(&trash, "").unwrap();
        let error = move_all(std::slice::from_ref(&file), &trash).unwrap_err();
        assert!(error.starts_with("Nothing is deleted: "), "{error}");
        assert!(file.exists());
    }

    #[test]
    fn finds_where_a_disk_begins() {
        let dir = TempDir::new("trash-top");
        let file = dir.0.join("file");
        fs::write(&file, "").unwrap();
        let top = top(&file).unwrap();
        assert!(file.starts_with(&top));
        let disk = |path: &Path| path.metadata().unwrap().dev();
        assert_eq!(disk(&top), disk(&file));
        if let Some(above) = top.parent() {
            assert_ne!(disk(above), disk(&file));
        }
    }
}

//! Moves files to the macOS Trash (`~/.Trash`, or `<volume>/.Trashes/<uid>` across disks).

use std::env;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};

pub const NAME: &str = "Trash";

pub fn recycle(files: &[PathBuf]) -> Result<(), String> {
    let home = env::home_dir().ok_or("Nothing is deleted: home folder not found")?;
    move_all(files, &home.join(".Trash"))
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
    match put_in(trash, &file) {
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            let top = top(&file)?;
            // SAFETY: getuid takes no pointers and cannot fail.
            let user = unsafe { libc::getuid() };
            put_in(&top.join(".Trashes").join(user.to_string()), &file)
        }
        result => result,
    }
}

fn top(file: &Path) -> io::Result<PathBuf> {
    let disk = file.symlink_metadata()?.dev();
    let is_same = |dir: &&Path| dir.metadata().is_ok_and(|about| about.dev() == disk);
    let top = file.ancestors().skip(1).take_while(is_same).last();
    Ok(top.ok_or(ErrorKind::NotFound)?.to_owned())
}

fn put_in(trash: &Path, file: &Path) -> io::Result<()> {
    fs::create_dir_all(trash)?;
    let name = file.file_name().ok_or(ErrorKind::InvalidInput)?;
    let stem = name.to_string_lossy();
    for n in 1_u32.. {
        let target = if n == 1 {
            trash.join(name)
        } else {
            trash.join(format!("{stem} {n}"))
        };
        if target.symlink_metadata().is_ok() {
            continue;
        }
        return fs::rename(file, &target);
    }
    Err(ErrorKind::AlreadyExists.into())
}

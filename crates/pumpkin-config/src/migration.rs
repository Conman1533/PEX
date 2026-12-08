use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.tmp"))
}

fn backup_path(path: &Path, version: u32, copy: u32) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
    let suffix = if copy == 0 {
        format!("{name}.v{version}.bak")
    } else {
        format!("{name}.v{version} ({copy}).bak")
    };
    path.with_file_name(suffix)
}

/// Writes `contents` to a sibling temp file, syncs it, and atomically renames over `path`.
pub fn write_atomically(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let temp = temp_path(path);
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(contents.as_ref())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() && temp.is_file() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Copies `contents` to `<file name>.v<version>.bak` next to `path` and returns the copy's path.
/// An existing backup is never overwritten: a taken name gets a counter.
pub fn write_backup(path: &Path, contents: impl AsRef<[u8]>, version: u32) -> io::Result<PathBuf> {
    let mut copy = 0u32;
    loop {
        let backup = backup_path(path, version, copy);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(mut file) => {
                return match file.write_all(contents.as_ref()) {
                    Ok(()) => Ok(backup),
                    Err(err) => {
                        let _ = fs::remove_file(&backup);
                        Err(err)
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => copy += 1,
            Err(err) => return Err(err),
        }
    }
}

/// Copies the directory `path` and everything in it to `<name>.v<version>.bak` next to it, like
/// [`write_backup`], and returns the copy's path.
pub fn backup_dir(path: &Path, version: u32) -> io::Result<PathBuf> {
    let mut copy = 0u32;
    loop {
        let backup = backup_path(path, version, copy);
        match fs::create_dir(&backup) {
            Ok(()) => {
                return match copy_dir_contents(path, &backup) {
                    Ok(()) => Ok(backup),
                    Err(err) => {
                        let _ = fs::remove_dir_all(&backup);
                        Err(err)
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => copy += 1,
            Err(err) => return Err(err),
        }
    }
}

fn copy_dir_contents(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&target)?;
            copy_dir_contents(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

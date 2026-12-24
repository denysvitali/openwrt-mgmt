//! Durable file operations: each has reached flash when it returns. Tests can
//! make any of them the point where power is lost.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub fn sync(path: &Path) -> io::Result<()> {
    crash_point()?;
    flush(&File::open(path)?)
}

/// Writes in place, keeping the permissions of an existing file. New files are
/// private, since configs hold secrets.
pub fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    crash_point()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(content)?;
    flush(&file)
}

/// Atomically replaces `to`.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    crash_point()?;
    fs::rename(from, to)?;
    // The new entry first: losing power in between may leave both, never neither.
    sync_parent(to)?;
    sync_parent(from)
}

/// Gives a file a second name, in place of what had it. Needs no space for the
/// content.
pub fn link(from: &Path, to: &Path) -> io::Result<()> {
    remove_file(to)?;
    crash_point()?;
    fs::hard_link(from, to)?;
    sync_parent(to)
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    crash_point()?;
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result.and_then(|()| sync_parent(path)),
    }
}

/// Not atomic: a crash can leave part of the directory.
pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    crash_point()?;
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result.and_then(|()| sync_parent(path)),
    }
}

fn sync_parent(path: &Path) -> io::Result<()> {
    crash_point()?;
    flush(&File::open(path.parent().unwrap_or(Path::new("/")))?)
}

fn flush(file: &File) -> io::Result<()> {
    // Simulated power loss does not drop caches, and the tests do this a lot.
    if cfg!(test) { Ok(()) } else { file.sync_all() }
}

#[cfg(not(test))]
fn crash_point() -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
pub use crash::{crash_after, crash_point};

#[cfg(test)]
mod crash {
    use std::cell::Cell;
    use std::io;

    thread_local!(static LEFT: Cell<Option<usize>> = const { Cell::new(None) });

    /// Lets `n` operations through, then fails all of them until reset with `None`.
    pub fn crash_after(n: Option<usize>) {
        LEFT.set(n);
    }

    pub fn crash_point() -> io::Result<()> {
        match LEFT.get() {
            None => Ok(()),
            Some(0) => Err(io::Error::other("simulated power loss")),
            Some(n) => {
                LEFT.set(Some(n - 1));
                Ok(())
            }
        }
    }
}

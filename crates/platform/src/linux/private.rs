//! Owner-only files that never follow a symlink.

use kite_core::os::{PlatformError, Result};
use rustix::fs::OFlags;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

fn refused(path: &Path, why: &str) -> PlatformError {
    PlatformError::Refused(format!("{} {why}", path.display()))
}

/// Create `dir` as `0700`, or tighten it. Its last component may not be a symlink.
pub fn ensure_dir(dir: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let handle = open(dir, OpenOptions::new().read(true), OFlags::DIRECTORY)?;
    handle.set_permissions(Permissions::from_mode(0o700))?;
    Ok(())
}

/// Open or create a regular file as `0600` for writing, without truncating it.
pub fn open_write(path: &Path) -> Result<File> {
    let file = open(
        path,
        OpenOptions::new().write(true).create(true),
        OFlags::NONBLOCK,
    )?;
    regular(path, file)
}

pub fn open_read(path: &Path) -> Result<File> {
    regular(
        path,
        open(path, OpenOptions::new().read(true), OFlags::NONBLOCK)?,
    )
}

fn open(path: &Path, options: &mut OpenOptions, extra: OFlags) -> Result<File> {
    let flags = OFlags::NOFOLLOW | extra;
    let result = options
        .mode(0o600)
        .custom_flags(flags.bits() as i32)
        .open(path);
    // The kernel reports a refused symlink as ELOOP, or ENOTDIR for a directory.
    result.map_err(|e| match fs::symlink_metadata(path) {
        Ok(m) if m.is_symlink() => refused(path, "is a symlink"),
        _ => e.into(),
    })
}

fn regular(path: &Path, file: File) -> Result<File> {
    if !file.metadata()?.is_file() {
        return Err(refused(path, "is not a regular file"));
    }
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

/// `Ok(None)` when the file does not exist.
pub fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(PlatformError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

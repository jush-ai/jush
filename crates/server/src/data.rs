//! The backend's databases across a move (`upgrades.md` § Switch, § Rollback):
//!
//! - An upgrade keeps a copy of each database its release will migrate in
//!   `<data>/snapshots/<version>/`.
//! - A rollback returns what the snapshot keeps. It moves the databases it
//!   replaces to `snapshots/abandoned-<version>/`, and puts a copy of the
//!   snapshot's in their place, so the snapshot stays whole for a return taken
//!   again.
//!
//! `snapshots/` may lie on another file system than the databases.
//!
//! Both services are stopped, so the files are consistent. Copies use the file
//! system's copy, which clones where it can.

use std::{
    io,
    path::{Path, PathBuf},
};

use jush_backend_database::{DatabaseKind, SchemaFit, schema_fit};
use semver::Version;

/// The databases of a data directory, relative to it, with their kinds.
fn databases(data: &Path) -> io::Result<Vec<(PathBuf, DatabaseKind)>> {
    let mut databases = Vec::new();
    let control = PathBuf::from("control.sqlite");
    if data.join(&control).try_exists()? {
        databases.push((control, DatabaseKind::Control));
    }
    match std::fs::read_dir(data.join("conversations")) {
        Ok(entries) => {
            for entry in entries {
                let name = entry?.file_name();
                if Path::new(&name).extension().is_some_and(|extension| extension == "sqlite") {
                    databases.push((
                        Path::new("conversations").join(name),
                        DatabaseKind::Conversation,
                    ));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    databases.sort_by(|(left, _), (right, _)| left.cmp(right));
    Ok(databases)
}

/// The databases of `data` that this release would migrate, relative to it. A database it could not open, of a schema neither its
/// own nor in its history, stops the move here, before anything is
/// interrupted, naming each such file.
pub fn migrating(data: &Path) -> io::Result<Vec<PathBuf>> {
    let mut migrating = Vec::new();
    let mut other = Vec::new();
    for (database, kind) in databases(data)? {
        let path = data.join(&database);
        match schema_fit(&path, kind).map_err(io::Error::other)? {
            SchemaFit::Current => {}
            SchemaFit::Migrates => migrating.push(database),
            SchemaFit::Other => other.push(path.display().to_string()),
        }
    }
    if !other.is_empty() {
        return Err(io::Error::other(format!(
            "this release cannot open {}: its schema is neither this release's nor one it migrates from, as when a development build of another unpublished schema made it",
            other.join(", ")
        )));
    }
    Ok(migrating)
}

/// The bytes the snapshot of `databases` needs free.
pub fn size(data: &Path, databases: &[PathBuf]) -> io::Result<u64> {
    let mut total = 0;
    for database in databases {
        total += std::fs::metadata(data.join(database))?.len();
    }
    Ok(total)
}

/// Refuses a write of `bytes` to the filesystem of `path` that would leave it
/// less than the reserve every large write leaves
/// ([`ROOM_RESERVE`](jush_machine_manager_protocol::ROOM_RESERVE)).
pub fn ensure_room(path: &Path, bytes: u64, what: &str) -> io::Result<()> {
    let stats = rustix::fs::statvfs(path)?;
    let free = stats.f_bavail.saturating_mul(stats.f_frsize);
    let needed = bytes.saturating_add(jush_machine_manager_protocol::ROOM_RESERVE);
    if free >= needed {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "Not enough disk space for {what}: needs {:.1} GB more",
        (needed - free) as f64 / 1e9
    )))
}

pub fn snapshot(data: &Path, version: &Version) -> PathBuf {
    data.join("snapshots").join(version.to_string())
}

fn abandoned(data: &Path, version: &Version) -> PathBuf {
    data.join("snapshots").join(format!("abandoned-{version}"))
}

/// Keeps `databases` in the snapshot of `version`, made anew.
pub fn take(
    data: &Path,
    version: &Version,
    databases: &[PathBuf],
    progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let snapshot = snapshot(data, version);
    remove(&snapshot)?;
    std::fs::create_dir_all(&snapshot)?;
    let total = size(data, databases)?;
    let mut done = 0;
    progress(done, total);
    for database in databases {
        let target = snapshot.join(database);
        std::fs::create_dir_all(target.parent().expect("a database lies in a directory"))?;
        copy(&data.join(database), &target, &mut |read| {
            done += read;
            progress(done, total);
        })?;
        std::fs::File::open(&target)?.sync_all()?;
    }
    sync_tree(&snapshot)
}

/// Puts back the databases of `version`'s snapshot, after moving the ones
/// they replace aside as abandoned by `leaving`.
///
/// The snapshot stays whole, so a return taken again after the next attempt
/// at the move puts the same databases back, by a copy, since the next
/// attempt migrates them again. Taken again, it moves aside only what no
/// earlier run moved there, and puts each database back anew.
///
/// Each database is copied beside its place first, which may take minutes
/// from another file system, and takes the place by a rename: a run that ends
/// meanwhile leaves no place empty, where a backend would start a new
/// database.
pub fn restore(data: &Path, version: &Version, leaving: &Version) -> io::Result<()> {
    let snapshot = snapshot(data, version);
    if !snapshot.try_exists()? {
        return Err(io::Error::other(format!(
            "the databases of {version} cannot be put back: {} is not there; mount its file system, if it has one of its own",
            snapshot.display()
        )));
    }
    let aside = abandoned(data, leaving);
    let owner = std::fs::metadata(data)?;
    let mut touched = std::collections::BTreeSet::new();
    for (database, _) in databases(&snapshot)? {
        let kept = snapshot.join(&database);
        let target = data.join(&database);
        let moved = aside.join(&database);
        std::fs::create_dir_all(moved.parent().expect("a database lies in a directory"))?;
        let partial = with_suffix(&target, PARTIAL);
        copy(&kept, &partial, &mut |_| {})?;
        own_like(&partial, &owner)?;
        std::fs::File::open(&partial)?.sync_all()?;
        // One an earlier run set aside may still have its original here.
        let mut original_stands = true;
        if !moved.try_exists()? {
            original_stands = false;
            // The database last: where it stands, all of it does.
            for suffix in LOG_FILES.into_iter().chain([""]) {
                original_stands |= set_aside(&with_suffix(&target, suffix), &with_suffix(&moved, suffix))?;
            }
        }
        if original_stands {
            // What stands aside is on disk before its original goes.
            for directory in moved.ancestors().skip(1).take_while(|directory| *directory != data) {
                crate::layout::sync_directory(directory)?;
            }
            for suffix in LOG_FILES {
                remove_file_if_there(&with_suffix(&target, suffix))?;
            }
        }
        std::fs::rename(&partial, &target)?;
        touched.extend([target.parent(), moved.parent()].into_iter().flatten().map(Path::to_path_buf));
    }
    for directory in touched {
        crate::layout::sync_directory(&directory)?;
    }
    Ok(())
}

/// The suffixes of a database's write-ahead log, which belongs to its database
/// and goes with it, so none is left to stand beside the one put back.
const LOG_FILES: [&str; 2] = ["-wal", "-shm"];

/// The suffix of a copy until it is whole and on disk, and takes its name.
const PARTIAL: &str = ".partial";

/// Moves `from`, if it is there, to `to` by a rename. Onto another file system
/// it copies instead and leaves `from` for the caller to remove: a run that
/// ended before the whole database stood aside finds all of it in its place.
/// Answers whether it left `from`.
fn set_aside(from: &Path, to: &Path) -> io::Result<bool> {
    match std::fs::rename(from, to) {
        // Also the answer for a file that is not there.
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {}
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => return Ok(false),
    }
    let source = match std::fs::metadata(from) {
        Ok(source) => source,
        // One copied by a run that did not finish belongs to a database that
        // changed since.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            remove_file_if_there(to)?;
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let partial = with_suffix(to, PARTIAL);
    copy(from, &partial, &mut |_| {})?;
    match own_like(&partial, &source) {
        // A file system that keeps no owners, as `mv` takes it.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) => {}
        owned => owned?,
    }
    std::fs::File::open(&partial)?.sync_all()?;
    std::fs::rename(&partial, to)?;
    // The log's name is on disk before the database's.
    crate::layout::sync_directory(to.parent().expect("a database lies in a directory"))?;
    Ok(true)
}

/// Syncs `directory` and the directories below it, so the renames and links
/// in them are on disk.
fn sync_tree(directory: &Path) -> io::Result<()> {
    crate::layout::sync_directory(directory)?;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    Ok(())
}

fn remove_file_if_there(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes the snapshots but those of `kept`, as a move that succeeded
/// does.
pub fn prune(data: &Path, kept: &[String]) -> io::Result<()> {
    let snapshots = data.join("snapshots");
    let entries = match std::fs::read_dir(&snapshots) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if !kept.iter().any(|name| entry.file_name() == name.as_str()) {
            remove(&entry.path())?;
        }
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Gives `path` the owner `owner` tells, such as the data directory's, whose
/// service user writes it; a copy that the root `jush-server` made is root's
/// otherwise.
fn own_like(path: &Path, owner: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    if std::fs::metadata(path)?.uid() == owner.uid() {
        return Ok(());
    }
    std::os::unix::fs::chown(path, Some(owner.uid()), Some(owner.gid()))
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}


/// Copies `from` to `to` a range at a time, telling each range's bytes, as
/// `std::fs::copy` copies: through `copy_file_range`, which clones where the
/// file system can, or by reads and writes where the kernel refuses it.
fn copy(from: &Path, to: &Path, copied: &mut dyn FnMut(u64)) -> io::Result<()> {
    use std::io::{Read as _, Write as _};
    const RANGE: usize = 64 << 20;
    let mut source = std::fs::File::open(from)?;
    let mut target = std::fs::File::create(to)?;
    let mut ranges = true;
    let mut buffer = Vec::new();
    loop {
        let moved = if ranges {
            match copy_range(&source, &target, RANGE)? {
                Some(moved) => moved,
                None => {
                    ranges = false;
                    buffer.resize(8 << 20, 0);
                    continue;
                }
            }
        } else {
            let read = source.read(&mut buffer)?;
            target.write_all(&buffer[..read])?;
            read
        };
        if moved == 0 {
            break;
        }
        copied(moved as u64);
    }
    target.set_permissions(source.metadata()?.permissions())
}

/// One range of `source` copied onto `target` by the kernel; none where it
/// does not copy between these files.
#[cfg(target_os = "linux")]
fn copy_range(source: &std::fs::File, target: &std::fs::File, length: usize) -> io::Result<Option<usize>> {
    use rustix::io::Errno;
    match rustix::fs::copy_file_range(source, None, target, None, length) {
        Ok(moved) => Ok(Some(moved)),
        Err(Errno::XDEV | Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn copy_range(_: &std::fs::File, _: &std::fs::File, _: usize) -> io::Result<Option<usize>> {
    Ok(None)
}

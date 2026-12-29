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
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use jush_backend_database::{DatabaseKind, SchemaFit, schema_fit};
use jush_machine_manager_protocol::ROOM_RESERVE;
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

/// A file the upgrade copies after shutdown, when SQLite has written back
/// the pages that were still in its log during preparation.
pub struct Migrating {
    path: PathBuf,
    file: std::fs::Metadata,
    committed_bytes: u64,
}

/// The databases of `data` that this release would migrate. A database it
/// could not open, of a schema neither its own nor in its history, stops the
/// move here, before anything is interrupted, naming each such file.
pub fn migrating(data: &Path) -> io::Result<Vec<Migrating>> {
    let mut migrating = Vec::new();
    let mut other = Vec::new();
    for (database, kind) in databases(data)? {
        let path = data.join(&database);
        match schema_fit(&path, kind).map_err(io::Error::other)? {
            SchemaFit::Current => {}
            SchemaFit::Migrates { bytes } => migrating.push(Migrating {
                path: database,
                file: std::fs::metadata(&path)?,
                committed_bytes: bytes,
            }),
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

/// Refuses a write of `bytes` that would leave less than [`ROOM_RESERVE`]
/// on the file system of `path`.
pub fn ensure_room(path: &Path, bytes: u64, what: &str) -> io::Result<()> {
    let needed = bytes.saturating_add(ROOM_RESERVE);
    let stats = rustix::fs::statvfs(path)?;
    if stats.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY) {
        return Err(io::Error::other(format!("{} is on a read-only file system", path.display())));
    }
    let free = stats.f_bavail.saturating_mul(stats.f_frsize);
    if free >= needed {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "Free {} for {what}: {}",
        crate::progress::size(needed - free),
        path.display()
    )))
}

fn snapshots(data: &Path) -> PathBuf {
    data.join("snapshots")
}

pub fn snapshot(data: &Path, version: &Version) -> PathBuf {
    snapshots(data).join(version.to_string())
}

fn abandoned(data: &Path, version: &Version) -> PathBuf {
    snapshots(data).join(format!("abandoned-{version}"))
}

/// A failed start must be able to put the originals back *and* keep the
/// snapshot. Estimate the failed release's databases at their size after
/// shutdown. The reserve is for changes we cannot measure yet, such as the
/// log a migration leaves on a failed start, not for a second copy.
pub fn check_snapshot(data: &Path, from: &Version, to: &Version, migrating: &[Migrating]) -> io::Result<()> {
    let snapshots = snapshots(data);
    std::fs::create_dir_all(&snapshots)?;
    let mut room = RestoreRoom::new(data, to)?;
    let mut added = 0_u64;
    let mut growth = 0_u64;
    for database in migrating.iter().rev() {
        let bytes = database.committed_bytes.max(database.file.len());
        added = added.saturating_add(bytes);
        growth = growth.saturating_add(bytes - database.file.len());
        room.include(&database.path, bytes, bytes, reclaimed(&database.file))?;
    }
    // A retry replaces its own snapshot before writing another byte. It
    // cannot count on reclaiming any other release's snapshot.
    let previous = snapshot(data, from);
    if previous.try_exists()? {
        for (file, _) in databases(&previous)? {
            added = added.saturating_sub(reclaimed(&std::fs::symlink_metadata(previous.join(file))?));
        }
    }
    let local = growth.saturating_add(room.staged);
    if room.location != Location::SameMount {
        ensure_room(data, local, "database recovery")?;
    }
    if room.location != Location::Separate {
        added = added.saturating_add(local);
    }
    ensure_room(&snapshots, added.saturating_add(room.saved), "snapshots")
}

/// Checks a requested rollback while the server still runs. A return after
/// a failed start, or an interrupted move, must not wait for a reserve.
pub fn check_restore(data: &Path, snapshot: &Path, leaving: &Version) -> io::Result<()> {
    let mut room = RestoreRoom::new(data, leaving)?;
    for (database, _) in databases(snapshot)?.into_iter().rev() {
        let kept = std::fs::metadata(snapshot.join(&database))?.len();
        let target = data.join(&database);
        let mut current = 0_u64;
        let mut released = 0_u64;
        for suffix in LOG_FILES.into_iter().chain([""]) {
            if let Some(file) = metadata_if_there(&with_suffix(&target, suffix))? {
                current = current.saturating_add(file.len());
                released = released.saturating_add(reclaimed(&file));
            }
        }
        room.include(&database, kept, current, released)?;
    }
    ensure_room(data, room.staged, "restoring the databases")?;
    // A bind mount can be read-only even when the data mount is writable.
    if room.saved > 0 || room.location == Location::BindMount {
        ensure_room(&snapshots(data), room.saved, "saving the current databases")?;
    }
    Ok(())
}

/// Space [`restore`] needs in addition to the snapshot it keeps intact.
struct RestoreRoom {
    location: Location,
    aside: Option<PathBuf>,
    staged: u64,
    saved: u64,
}

impl RestoreRoom {
    fn new(data: &Path, leaving: &Version) -> io::Result<Self> {
        let aside = abandoned(data, leaving);
        Ok(Self {
            location: location(data, &snapshots(data))?,
            aside: aside.try_exists()?.then_some(aside),
            staged: 0,
            saved: 0,
        })
    }

    /// Include each database in reverse restore order. Its copy must fit
    /// before the original can give any space back to the copies that
    /// follow. A rename gives nothing back; an earlier return that already
    /// saved the original needs no second copy of it.
    fn include(&mut self, database: &Path, kept: u64, current: u64, released: u64) -> io::Result<()> {
        let saved = match &self.aside {
            Some(aside) => aside.join(database).try_exists()?,
            None => false,
        };
        if saved || self.location != Location::SameMount {
            self.staged = self.staged.saturating_sub(released);
        }
        self.staged = self.staged.saturating_add(kept);
        if !saved {
            match self.location {
                Location::SameMount => {}
                Location::BindMount => self.staged = self.staged.saturating_add(current),
                Location::Separate => self.saved = self.saved.saturating_add(current),
            }
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
enum Location {
    SameMount,
    BindMount,
    Separate,
}

fn location(data: &Path, snapshots: &Path) -> io::Result<Location> {
    if std::fs::metadata(data)?.dev() != std::fs::metadata(snapshots)?.dev() {
        return Ok(Location::Separate);
    }
    // Linux refuses a rename across mounts even when they share a disk.
    // If the kernel cannot tell us, allow for the copy.
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
        let mount = |path: &Path| {
            let stat = statx(CWD, path, AtFlags::empty(), StatxFlags::MNT_ID).ok()?;
            (stat.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(stat.stx_mnt_id)
        };
        if !matches!((mount(data), mount(snapshots)), (Some(a), Some(b)) if a == b) {
            return Ok(Location::BindMount);
        }
    }
    Ok(Location::SameMount)
}

/// A sparse file gives back only its allocated blocks, and a hard link
/// gives back nothing while another name remains.
fn reclaimed(file: &std::fs::Metadata) -> u64 {
    if file.is_file() && file.nlink() == 1 { file.blocks().saturating_mul(512) } else { 0 }
}

fn metadata_if_there(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Keeps `databases` in the snapshot of `version`, made anew.
pub fn take(
    data: &Path,
    version: &Version,
    databases: &[Migrating],
    progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let snapshot = snapshot(data, version);
    remove(&snapshot)?;
    std::fs::create_dir_all(&snapshot)?;
    let total = databases.iter().map(|database| database.file.len()).sum();
    let mut done = 0;
    progress(done, total);
    for database in databases {
        let target = snapshot.join(&database.path);
        std::fs::create_dir_all(target.parent().expect("a database lies in a directory"))?;
        copy(&data.join(&database.path), &target, &mut |read| {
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
    let restoring = databases(&snapshot)?;
    // A retry starts from the first database. A later one's interrupted
    // copy can occupy the only room for the first one until removed.
    for (database, _) in &restoring {
        remove_file_if_there(&with_suffix(&data.join(database), PARTIAL))?;
    }
    for (database, _) in restoring {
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
    let snapshots = snapshots(data);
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

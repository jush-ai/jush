use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use jush_runner_process::private_files::chmod;
use jush_runner_protocol::files::Drive;
use jush_runner_protocol::wire::{self, Frame, FsOk, FsResult, Inbound, Outbound, Timestamp};
use futures_util::future::BoxFuture;
use tokio::fs;
use tokio_util::sync::CancellationToken;

use jush_command_sdk::paths::resolve;

/// A move to a worktree chosen from a listing needs the project report
/// first. Checking every project can block on an unrelated disk. Queue
/// behind one such check per connection outside the blocking pool, and
/// hold its slot even if the caller goes away once the check starts.
#[derive(Clone)]
pub struct ListingReports(Arc<tokio::sync::Mutex<wire::Backlog>>);

impl ListingReports {
    pub fn new(backlog: wire::Backlog) -> Self {
        Self(Arc::new(tokio::sync::Mutex::new(backlog)))
    }

    async fn before_reply(&self, cancel: &CancellationToken) -> io::Result<()> {
        let backlog = self.0.clone().lock_owned().await;
        check_cancelled(cancel)?;
        tokio::task::spawn_blocking(move || backlog.report()).await.map_err(io::Error::other)
    }
}

/// Returns None for messages owned by other runner subsystems. A file's
/// contents are not answered here: they travel through pipes
/// (`crate::files`).
pub async fn handle(
    message: &Inbound,
    default_cwd: &Path,
    cancel: &CancellationToken,
    reports: &ListingReports,
) -> Option<Result<Frame, wire::WireError>> {
    let id = message.fs_request_id()?;
    // Before anything is read (`crates/runner-device/src/numbers.rs`).
    let read_at = crate::numbers::read_at();
    let refuse = |code: Option<String>, message: String| {
        wire::encode(&Outbound::FsError {
            id: id.to_owned(),
            read_at: read_at.clone(),
            code,
            message,
        })
    };
    Some(match call(message, default_cwd, cancel, reports).await {
        Ok(result) => wire::encode(&Outbound::FsOk(FsOk {
            id: id.to_owned(),
            read_at: read_at.clone(),
            result,
        }))
        .and_then(|reply| {
            wire::within_limit(reply, |reason| refuse(Some("too_large".into()), reason))
        }),
        Err(error) => refuse(error_code(&error).map(String::from), error.to_string()),
    })
}

/// Carries out one filesystem request whose answer is a message, the
/// backend's or a direct channel's (`crates/runner-protocol/src/direct.rs`): the request's paths resolved against `default_cwd`.
pub async fn call(
    message: &Inbound,
    default_cwd: &Path,
    cancel: &CancellationToken,
    reports: &ListingReports,
) -> io::Result<FsResult> {
    use Inbound::*;
    check_cancelled(cancel)?;
    let path = |path: &str, cwd: &Option<String>| {
        resolve(cwd.as_deref().map(Path::new).unwrap_or(default_cwd), path)
    };
    Ok(match message {
        FsExists {
            path: value, cwd, ..
        } => {
            let exists = match fs::symlink_metadata(path(value, cwd)?).await {
                Ok(_) => true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error),
            };
            FsResult::Exists(exists)
        }
        FsHashFile {
            path: value,
            cwd,
            limit,
            ..
        } => FsResult::HashFile(crate::files::hash(path(value, cwd), *limit, cancel).await?),
        FsStat {
            path: value, cwd, ..
        } => FsResult::Stat(stat(fs::metadata(path(value, cwd)?).await?)?),
        FsLstat {
            path: value, cwd, ..
        } => FsResult::Lstat(stat(fs::symlink_metadata(path(value, cwd)?).await?)?),
        FsReaddir {
            path: value, cwd, ..
        } => {
            let entries = list(&path(value, cwd)?, cancel).await?;
            reports.before_reply(cancel).await?;
            FsResult::Readdir(entries)
        }
        FsDrives { .. } => FsResult::Drives(drives(cancel).await?),
        FsMkdir {
            path: value,
            cwd,
            recursive,
            ..
        } => {
            let target = path(value, cwd)?;
            if *recursive == Some(true) {
                fs::create_dir_all(target).await?;
            } else {
                fs::create_dir(target).await?;
            }
            FsResult::Mkdir
        }
        FsRm {
            path: value,
            cwd,
            recursive,
            force,
            ..
        } => {
            match remove(&path(value, cwd)?, *recursive == Some(true), cancel).await {
                Err(error) if *force == Some(true) && error.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
            FsResult::Rm
        }
        FsRemoveAll { paths, .. } => {
            for value in paths {
                remove_all(&path(value, &None)?, cancel).await?;
            }
            FsResult::RemoveAll
        }
        FsCp {
            path: value,
            cwd,
            destination,
            recursive,
            ..
        } => {
            let source = path(value, cwd)?;
            let destination = path(destination, cwd)?;
            copy(&source, &destination, *recursive == Some(true), cancel).await?;
            FsResult::Cp
        }
        FsMv {
            path: value,
            cwd,
            destination,
            ..
        } => {
            let source = path(value, cwd)?;
            let destination = path(destination, cwd)?;
            match fs::rename(&source, &destination).await {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                    copy(&source, &destination, true, cancel).await?;
                    remove(&source, true, cancel).await?;
                }
                Err(error) => return Err(error),
            }
            FsResult::Mv
        }
        FsChmod {
            path: value,
            cwd,
            mode,
            ..
        } => {
            chmod(&path(value, cwd)?, *mode).await?;
            FsResult::Chmod
        }
        FsSymlink {
            path: value,
            cwd,
            target,
            ..
        } => {
            symlink(Path::new(target), &path(value, cwd)?).await?;
            FsResult::Symlink
        }
        FsLink {
            path: value,
            cwd,
            existing_path,
            ..
        } => {
            fs::hard_link(path(existing_path, cwd)?, path(value, cwd)?).await?;
            FsResult::Link
        }
        FsReadlink {
            path: value, cwd, ..
        } => FsResult::Readlink(
            fs::read_link(path(value, cwd)?)
                .await?
                .to_string_lossy()
                .into_owned(),
        ),
        // The directory's canonical name (`crates/backend-database/src/selection.rs`): links followed, no trailing separator, the
        // file system's spelling, and on Windows a drive path rather than
        // the verbatim `\\?\` form the system answers with.
        FsRealpath {
            path: value, cwd, ..
        } => {
            let path = path(value, cwd)?;
            let real = tokio::task::spawn_blocking(move || dunce::canonicalize(path))
                .await
                .map_err(std::io::Error::other)??;
            FsResult::Realpath(real.to_string_lossy().into_owned())
        }
        // The real path as `FsRealpath` names it, of a directory only: one
        // question where a move asked two.
        FsDirectory {
            path: value,
            cwd,
            create,
            ..
        } => {
            let path = path(value, cwd)?;
            let create = *create;
            let real = tokio::task::spawn_blocking(move || {
                if create {
                    make_directory(&path)?;
                }
                let real = dunce::canonicalize(path)?;
                if std::fs::metadata(&real)?.is_dir() {
                    Ok(real)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        format!("{} is not a directory", real.display()),
                    ))
                }
            })
            .await
            .map_err(std::io::Error::other)??;
            FsResult::Directory(real.to_string_lossy().into_owned())
        }
        FsUtimes {
            path: value,
            cwd,
            atime,
            mtime,
            ..
        } => {
            let target = path(value, cwd)?;
            let atime = file_time(*atime);
            let mtime = file_time(*mtime);
            tokio::task::spawn_blocking(move || filetime::set_file_times(target, atime, mtime))
                .await
                .map_err(io::Error::other)??;
            FsResult::Utimes
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a filesystem request",
            ));
        }
    })
}

/// The directory's entries, each with its own metadata, as `lstat` reads
/// it, and a symbolic link's target with what is there, so a listing
/// answers in one reply (`crates/runner-device/src/lib.rs`).
pub(crate) async fn list(
    path: &Path,
    cancel: &CancellationToken,
) -> io::Result<Vec<wire::DirEntry>> {
    let mut directory = read_dir(path, cancel).await?;
    let mut entries = Vec::new();
    while let Some(entry) = directory.next_entry().await? {
        check_cancelled(cancel)?;
        let metadata = match entry.metadata().await {
            Ok(metadata) => metadata,
            // Removed since the directory named it: no longer listed.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        // On Windows a junction is a link as well (`FileType::is_symlink`).
        let link = if metadata.file_type().is_symlink() {
            let at = entry.path();
            match tokio::task::spawn_blocking(move || symbolic_link(&at))
                .await
                .map_err(io::Error::other)?
            {
                Ok(link) => Some(link),
                // Removed since the directory named it: no longer listed.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        entries.push(entry_of(entry.file_name().to_string_lossy().into_owned(), &metadata, link)?);
    }
    Ok(entries)
}

/// A listing's entry from its own metadata and, for a link, where it points.
pub(crate) fn entry_of(
    name: String,
    metadata: &std::fs::Metadata,
    link: Option<wire::SymbolicLink>,
) -> io::Result<wire::DirEntry> {
    let kind = metadata.file_type();
    Ok(wire::DirEntry {
        name,
        is_file: kind.is_file(),
        is_directory: kind.is_dir(),
        size: metadata.len(),
        mtime: modified(metadata)?,
        link,
    })
}

/// The link at `path`: its target as written, and what is there once every
/// link on the way is followed.
pub(crate) fn symbolic_link(path: &Path) -> io::Result<wire::SymbolicLink> {
    let target = std::fs::read_link(path)?.to_string_lossy().into_owned();
    let followed = std::fs::metadata(path).map(|metadata| {
        let kind = metadata.file_type();
        (kind.is_file(), kind.is_dir())
    });
    Ok(wire::SymbolicLink {
        target,
        leads_to: link_target(followed),
    })
}

/// What a link leads to, from the metadata found by following it, as whether it
/// is a file and whether a directory.
///
/// A failure to follow it is never a failure of the listing it is part of
/// (`crates/runner-device/src/lib.rs`):
///
/// - Nothing there, a name on the way that does not exist or is no directory,
///   is a missing target.
/// - Any other failure, a directory on the way that may not be searched, a loop
///   of links, a failing disk, is an unreadable one with the system's reason.
pub(crate) fn link_target(followed: io::Result<(bool, bool)>) -> wire::LinkTarget {
    match followed {
        Ok((true, _)) => wire::LinkTarget::File,
        Ok((_, true)) => wire::LinkTarget::Directory,
        Ok(_) => wire::LinkTarget::Other,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            wire::LinkTarget::Missing
        }
        Err(error) => wire::LinkTarget::Unreadable {
            reason: jush_command_sdk::errors::reason(&error),
        },
    }
}

/// The device's Windows logical drives (`C:\`, `D:\`), empty on Unix.
pub(crate) async fn drives(cancel: &CancellationToken) -> io::Result<Vec<Drive>> {
    check_cancelled(cancel)?;
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
    #[cfg(windows)]
    {
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || windows_drives(&cancel))
            .await
            .map_err(io::Error::other)?
    }
}

#[cfg(windows)]
fn windows_drives(cancel: &CancellationToken) -> io::Result<Vec<Drive>> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    use jush_runner_protocol::files::{DriveKind, MAX_SAFE_INTEGER};
    use windows_sys::Win32::Foundation::ERROR_NOT_READY;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SetThreadErrorMode,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_NO_ROOT_DIR, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
    };

    /// Suppresses Windows' modal "Insert a disk" dialogs while probing drives,
    /// restoring the thread's previous error mode on exit.
    struct ErrorModeGuard {
        previous: u32,
        restore: bool,
    }
    impl Drop for ErrorModeGuard {
        fn drop(&mut self) {
            if self.restore {
                // SAFETY: `self.previous` was returned by `SetThreadErrorMode`
                // on this thread, and a null `lpOldMode` is permitted.
                unsafe {
                    SetThreadErrorMode(self.previous, ptr::null_mut());
                }
            }
        }
    }

    let mut previous = 0u32;
    // SAFETY: `previous` is a valid aligned out-pointer for the call's duration.
    let restore = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut previous) != 0 };
    let _guard = ErrorModeGuard { previous, restore };

    // SAFETY: `GetLogicalDrives` takes no pointers and returns a 26-bit mask,
    // or 0 on failure (in which case `GetLastError` holds the error).
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut result = Vec::new();
    for i in 0u8..26 {
        if mask & (1u32 << i) == 0 {
            continue;
        }
        check_cancelled(cancel)?;
        let letter = (b'A' + i) as char;
        let root = [b'A' as u16 + u16::from(i), b':' as u16, b'\\' as u16, 0];
        // SAFETY: `root` is a NUL-terminated UTF-16 drive root string (`X:\`).
        let raw_kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        if raw_kind == DRIVE_NO_ROOT_DIR {
            continue;
        }
        let kind = match raw_kind {
            DRIVE_FIXED => DriveKind::Fixed,
            DRIVE_REMOVABLE => DriveKind::Removable,
            DRIVE_REMOTE => DriveKind::Network,
            DRIVE_CDROM => DriveKind::Optical,
            DRIVE_RAMDISK => DriveKind::Ram,
            _ => DriveKind::Other,
        };
        let path = format!("{letter}:\\");
        // An unreachable mapped SMB share can block volume and space queries
        // for tens of seconds, so network drives list without probing them.
        if kind == DriveKind::Network {
            result.push(Drive {
                path,
                label: None,
                kind,
                size: None,
                available: None,
            });
            continue;
        }

        let mut volume = [0u16; 261];
        // SAFETY: `root` is NUL-terminated UTF-16, `volume` is a writable
        // 261-element UTF-16 buffer matching its length argument, and all other
        // optional out-pointers are null.
        let got_volume = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            ) != 0
        };
        let label = if got_volume {
            let end = volume.iter().position(|&c| c == 0).unwrap_or(volume.len());
            let name = OsString::from_wide(&volume[..end])
                .to_string_lossy()
                .trim()
                .to_owned();
            (!name.is_empty()).then_some(name)
        } else {
            let err = io::Error::last_os_error().raw_os_error();
            // Empty removable and optical slots match File Explorer's default
            // "Hide empty drives"; locked fixed drives still appear.
            if matches!(kind, DriveKind::Removable | DriveKind::Optical)
                && err == Some(ERROR_NOT_READY as i32)
            {
                continue;
            }
            None
        };

        let mut available_bytes = 0u64;
        let mut total_bytes = 0u64;
        // SAFETY: `root` is NUL-terminated UTF-16, `available_bytes` and
        // `total_bytes` are valid writable out-pointers, and the fourth
        // out-pointer is optional and null.
        let got_space = unsafe {
            GetDiskFreeSpaceExW(
                root.as_ptr(),
                &mut available_bytes,
                &mut total_bytes,
                ptr::null_mut(),
            ) != 0
        };
        // Values past JavaScript's safe integer range are omitted so JSON
        // validation never rejects an unusually large cluster or virtual volume.
        let size = (got_space && total_bytes <= MAX_SAFE_INTEGER).then_some(total_bytes);
        let available = (got_space && available_bytes <= MAX_SAFE_INTEGER).then_some(available_bytes);

        result.push(Drive {
            path,
            label,
            kind,
            size,
            available,
        });
    }
    Ok(result)
}

/// Out of open files, reading a directory waits for one (`crates/command-sdk/src/descriptors.rs`).
async fn read_dir(path: &Path, cancel: &CancellationToken) -> io::Result<fs::ReadDir> {
    jush_command_sdk::descriptors::retry(cancel, || fs::read_dir(path)).await
}

/// Removes `path` with everything in it, each directory in it made
/// writable first, so a read-only one's entries can go; nothing there is
/// removed already.
pub(crate) async fn remove_all(path: &Path, cancel: &CancellationToken) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() {
        let mut pending = vec![path.to_owned()];
        while let Some(directory) = pending.pop() {
            check_cancelled(cancel)?;
            chmod(&directory, 0o755).await?;
            let mut entries = read_dir(&directory, cancel).await?;
            while let Some(entry) = entries.next_entry().await? {
                if entry.file_type().await?.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
    }
    remove(path, true, cancel).await
}

async fn remove(path: &Path, recursive: bool, cancel: &CancellationToken) -> io::Result<()> {
    if fs::symlink_metadata(path).await?.is_dir() {
        if !recursive {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "recursive removal is required for a directory",
            ));
        }
        // Out of open files, the removal waits for one and continues where
        // it stopped.
        jush_command_sdk::descriptors::retry(cancel, || fs::remove_dir_all(path)).await
    } else {
        fs::remove_file(path).await
    }
}

pub async fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::symlink(target, link).await
    }
    #[cfg(windows)]
    {
        let resolved = if target.is_absolute() {
            target.to_owned()
        } else {
            link.parent().unwrap_or(Path::new(".")).join(target)
        };
        if fs::metadata(resolved)
            .await
            .is_ok_and(|metadata| metadata.is_dir())
        {
            fs::symlink_dir(target, link).await
        } else {
            fs::symlink_file(target, link).await
        }
    }
}

async fn copy(
    source: &Path,
    destination: &Path,
    recursive: bool,
    cancel: &CancellationToken,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(source).await?;
    if metadata.is_dir() {
        if !recursive {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "recursive copy is required for a directory",
            ));
        }
        let canonical_source = fs::canonicalize(source).await?;
        let canonical_destination = canonical_destination(destination).await?;
        if canonical_destination.starts_with(&canonical_source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot copy a directory into itself",
            ));
        }
    }
    copy_entry(source, destination, cancel).await
}

/// Makes the directory at `path` with its parents unless it exists. A path
/// that cannot be one fails naming what is wrong with its existing part,
/// since the system's own answer says "already exists" for a directory under
/// a file on Windows and gives no reason for a drive that is not there.
fn make_directory(path: &Path) -> io::Result<()> {
    let mut existing = None;
    for ancestor in path.ancestors() {
        match std::fs::metadata(ancestor) {
            Ok(metadata) => {
                existing = Some((ancestor, metadata));
                break;
            }
            // Under a file, a system answers "not a directory" rather than
            // "not found"; the walk reaches the file itself next.
            Err(error)
                if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error),
        }
    }
    match existing {
        Some((_, metadata)) if metadata.is_dir() && path.exists() => Ok(()),
        Some((ancestor, metadata)) if !metadata.is_dir() => Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            if ancestor == path {
                format!("{} is a file", ancestor.display())
            } else {
                format!("{} is a file, so {} cannot be a directory", ancestor.display(), path.display())
            },
        )),
        Some(_) => std::fs::create_dir_all(path),
        None => {
            // The drive's letter as a person writes it, whether the path
            // spells it `Q:` or `\\?\Q:`.
            let drive = match path.components().next() {
                Some(std::path::Component::Prefix(prefix)) => match prefix.kind() {
                    std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) => {
                        Some(format!("{}:", char::from(letter).to_ascii_uppercase()))
                    }
                    _ => None,
                },
                _ => None,
            };
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                match drive {
                    Some(drive) => format!("drive {drive} does not exist"),
                    None => format!("{} does not exist and has no existing parent", path.display()),
                },
            ))
        }
    }
}

async fn canonical_destination(path: &Path) -> io::Result<PathBuf> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    loop {
        match fs::canonicalize(ancestor).await {
            Ok(mut base) => {
                for part in suffix.into_iter().rev() {
                    base.push(part);
                }
                return Ok(base);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                suffix.push(ancestor.file_name().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid destination")
                })?);
                ancestor = ancestor.parent().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid destination")
                })?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn copy_entry<'a>(
    source: &'a Path,
    destination: &'a Path,
    cancel: &'a CancellationToken,
) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async move {
        check_cancelled(cancel)?;
        let metadata = fs::symlink_metadata(source).await?;
        if metadata.is_symlink() {
            return symlink(&fs::read_link(source).await?, destination).await;
        }
        if metadata.is_file() {
            // Out of open files, the copy waits for one (`crates/command-sdk/src/descriptors.rs`).
            jush_command_sdk::descriptors::retry(cancel, || fs::copy(source, destination)).await?;
            return Ok(());
        }
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot copy a special file",
            ));
        }
        fs::create_dir_all(destination).await?;
        let mut entries = read_dir(source, cancel).await?;
        while let Some(entry) = entries.next_entry().await? {
            copy_entry(&entry.path(), &destination.join(entry.file_name()), cancel).await?;
        }
        fs::set_permissions(destination, metadata.permissions()).await?;
        Ok(())
    })
}

/// When the file was last modified, in milliseconds from the Unix epoch.
fn modified(metadata: &std::fs::Metadata) -> io::Result<Timestamp> {
    let milliseconds = match metadata.modified()?.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).map_err(io::Error::other)?,
        Err(error) => -i64::try_from(error.duration().as_millis()).map_err(io::Error::other)?,
    };
    Ok(Timestamp(milliseconds))
}

pub(crate) fn stat(metadata: std::fs::Metadata) -> io::Result<wire::FileStat> {
    let mut result = wire::FileStat {
        is_file: metadata.is_file(),
        is_directory: metadata.is_dir(),
        is_symbolic_link: metadata.is_symlink(),
        mode: 0,
        size: metadata.len(),
        mtime: modified(&metadata)?,
        uid: None,
        gid: None,
        ino: None,
        dev: None,
        nlink: None,
        is_character_device: None,
        is_fifo: None,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        result.mode = metadata.mode();
        result.uid = Some(metadata.uid());
        result.gid = Some(metadata.gid());
        result.ino = Some(metadata.ino());
        result.dev = Some(metadata.dev());
        result.nlink = Some(metadata.nlink());
        result.is_character_device = Some(metadata.file_type().is_char_device());
        result.is_fifo = Some(metadata.file_type().is_fifo());
    }
    #[cfg(windows)]
    {
        let kind = if metadata.is_dir() {
            0o040000
        } else if metadata.is_symlink() {
            0o120000
        } else {
            0o100000
        };
        let permissions = if metadata.permissions().readonly() {
            0o444
        } else {
            0o666
        };
        result.mode = kind | permissions | if metadata.is_dir() { 0o111 } else { 0 };
    }
    Ok(result)
}

fn file_time(timestamp: Timestamp) -> filetime::FileTime {
    filetime::FileTime::from_unix_time(
        timestamp.0.div_euclid(1000),
        (timestamp.0.rem_euclid(1000) * 1_000_000) as u32,
    )
}

pub(crate) fn check_cancelled(cancel: &CancellationToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "filesystem request cancelled",
        ))
    } else {
        Ok(())
    }
}

pub fn error_code(error: &io::Error) -> Option<&'static str> {
    use io::ErrorKind::*;
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return Some("ELOOP");
    }
    Some(match error.kind() {
        NotFound => "ENOENT",
        PermissionDenied => "EACCES",
        AlreadyExists => "EEXIST",
        NotADirectory => "ENOTDIR",
        IsADirectory => "EISDIR",
        DirectoryNotEmpty => "ENOTEMPTY",
        InvalidInput | InvalidData => "EINVAL",
        CrossesDevices => "EXDEV",
        Interrupted => "EINTR",
        ReadOnlyFilesystem => "EROFS",
        StorageFull => "ENOSPC",
        TooManyLinks => "EMLINK",
        BrokenPipe => "EPIPE",
        _ => return None,
    })
}

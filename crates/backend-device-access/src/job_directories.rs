//! The directories a plugin's command names on the device its job runs on, such
//! as a skill the agent saves or takes a copy of.
//!
//! - A read lists the directory one level at a time, a level with one request.
//!   It then has the device hash each file, and stores as the user's blobs only
//!   what they lack.
//! - A write makes a new directory that its user can change, unlike a plugin's
//!   own directories (`crates/backend-device-access/src/plugin_files.rs`), and
//!   never touches one that is there.
//!
//! A directory with a symbolic link is refused: what the link leads to may be
//! outside the directory, or on this device alone.

use bytes::Bytes;
use jush_backend_blobs::blobs::{FetchError, UserBlobs};
use jush_device_interface::{Device as _, DeviceError, FileKind};
use jush_device_paths::DevicePaths;
use jush_plugin_interface::{DirectoryFile, JobDirectory};
use jush_runner_client::{Look, LookAt, RemoteDevice};
use jush_runner_protocol::wire::FileHash;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::{StreamExt as _, TryStreamExt as _};
use tokio_util::sync::CancellationToken;

use crate::DeviceShard;
use crate::access::DeviceAccessError;
use crate::attachment_commands::stream_pipe_into;
use crate::plugin_files::{Written, write_directory};

/// How many files are hashed and stored at once: more only queue on the
/// device's one connection.
const FILES_AT_ONCE: usize = 8;

/// The files a command named to publish, each with its size in bytes.
pub struct NamedFiles {
    pub files: Vec<(DirectoryFile, u64)>,
    /// The paths left out.
    pub left_out: Vec<String>,
    /// Whether the command named a file, the only one of `files`.
    pub single: bool,
}

/// Why a command's directory was not read or written.
#[derive(Debug, thiserror::Error)]
pub enum JobDirectoryError {
    #[error(transparent)]
    Access(#[from] DeviceAccessError),
    /// What is wrong with the directory, or the device's own words.
    #[error("{0}")]
    Directory(String),
}

impl From<DeviceError> for JobDirectoryError {
    fn from(error: DeviceError) -> Self {
        Self::Directory(error.message)
    }
}

impl dyn DeviceShard + '_ {
    /// Reads the directory `path`, against `directory`, on the conversation's
    /// device `device`, without the files and directories named in `except`.
    pub async fn read_job_directory(
        &self,
        id: &ConversationId,
        device: &DeviceId,
        directory: &str,
        path: &str,
        except: &[String],
        cancel: &CancellationToken,
    ) -> Result<JobDirectory, JobDirectoryError> {
        let blobs = self.blobs();
        let read = self.with_device(id, Some(device), cancel, async |admitted| {
            let root = admitted.device.identity().paths.resolve(directory, path);
            read(&admitted.device, &blobs, &root, except).await
        });
        until_stopped(cancel, read).await??
    }

    /// Reads the file or the directory `path`, against `directory`, on the
    /// conversation's device `device`, without what `except` names in it. A
    /// file named by itself is read whatever its name.
    pub async fn read_named_files(
        &self,
        id: &ConversationId,
        device: &DeviceId,
        directory: &str,
        path: &str,
        except: &[String],
        cancel: &CancellationToken,
    ) -> Result<NamedFiles, JobDirectoryError> {
        let blobs = self.blobs();
        let read = self.with_device(id, Some(device), cancel, async |admitted| {
            let device = &admitted.device;
            let root = device.identity().paths.resolve(directory, path);
            let look = LookAt { path: root.clone(), limit: 0 };
            if let Some(Look::File { .. }) = device.look(&[look]).await?.0.into_iter().next() {
                let name = root.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
                let parent = root[..root.len() - name.len()].to_owned();
                let files = read_files(device, &blobs, &parent, vec![name]).await?;
                return Ok(NamedFiles { files, left_out: Vec::new(), single: true });
            }
            let (found, left_out) = list(device, &root, except).await?;
            let files = read_files(device, &blobs, &root, found).await?;
            Ok(NamedFiles { files, left_out, single: false })
        });
        until_stopped(cancel, read).await??
    }

    /// Writes `files` as the new directory `path`, a name in `directory`, on
    /// the conversation's device `device`, and answers its full path.
    pub async fn write_job_directory(
        &self,
        id: &ConversationId,
        device: &DeviceId,
        directory: &str,
        name: &str,
        files: &[DirectoryFile],
        cancel: &CancellationToken,
    ) -> Result<String, JobDirectoryError> {
        let blobs = self.blobs();
        let written = self.with_device(id, Some(device), cancel, async |admitted| {
            let paths = admitted.device.identity().paths;
            let root = paths.resolve(directory, name);
            // The runner keeps a directory that is there without a word, and
            // removes the one it first writes to, `.<name>.partial` beside it,
            // which here may be the user's.
            let partial = paths.resolve(directory, &format!(".{name}.partial"));
            for path in [&root, &partial] {
                let look = LookAt { path: path.clone(), limit: 0 };
                match admitted.device.look(&[look]).await?.0.into_iter().next() {
                    Some(Look::Missing) => {}
                    Some(Look::Unreadable(error)) => return Err(error.into()),
                    _ => return Err(JobDirectoryError::Directory(format!("{path} exists already"))),
                }
            }
            write_directory(&admitted.device, &blobs, &root, files, Written::Copy).await?;
            Ok(root)
        });
        until_stopped(cancel, written).await??
    }
}

/// `work`, dropped once the command that asked for it is stopped.
async fn until_stopped<T>(cancel: &CancellationToken, work: impl Future<Output = T>) -> Result<T, JobDirectoryError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(JobDirectoryError::Directory("the command was stopped".to_owned())),
        done = work => Ok(done),
    }
}

async fn read(
    device: &RemoteDevice,
    blobs: &UserBlobs,
    root: &str,
    except: &[String],
) -> Result<JobDirectory, JobDirectoryError> {
    let (found, left_out) = list(device, root, except).await?;
    let read = read_files(device, blobs, root, found).await?;
    Ok(JobDirectory {
        size: read.iter().map(|(_, size)| size).sum(),
        files: read.into_iter().map(|(file, _)| file).collect(),
        left_out,
        keeps_executable: device.identity().paths != DevicePaths::Windows,
    })
}

/// Hashes the files `found` below `root`, and stores those the user's blobs
/// lack: each file by its path, with its size.
async fn read_files(
    device: &RemoteDevice,
    blobs: &UserBlobs,
    root: &str,
    mut found: Vec<String>,
) -> Result<Vec<(DirectoryFile, u64)>, JobDirectoryError> {
    let paths = device.identity().paths;
    found.sort();
    futures_util::stream::iter(found)
        .map(|path| async move {
            let full = paths.join(root, &path);
            let mode = device.fs().stat(&full).await?.mode;
            let (blob, size) = match device.hash_file(&full, u64::MAX).await? {
                FileHash::Hashed { sha256, size, .. } => (sha256, size),
                FileHash::TooLarge { size } => return Err(JobDirectoryError::Directory(format!("{path} is {size} bytes"))),
            };
            let unread = |error: String| JobDirectoryError::Directory(format!("{path} could not be stored: {error}"));
            if size == 0 {
                blobs.put(Bytes::new()).await.map_err(|error| unread(error.to_string()))?;
            } else {
                blobs
                    .fetch_once_stream(&blob, Some(size), async |upload| {
                        stream_pipe_into(device, root, &full, upload, None).await
                    })
                    .await
                    .map_err(|error| match error {
                        FetchError::Changed => JobDirectoryError::Directory(format!("{path} changed while it was read")),
                        error => unread(error.to_string()),
                    })?;
            }
            Ok((DirectoryFile { path, executable: mode & 0o111 != 0, blob }, size))
        })
        .buffered(FILES_AT_ONCE)
        .try_collect()
        .await
}

/// The files below `root` and the paths left out, each relative to it with `/`
/// between its parts.
async fn list(device: &RemoteDevice, root: &str, except: &[String]) -> Result<(Vec<String>, Vec<String>), JobDirectoryError> {
    let paths = device.identity().paths;
    let refused = |path: &str, why: &str| {
        let path = if path.is_empty() { root } else { path };
        Err(JobDirectoryError::Directory(format!("{path} {why}")))
    };
    let (mut files, mut left_out) = (Vec::new(), Vec::new());
    let mut level = vec![String::new()];
    while !level.is_empty() {
        let looks: Vec<LookAt> = level
            .iter()
            .map(|path| LookAt {
                path: if path.is_empty() { root.to_owned() } else { paths.join(root, path) },
                limit: 0,
            })
            .collect();
        let (looked, _) = device.look(&looks).await?;
        let mut below = Vec::new();
        for (directory, look) in level.iter().zip(looked) {
            let entries = match look {
                Look::Directory(entries) => entries,
                Look::Missing => return refused(directory, "does not exist"),
                Look::File { .. } | Look::Other => return refused(directory, "is not a directory"),
                Look::Unreadable(error) => return Err(error.into()),
            };
            for entry in entries {
                let path = if directory.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{directory}/{}", entry.name)
                };
                // A device may read `.ENV` as `.env`, as Windows and macOS do.
                if except.iter().any(|except| except.eq_ignore_ascii_case(&entry.name)) {
                    left_out.push(path);
                    continue;
                }
                match entry.kind {
                    FileKind::File => files.push(path),
                    FileKind::Directory => below.push(path),
                    FileKind::Symlink => return refused(&path, "is a symbolic link; put the file itself there"),
                    FileKind::CharacterDevice | FileKind::Fifo | FileKind::Other => {
                        return refused(&path, "is neither a file nor a directory");
                    }
                }
            }
        }
        level = below;
    }
    left_out.sort();
    Ok((files, left_out))
}

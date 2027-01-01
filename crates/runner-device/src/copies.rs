//! Immutable attachment reads from mutable files. The pass that identifies
//! an upload also identifies its blocks. A later seek checks the *bytes it
//! returns*, not the path, a time stamp, or a file checked and reopened.
//! A changed block fails the window before any of it leaves the device.
//!
//! The index holds neither paths nor file contents. A miss costs another
//! pass over the file, never a weaker check. Small files need no index.

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::Path,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use bytes::Bytes;
use jush_command_protocol::sniff_media_type;
use jush_runner_protocol::{
    direct::{BlobCopy, BlobOpened, BlobRead, READ_BLOCK_BYTES as BLOCK, ReadCheck, ReadProof},
    wire::UPLOAD_CHUNK_BYTES,
};
use jush_shared_previews::{recordings, thumbnails::{self, Preview}};
use jush_shared_types::{BlobRef, preview::BlobPreview};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{files::open_range, fs::check_cancelled};

type DigestBytes = [u8; 32];
const INDEX_BYTES: usize = UPLOAD_CHUNK_BYTES as usize;
const MAX_BLOCKS: usize = INDEX_BYTES / size_of::<DigestBytes>();
/// Remember the type from the pass that hashed the first block. A later
/// window can't tell a picture from a movie by its bytes or file name.
#[derive(Clone)]
pub(crate) struct Blocks {
    hashes: Arc<[DigestBytes]>,
    image: bool,
}

#[derive(Default)]
struct Index {
    entries: VecDeque<(BlobRef, Blocks)>,
    blocks: usize,
}

static INDEX: LazyLock<Mutex<Index>> = LazyLock::new(Default::default);
static PERMITS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(jush_shared_previews::permits())));

impl Index {
    fn get(&mut self, blob: &BlobRef) -> Option<Blocks> {
        let i = self.entries.iter().position(|(key, _)| key == blob)?;
        let entry = self.entries.remove(i)?;
        let blocks = entry.1.clone();
        self.entries.push_back(entry);
        Some(blocks)
    }

    fn keep(&mut self, blob: &BlobRef, blocks: Blocks) {
        if self.get(blob).is_some() {
            return;
        }
        while self.blocks + blocks.hashes.len() > MAX_BLOCKS {
            let Some((_, gone)) = self.entries.pop_front() else { return };
            self.blocks -= gone.hashes.len();
        }
        self.blocks += blocks.hashes.len();
        self.entries.push_back((blob.clone(), blocks));
    }
}

/// Identify a regular file in the upload's existing pass. Even a file
/// whose index wouldn't fit can still be uploaded and served by the store.
pub(crate) fn identify(
    file: &mut File, size: u64, cancel: &CancellationToken,
) -> io::Result<(BlobRef, Option<Blocks>)> {
    scan(file, size, cancel, None)
}

/// Start at the interval's first byte, not the beginning of the file.
/// The block cut by a move contributes its prefix to the receipt and its
/// full contents to the index. Both must come from the very same read.
fn scan(
    file: &mut File, size: u64, cancel: &CancellationToken, prefix: Option<(u64, &BlobRef)>,
) -> io::Result<(BlobRef, Option<Blocks>)> {
    let mut whole = Sha256::new();
    let mut receipt = Sha256::new();
    let mut index = (size > UPLOAD_CHUNK_BYTES && size.div_ceil(BLOCK) <= MAX_BLOCKS as u64).then(Vec::new);
    let mut buffer = vec![0; size.min(BLOCK) as usize];
    let mut at = 0;
    let mut image = false;
    while at < size {
        check_cancelled(cancel)?;
        let bytes = &mut buffer[..(size - at).min(BLOCK) as usize];
        file.read_exact(bytes)?;
        whole.update(&*bytes);
        let block = index.as_mut().map(|blocks| {
            if at == 0 {
                image = sniff_media_type(bytes).is_some_and(|kind| kind.starts_with("image/"));
            }
            let hash = DigestBytes::from(Sha256::digest(&*bytes));
            blocks.push(hash);
            hash
        });
        if let Some((len, _)) = prefix && at < len {
            let take = (len - at).min(bytes.len() as u64) as usize;
            let hash = block.filter(|_| take == bytes.len()).unwrap_or_else(|| Sha256::digest(&bytes[..take]).into());
            receipt.update(hash);
        }
        at += bytes.len() as u64;
    }
    if let Some((_, expected)) = prefix && format!("{:x}", receipt.finalize()) != expected.as_str() {
        return Err(unavailable());
    }
    let blob = BlobRef::try_from(format!("{:x}", whole.finalize())).map_err(io::Error::other)?;
    let blocks = index.map(|index| {
        let blocks = Blocks { hashes: index.into(), image };
        INDEX.lock().unwrap_or_else(PoisonError::into_inner).keep(&blob, blocks.clone());
        blocks
    });
    Ok((blob, blocks))
}

/// A move has no stored attachment. Pin just the original range, then
/// use the same checked windows and memory budget as a stored snapshot.
pub(crate) async fn resume(
    mut file: File, size: u64, at: u64, length: u64, proof: ReadProof, session: u64, cancel: CancellationToken,
) -> io::Result<(BlobRef, BlobRef, Bytes)> {
    let start = proof.start;
    let end = proof.end;
    if start > at || at >= end || end > size || length > end - at || length == 0
        || length > UPLOAD_CHUNK_BYTES || (end - start).div_ceil(BLOCK) > MAX_BLOCKS as u64 {
        return Err(unavailable());
    }
    let permit = tokio::select! {
        () = cancel.cancelled() => return Err(unavailable()),
        held = PERMITS.clone().acquire_owned() => Arc::new(held.map_err(io::Error::other)?),
    };
    tokio::task::spawn_blocking(move || {
        check_cancelled(&cancel)?;
        let size = end - start;
        file.seek(SeekFrom::Start(start))?;
        let digest = match proof.check {
            ReadCheck::Prefix { hash } => {
                let (digest, _) = scan(&mut file, size, &cancel, Some((at - start, &hash)))?;
                file.seek(SeekFrom::Start(start))?;
                digest
            }
            ReadCheck::Interval { hash } => hash,
        };
        let mut reader = CopyReader::at(file, start, size, &digest, cancel)?;
        let bytes = reader.part(at - start, length)?;
        if crate::marks::stamp(&reader.file, session)? != proof.stamp {
            return Err(unavailable());
        }
        Ok((digest, BlobRef::of(&bytes), Bytes::from_owner(Delivery { bytes, _permit: permit })))
    }).await.map_err(io::Error::other)?
}

fn unavailable() -> io::Error {
    io::Error::other("The device has no matching copy")
}

/// Small sources stay whole. A larger source holds only the hashes that
/// came from the same read as the expected digest.
struct CopyReader {
    file: File,
    start: u64,
    size: u64,
    cancel: CancellationToken,
    content: Content,
}

enum Content {
    Whole(Bytes),
    Indexed(Blocks),
}

impl CopyReader {
    fn at(mut file: File, start: u64, size: u64, digest: &BlobRef, cancel: CancellationToken) -> io::Result<Self> {
        check_cancelled(&cancel)?;
        let content = if size <= UPLOAD_CHUNK_BYTES {
            let mut bytes = vec![0; size as usize];
            file.read_exact(&mut bytes)?;
            if &BlobRef::of(&bytes) != digest {
                return Err(unavailable());
            }
            Content::Whole(Bytes::from(bytes))
        } else {
            let known = INDEX.lock().unwrap_or_else(PoisonError::into_inner).get(digest);
            let blocks = match known {
                Some(blocks) => blocks,
                None => {
                    let (actual, blocks) = identify(&mut file, size, &cancel)?;
                    if &actual != digest {
                        return Err(unavailable());
                    }
                    blocks.ok_or_else(unavailable)?
                }
            };
            Content::Indexed(blocks)
        };
        Ok(Self { file, start, size, cancel, content })
    }

    fn part(&mut self, offset: u64, length: u64) -> io::Result<Bytes> {
        let end = offset.checked_add(length).filter(|end| *end <= self.size).ok_or_else(unavailable)?;
        if length == 0 || length > UPLOAD_CHUNK_BYTES {
            return Err(unavailable());
        }
        let blocks = match &self.content {
            Content::Whole(bytes) => return Ok(bytes.slice(offset as usize..end as usize)),
            Content::Indexed(blocks) => blocks,
        };
        let start = offset / BLOCK * BLOCK;
        let through = (end.div_ceil(BLOCK) * BLOCK).min(self.size);
        self.file.seek(SeekFrom::Start(self.start + start))?;
        let mut data = vec![0; (through - start) as usize];
        for (i, bytes) in data.chunks_mut(BLOCK as usize).enumerate() {
            check_cancelled(&self.cancel)?;
            self.file.read_exact(bytes)?;
            let expected = blocks.hashes.get((start / BLOCK) as usize + i).ok_or_else(unavailable)?;
            if DigestBytes::from(Sha256::digest(&*bytes)) != *expected {
                return Err(unavailable());
            }
        }
        Ok(Bytes::from(data).slice((offset - start) as usize..(end - start) as usize))
    }

    fn prepare(mut self, read: BlobRead) -> io::Result<Prepared> {
        let preset = match read {
            BlobRead::Original { offset, length } => return Ok(Prepared::Ready(self.part(offset, length)?.into())),
            BlobRead::Preview { preset } => preset,
        };
        let first = self.part(0, self.size.min(UPLOAD_CHUNK_BYTES))?;
        let kind = sniff_media_type(&first).unwrap_or_default();
        if jush_shared_previews::recording(kind, preset) {
            return Ok(Prepared::Recording { source: self, first, preset });
        }
        if self.size > thumbnails::MAX_SOURCE_BYTES {
            return Err(unavailable());
        }
        let source = if self.size == first.len() as u64 {
            first
        } else {
            let mut data = Vec::with_capacity(self.size as usize);
            data.extend_from_slice(&first);
            while (data.len() as u64) < self.size {
                data.extend_from_slice(&self.next(data.len() as u64)?);
            }
            Bytes::from(data)
        };
        match thumbnails::generate(&source, preset) {
            Some(thumbnails::Picture::Still(preview)) => Ok(Prepared::Ready(preview)),
            _ => Err(unavailable()),
        }
    }

    fn next(&mut self, at: u64) -> io::Result<Bytes> {
        self.part(at, (self.size - at).min(UPLOAD_CHUNK_BYTES))
    }

    fn stage(mut self, first: Bytes) -> io::Result<File> {
        // A frame can span the opening window. A zero-filled hole is valid
        // pixel data to a decoder, not a failure it can report.
        let mut staged = recordings::temporary(self.size)?;
        staged.write_all(&first)?;
        let mut at = first.len() as u64;
        while at < self.size {
            let part = self.next(at)?;
            staged.write_all(&part)?;
            at += part.len() as u64;
        }
        staged.rewind()?;
        Ok(staged)
    }
}

enum Prepared {
    Ready(Preview),
    Recording { source: CopyReader, first: Bytes, preset: BlobPreview },
}

/// A channel's queue may still hold slices after its producer finishes.
/// The last slice, not the producer, releases the allocation's permit.
struct Delivery {
    bytes: Bytes,
    _permit: Arc<OwnedSemaphorePermit>,
}

impl AsRef<[u8]> for Delivery {
    fn as_ref(&self) -> &[u8] { &self.bytes }
}

/// Finish checking a window before the channel acknowledges it. A failed
/// check can still fall back to storage without exposing a partial answer.
pub async fn read(copy: BlobCopy, cancel: CancellationToken) -> io::Result<(BlobOpened, Bytes, bool)> {
    let permit = Arc::new(PERMITS.clone().acquire_owned().await.map_err(io::Error::other)?);
    let path = Path::new(&copy.path);
    let size = copy.size;
    if !path.is_absolute() || size == 0 || size.div_ceil(BLOCK) > MAX_BLOCKS as u64 {
        return Err(unavailable());
    }
    // Don't wait for a writer on a named pipe that replaced the file.
    if !tokio::fs::metadata(path).await?.is_file() {
        return Err(unavailable());
    }
    let (file, actual, _) = open_range(Ok(path.to_owned()), 0, None, &cancel).await?;
    if actual != size {
        return Err(unavailable());
    }
    let file = file.into_std().await;
    let working = permit.clone();
    let (prepared, large_picture) = tokio::task::spawn_blocking(move || {
        let _working = working;
        let reader = CopyReader::at(file, 0, size, &copy.blob, cancel)?;
        let large_picture = matches!(copy.read, BlobRead::Original { .. })
            && matches!(&reader.content, Content::Indexed(blocks) if blocks.image);
        reader.prepare(copy.read).map(|prepared| (prepared, large_picture))
    }).await.map_err(io::Error::other)??;
    let preview = match prepared {
        Prepared::Ready(preview) => preview,
        Prepared::Recording { source, first, preset } => {
            let program = recordings::decoder().await.ok_or_else(unavailable)?;
            let working = permit.clone();
            let staged = tokio::task::spawn_blocking(move || {
                let _working = working;
                source.stage(first)
            }).await.map_err(io::Error::other)??;
            recordings::generate(program, staged, preset, permit.clone()).await?.ok_or_else(unavailable)?
        }
    };
    let opened = BlobOpened { length: preview.bytes.len() as u64, source_size: preview.source_size, delivery: None };
    Ok((opened, Bytes::from_owner(Delivery { bytes: preview.bytes, _permit: permit }), large_picture))
}

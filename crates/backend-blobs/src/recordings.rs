//! A recording's first picture or waveform, made once by FFmpeg.
//!
//! The only input it can open is its inherited descriptor. Neither a URL, a
//! file name, a filter nor a format comes from the request. A local movie is
//! seekable in place. On an object store the beginning holds the first frame
//! but the index may follow the last; leave the middle of a long movie sparse.

use std::{fs::File, io};

use futures_util::TryStreamExt as _;
use jush_shared_previews::{recordings, thumbnails::Preview};
use jush_web_api_protocol::attachments::{BlobPreview, UPLOAD_CHUNK_BYTES};
use object_store::{GetOptions, GetResult, GetResultPayload, ObjectStore, ObjectStoreExt as _, path::Path};
use tokio::io::{AsyncSeekExt as _, AsyncWriteExt as _};

use crate::ObjectError;

/// A seekable copy of an audio recording, or just the ends of a movie. A
/// pipe cannot read back from the index at the end of an M4A, for example.
async fn stage(
    store: &dyn ObjectStore,
    path: &Path,
    source: GetResult,
    preview: BlobPreview,
) -> Result<File, ObjectError> {
    let size = source.meta.size;
    let mut at = source.range.end;
    let needed = if cfg!(unix) && preview != BlobPreview::Waveform { size.min(2 * UPLOAD_CHUNK_BYTES) } else { size };
    let file = tokio::task::spawn_blocking(move || recordings::temporary(needed))
        .await.map_err(|error| staging(io::Error::other(error)))?.map_err(staging)?;
    let mut file = tokio::fs::File::from_std(file);
    let mut chunks = source.into_stream();
    while let Some(chunk) = chunks.try_next().await? {
        file.write_all(&chunk).await.map_err(staging)?;
    }
    if preview != BlobPreview::Waveform && size.saturating_sub(at) > UPLOAD_CHUNK_BYTES {
        at = size - UPLOAD_CHUNK_BYTES;
        file.seek(io::SeekFrom::Start(at)).await.map_err(staging)?;
    }
    while at < size {
        let end = (at + UPLOAD_CHUNK_BYTES).min(size);
        let bytes = store.get_range(path, at..end).await?;
        file.write_all(&bytes).await.map_err(staging)?;
        at = end;
    }
    file.rewind().await.map_err(staging)?;
    Ok(file.into_std().await)
}

pub(super) async fn generate(
    store: &dyn ObjectStore,
    path: &Path,
    preview: BlobPreview,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<Option<Preview>, ObjectError> {
    let Some(program) = recordings::decoder().await else {
        return Ok(None);
    };
    let options = GetOptions::new().with_range(Some(0..UPLOAD_CHUNK_BYTES));
    let source = store.get_opts(path, options).await?;
    let file = match source.payload {
        GetResultPayload::File(file, _) => file,
        GetResultPayload::Stream(_) => stage(store, path, source, preview).await?,
    };
    recordings::generate(program, file, preview, std::sync::Arc::new(permit)).await.map_err(staging)
}

fn staging(error: io::Error) -> ObjectError {
    object_store::Error::Generic { store: "preview input", source: error.into() }.into()
}

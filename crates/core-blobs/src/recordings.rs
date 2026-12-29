//! A recording's first picture or waveform, made once by the server's FFmpeg.
//!
//! The only input it can open is its inherited descriptor. Neither a URL, a
//! file name, a filter nor a format comes from the request. A local movie is
//! seekable in place. On an object store the beginning holds the first frame
//! but the index may follow the last; leave the middle of a long movie sparse.

use std::{fs::File, io, process::Stdio, time::Duration};

use bytes::Bytes;
use futures_util::TryStreamExt as _;
use jush_web_api_protocol::attachments::{AudioWaveform, BlobPreview, UPLOAD_CHUNK_BYTES, WAVEFORM_BARS};
use object_store::{GetOptions, GetResult, GetResultPayload, ObjectStore, ObjectStoreExt as _, path::Path};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};
use tokio::process::{ChildStdout, Command};

use crate::{ObjectError, thumbnails::{self, Preview}};

/// A long or malformed recording must not hold a shared decode permit
/// indefinitely. Playback is still available when there is no preview.
const DECODE_TIME: Duration = Duration::from_secs(30);
/// Stereo at 24 kHz retains the energy of speech without transferring or
/// holding a full-rate recording between processes.
const RATE: usize = 24_000;
const CHANNELS: usize = 2;
/// One RGBA frame fits in 128 MiB, including an 8K picture. The frame and
/// an equally large destination fit the image decoder's 256 MiB budget.
const FRAME_BYTES: u64 = 128 * 1024 * 1024;

/// Check the input protocol before transferring a recording. Setup can add
/// the decoder to a running server; only remember a successful probe.
async fn decoder() -> Option<&'static std::path::PathBuf> {
    static DECODER: tokio::sync::OnceCell<std::path::PathBuf> = tokio::sync::OnceCell::const_new();
    DECODER.get_or_try_init(|| async {
        let path = which::which("ffmpeg").map_err(io::Error::other)?;
        let mut probe = Command::new(&path);
        probe.env_clear().kill_on_drop(true).stdin(Stdio::null()).args(["-hide_banner", "-protocols"]);
        let output = tokio::time::timeout(DECODE_TIME, probe.output()).await??;
        if !output.status.success() || !String::from_utf8_lossy(&output.stdout).lines()
            .take_while(|line| !line.starts_with("Output:"))
            .any(|line| line.trim() == "fd") {
            return Err(io::Error::other("FFmpeg has no fd input protocol"));
        }
        Ok(path)
    }).await.ok()
}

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
    let file = tempfile::tempfile().map_err(staging)?;
    // Even if every permit starts a new recording at once, leave at least
    // half the free space on the server's temporary volume for other work.
    #[cfg(unix)]
    {
        let disk = rustix::fs::fstatvfs(&file).map_err(|error| staging(error.into()))?;
        let free = (disk.f_bavail as u64).saturating_mul(disk.f_frsize as u64);
        let needed = if preview == BlobPreview::Waveform { size } else { size.min(2 * UPLOAD_CHUNK_BYTES) };
        if needed > free / (2 * thumbnails::MAX_DECODERS as u64) {
            return Err(staging(io::Error::other("not enough temporary space for a preview")));
        }
    }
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
) -> Result<Option<Preview>, ObjectError> {
    let Some(program) = decoder().await else {
        return Ok(None);
    };
    let options = GetOptions::new().with_range(Some(0..UPLOAD_CHUNK_BYTES));
    let source = store.get_opts(path, options).await?;
    let file = match source.payload {
        GetResultPayload::File(file, _) => file,
        GetResultPayload::Stream(_) => stage(store, path, source, preview).await?,
    };
    // Storage has its own deadlines. A slow store is never a missing decoder.
    match tokio::time::timeout(DECODE_TIME, decode(program, file, preview)).await {
        Ok(Ok(bytes)) if preview == BlobPreview::Waveform => Ok(Some(bytes.into())),
        Ok(Ok(bytes)) => Ok(tokio::task::spawn_blocking(move || thumbnails::poster(&bytes, preview)).await?),
        Ok(Err(error)) => {
            tracing::info!(event = "blobs.preview_unavailable", ?preview, %error, "the browser will preview this recording");
            Ok(None)
        }
        Err(_) => {
            tracing::warn!(event = "blobs.preview_timed_out", ?preview, "stopped a slow media decode");
            Err(staging(io::Error::new(io::ErrorKind::TimedOut, "media decode timed out")))
        }
    }
}

fn staging(error: io::Error) -> ObjectError {
    object_store::Error::Generic { store: "preview input", source: error.into() }.into()
}

async fn decode(program: &std::path::Path, file: File, preview: BlobPreview) -> io::Result<Bytes> {
    let mut command = Command::new(program);
    command.env_clear().kill_on_drop(true)
        .stdin(Stdio::from(file)).stdout(Stdio::piped()).stderr(Stdio::null())
        // One worker per permit. Bound each allocation and the size of any
        // decoded frame, even if the file claims a much larger picture.
        .args(["-nostdin", "-v", "error", "-threads", "1", "-filter_threads", "1",
            "-protocol_whitelist", "fd", "-format_whitelist",
            "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mp3,aac,flac,wav,ogg,aiff",
            "-max_alloc", &FRAME_BYTES.to_string(), "-max_pixels", &(FRAME_BYTES / 4).to_string(), "-i", "fd:",
            "-sn", "-dn", "-threads", "1"]);
    if preview.max_side().is_some() {
        command.args(["-map", "0:v:0", "-an", "-frames:v", "1", "-pix_fmt", "rgba", "-c:v", "pam", "-f", "image2pipe"]);
    } else {
        command.args(["-map", "0:a:0", "-vn", "-ac", &CHANNELS.to_string(), "-ar", &RATE.to_string(), "-f", "s16le"]);
    }
    let mut child = command.arg("pipe:1").spawn()?;
    let stdout = child.stdout.take().expect("FFmpeg has piped output");
    let bytes = if preview == BlobPreview::Waveform {
        Bytes::from(serde_json::to_vec(&waveform(stdout).await?)?)
    } else {
        // One frame at the decoder's pixel limit plus its PAM header.
        let limit = FRAME_BYTES + 4096;
        let mut data = Vec::new();
        stdout.take(limit).read_to_end(&mut data).await?;
        if data.len() as u64 >= limit {
            return Err(io::Error::other("frame too large"));
        }
        Bytes::from(data)
    };
    if !child.wait().await?.success() {
        return Err(io::Error::other("FFmpeg did not finish decoding"));
    }
    Ok(bytes)
}

/// Energy in equal spans without knowing the duration in advance. Keep at
/// least 16 spans per bar while reducing: when full, pair adjacent sums and
/// double the span. Memory stays fixed even for a recording of several hours.
async fn waveform(mut stdout: ChildStdout) -> io::Result<AudioWaveform> {
    let mut sums = [0_u64; WAVEFORM_BARS * 32];
    let mut span = CHANNELS;
    let mut count = 0_usize;
    let mut buffer = [0_u8; 16 * 1024];
    let mut held = 0;
    loop {
        let read = stdout.read(&mut buffer[held..]).await?;
        if read == 0 {
            break;
        }
        let bytes = held + read;
        for pair in buffer[..bytes].chunks_exact(2) {
            if count == span * sums.len() {
                for i in 0..sums.len() / 2 {
                    sums[i] = sums[i * 2] + sums[i * 2 + 1];
                }
                sums[WAVEFORM_BARS * 16..].fill(0);
                span *= 2;
            }
            let sample = i64::from(i16::from_le_bytes([pair[0], pair[1]]));
            sums[count / span] += (sample * sample) as u64;
            count += 1;
        }
        held = bytes % 2;
        buffer[0] = buffer[bytes - 1];
    }
    if count == 0 || held != 0 || !count.is_multiple_of(CHANNELS) {
        return Err(io::Error::other("no complete audio"));
    }
    let mut energy = [0.0_f64; WAVEFORM_BARS];
    for (i, sum) in sums[..count.div_ceil(span)].iter().enumerate() {
        let start = i * span;
        let end = (start + span).min(count);
        let first = start * WAVEFORM_BARS / count;
        let last = (end * WAVEFORM_BARS).div_ceil(count);
        for (bar, value) in energy.iter_mut().enumerate().take(last).skip(first) {
            let left = (start * WAVEFORM_BARS).max(bar * count);
            let right = (end * WAVEFORM_BARS).min((bar + 1) * count);
            *value += *sum as f64 * (right - left) as f64 / (end - start) as f64;
        }
    }
    let peak = energy.iter().copied().fold(1.0, f64::max);
    let levels = energy.map(|value| ((value / peak).sqrt() * 255.0).round() as u8);
    Ok(AudioWaveform { seconds: count as f64 / (RATE * CHANNELS) as f64, levels: levels.into() })
}

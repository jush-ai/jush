//! A decoder sees only a seekable input descriptor. Its caller owns the
//! snapshot and stages any mutable or remote source before decoding.

use std::{fs::File, io, process::Stdio, sync::Arc, time::Duration};

use bytes::Bytes;
use jush_shared_types::preview::{AudioWaveform, BlobPreview, WAVEFORM_BARS};
use tokio::io::AsyncReadExt as _;
use tokio::process::{ChildStdout, Command};

use crate::thumbnails::{self, Preview};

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
pub async fn decoder() -> Option<&'static std::path::PathBuf> {
    static DECODER: tokio::sync::OnceCell<std::path::PathBuf> = tokio::sync::OnceCell::const_new();
    DECODER.get_or_try_init(|| async {
        let path = tokio::task::spawn_blocking(|| which::which("ffmpeg"))
            .await.map_err(io::Error::other)?.map_err(io::Error::other)?;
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

/// The caller accounts for every byte written, including holes on file
/// systems that don't allocate sparse files by default.
pub fn temporary(needed: u64) -> io::Result<File> {
    let directory = std::env::temp_dir();
    let file = tempfile::tempfile_in(&directory)?;
    #[cfg(unix)]
    let free = {
        let disk = rustix::fs::fstatvfs(&file)?;
        (disk.f_bavail as u64).saturating_mul(disk.f_frsize as u64)
    };
    #[cfg(windows)]
    let free = {
        use std::{os::windows::ffi::OsStrExt, ptr};
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let path: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0;
        // SAFETY: the path is terminated, the available byte count is
        // writable, and both optional outputs are null.
        if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, ptr::null_mut(), ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        available
    };
    // Even if every permit starts a recording at once, leave at least
    // half the temporary volume's free space for other work.
    if needed > free / (2 * thumbnails::MAX_DECODERS as u64) {
        return Err(io::Error::other("not enough temporary space for a preview"));
    }
    Ok(file)
}

/// Decode a recording from its first byte under the shared decode deadline.
pub async fn generate(
    program: &std::path::Path, file: File, preview: BlobPreview, permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> io::Result<Option<Preview>> {
    // Storage has its own deadlines. A slow store is never a missing decoder.
    match tokio::time::timeout(DECODE_TIME, decode(program, file, preview)).await {
        Ok(Ok(bytes)) if preview == BlobPreview::Waveform => Ok(Some(bytes.into())),
        Ok(Ok(bytes)) => Ok(tokio::task::spawn_blocking(move || {
            // Dropping a canceled decode doesn't stop a resize in progress.
            let _permit = permit;
            thumbnails::poster(&bytes, preview)
        }).await.map_err(io::Error::other)?),
        Ok(Err(error)) => {
            tracing::info!(event = "blobs.preview_unavailable", ?preview, %error, "the browser will preview this recording");
            Ok(None)
        }
        Err(_) => {
            tracing::warn!(event = "blobs.preview_timed_out", ?preview, "stopped a slow media decode");
            Err(io::Error::new(io::ErrorKind::TimedOut, "media decode timed out"))
        }
    }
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

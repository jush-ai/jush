//! What an audio file holds, read from its header: the one reader of a
//! generated audio file's format and length.
//!
//! `jush audio` checks the file with it, and the usage ledger takes its seconds
//! from it (`crates/backend-database/src/usage.rs`). The file is probed and
//! read packet by packet, never decoded, behind the `audio` feature. The shape
//! of raw PCM, which a vendor may send instead of a file, is read by every
//! crate that hands audio on.

#[cfg(feature = "audio")]
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Cursor, Read, Seek, SeekFrom},
    sync::{LazyLock, Mutex},
};

#[cfg(feature = "audio")]
use symphonia::core::codecs::CodecParameters;
#[cfg(feature = "audio")]
use symphonia::core::codecs::audio::well_known::{CODEC_ID_OPUS, CODEC_ID_VORBIS};
#[cfg(feature = "audio")]
use symphonia::core::errors::Error as SymphoniaError;
#[cfg(feature = "audio")]
use symphonia::core::formats::probe::Hint;
#[cfg(feature = "audio")]
use symphonia::core::formats::well_known::{FORMAT_ID_FLAC, FORMAT_ID_MP3, FORMAT_ID_OGG, FORMAT_ID_WAVE};
#[cfg(feature = "audio")]
use symphonia::core::formats::{FormatOptions, FormatReader, Track};
#[cfg(feature = "audio")]
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
#[cfg(feature = "audio")]
use symphonia::core::meta::MetadataOptions;

/// The formats a vendor answers with that this reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Mp3,
    Wav,
    Flac,
    /// Opus in an Ogg container.
    Opus,
    /// Vorbis in an Ogg container.
    Vorbis,
}

impl AudioFormat {
    /// As a call's line names it, such as `MP3`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Opus => "Opus",
            Self::Vorbis => "Ogg Vorbis",
        }
    }
}

/// What the header says of the audio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioFacts {
    pub format: AudioFormat,
    /// How long it plays, in seconds.
    pub seconds: f64,
}

/// Why bytes are not an audio file this reads.
#[cfg(feature = "audio")]
#[derive(Debug, thiserror::Error)]
pub enum NotAudio {
    #[error("the file is no MP3, WAV, FLAC or Ogg audio: {0}")]
    Unreadable(symphonia::core::errors::Error),
    #[error("the file has no audio track")]
    NoAudio,
    #[error("the file's {0} track is not one this reads")]
    Codec(&'static str),
    #[error("the file does not say how long it plays")]
    NoLength,
}

/// Compression class of an audio media type, shared by fallback duration
/// estimation and unprobed token weighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecClass {
    /// Lossy compressed audio (MP3, M4A, OGG, AAC, WebM, etc.).
    Compressed,
    /// Lossless compressed audio (FLAC).
    Lossless,
    /// Uncompressed PCM audio (WAV, AIFF, L16/PCM).
    Uncompressed,
}

/// Classifies `media_type` by its audio compression class.
pub fn codec_class(media_type: &str) -> CodecClass {
    let essence = media_type.split(';').next().unwrap_or(media_type).trim();
    if essence.eq_ignore_ascii_case("audio/flac") || essence.eq_ignore_ascii_case("audio/x-flac") {
        CodecClass::Lossless
    } else if essence.eq_ignore_ascii_case("audio/wav")
        || essence.eq_ignore_ascii_case("audio/x-wav")
        || essence.eq_ignore_ascii_case("audio/wave")
        || essence.eq_ignore_ascii_case("audio/aiff")
        || essence.eq_ignore_ascii_case("audio/x-aiff")
        || essence.eq_ignore_ascii_case("audio/l16")
        || essence.eq_ignore_ascii_case("audio/pcm")
    {
        CodecClass::Uncompressed
    } else {
        CodecClass::Compressed
    }
}

/// Formats an audio duration for model-facing notices (`"25.0 min"` or `"45 s"`).
pub fn format_duration(seconds: f64) -> String {
    if seconds >= 60.0 {
        format!("{:.1} min", seconds / 60.0)
    } else {
        format!("{:.0} s", seconds.ceil())
    }
}

/// Formats a per-clip duration limit for model-facing notices (`"20 min"` or `"10 s"`).
pub fn format_limit(seconds: u64) -> String {
    if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

/// Conservative duration estimate (in seconds) from encoded byte length and
/// codec compression class when container headers cannot be probed.
pub fn fallback_duration_seconds(media_type: &str, byte_len: usize) -> f64 {
    if byte_len == 0 {
        return 0.0;
    }
    // Lossy speech/music ~64 kbps (8 KB/s), FLAC ~480 kbps (60 KB/s),
    // uncompressed PCM ~24 kHz mono 16-bit (48 KB/s).
    let bytes_per_second = match codec_class(media_type) {
        CodecClass::Lossless => 60_000.0,
        CodecClass::Uncompressed => 48_000.0,
        CodecClass::Compressed => 8_000.0,
    };
    byte_len as f64 / bytes_per_second
}

/// A non-seekable `MediaSource` over `bytes::Bytes`: stops Symphonia's MP3
/// demuxer from guessing VBR duration from only the first 16 frames when no
/// Xing/Info/VBRI header is present, while still reading Xing/Info/VBRI tags
/// in O(1).
#[cfg(feature = "audio")]
struct NonSeekableBytes(Cursor<bytes::Bytes>);

#[cfg(feature = "audio")]
impl Read for NonSeekableBytes {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

#[cfg(feature = "audio")]
impl Seek for NonSeekableBytes {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "non-seekable audio probe"))
    }
}

#[cfg(feature = "audio")]
impl MediaSource for NonSeekableBytes {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// The facts of the audio file `bytes`: a container this reads with an
/// audio track whose length its header states or its packets add up to.
#[cfg(feature = "audio")]
pub fn read(bytes: &bytes::Bytes) -> Result<AudioFacts, NotAudio> {
    let mut reader = open_symphonia("", bytes, false)?;
    let container = reader.format_info().format;
    if container == FORMAT_ID_MP3 {
        // Re-open non-seekable so MP3s without Xing/VBRI count exact frames
        // instead of estimating from the first 16 frames.
        reader = open_symphonia("audio/mpeg", bytes, true)?;
    }
    let track = first_audio_track(reader.as_ref()).ok_or(NotAudio::NoAudio)?;
    let Some(CodecParameters::Audio(codec)) = &track.codec_params else {
        return Err(NotAudio::NoAudio);
    };
    let sample_rate = codec.sample_rate;
    let format = match container {
        FORMAT_ID_MP3 => AudioFormat::Mp3,
        FORMAT_ID_WAVE => AudioFormat::Wav,
        FORMAT_ID_FLAC => AudioFormat::Flac,
        FORMAT_ID_OGG if codec.codec == CODEC_ID_OPUS => AudioFormat::Opus,
        FORMAT_ID_OGG if codec.codec == CODEC_ID_VORBIS => AudioFormat::Vorbis,
        FORMAT_ID_OGG => return Err(NotAudio::Codec("Ogg")),
        _ => return Err(NotAudio::Codec(reader.format_info().short_name)),
    };
    let seconds = reader_duration_seconds(reader.as_mut(), track, sample_rate)?;
    Ok(AudioFacts { format, seconds })
}

#[cfg(feature = "audio")]
fn open_symphonia(
    essence: &str,
    bytes: &bytes::Bytes,
    non_seekable: bool,
) -> Result<Box<dyn FormatReader>, NotAudio> {
    let media: Box<dyn MediaSource> = if non_seekable {
        Box::new(NonSeekableBytes(Cursor::new(bytes.clone())))
    } else {
        Box::new(Cursor::new(bytes.clone()))
    };
    let source = MediaSourceStream::new(media, MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if !essence.is_empty() {
        hint.mime_type(essence);
    }
    symphonia::default::get_probe()
        .probe(&hint, source, FormatOptions::default(), MetadataOptions::default())
        .map_err(NotAudio::Unreadable)
}

#[cfg(feature = "audio")]
fn first_audio_track(reader: &dyn FormatReader) -> Option<Track> {
    reader
        .tracks()
        .iter()
        .find(|track| matches!(track.codec_params, Some(CodecParameters::Audio(_))))
        .cloned()
}

/// Duration in seconds from `track`'s header when stated, else summed across
/// all packets (including chained Ogg links signaled by `ResetRequired`).
#[cfg(feature = "audio")]
fn reader_duration_seconds(
    reader: &mut dyn FormatReader,
    mut track: Track,
    sample_rate: Option<u32>,
) -> Result<f64, NotAudio> {
    if let Some(seconds) = stated(&track, sample_rate)
        && seconds.is_finite()
        && seconds > 0.0
    {
        return Ok(seconds);
    }
    let mut time_base = track.time_base.ok_or(NotAudio::NoLength)?;
    let mut total_seconds = 0.0_f64;
    let mut ticks: u64 = 0;
    loop {
        match reader.next_packet() {
            Ok(Some(packet)) => {
                if packet.track_id == track.id {
                    ticks = ticks.saturating_add(packet.dur.get());
                }
            }
            Ok(None) => break,
            Err(SymphoniaError::ResetRequired) => {
                if ticks > 0 {
                    total_seconds += time_base
                        .calc_duration(symphonia::core::units::Duration::new(ticks))
                        .ok_or(NotAudio::NoLength)?
                        .as_secs_f64();
                    ticks = 0;
                }
                track = first_audio_track(reader).ok_or(NotAudio::NoAudio)?;
                time_base = track.time_base.ok_or(NotAudio::NoLength)?;
            }
            Err(error) => return Err(NotAudio::Unreadable(error)),
        }
    }
    if ticks > 0 {
        total_seconds += time_base
            .calc_duration(symphonia::core::units::Duration::new(ticks))
            .ok_or(NotAudio::NoLength)?
            .as_secs_f64();
    }
    if total_seconds.is_finite() && total_seconds > 0.0 {
        Ok(total_seconds)
    } else {
        Err(NotAudio::NoLength)
    }
}

/// The length `track`'s header states: its duration in its time base,
/// else its frames at its sample rate.
#[cfg(feature = "audio")]
fn stated(track: &Track, sample_rate: Option<u32>) -> Option<f64> {
    if let (Some(duration), Some(time_base)) = (track.duration, track.time_base)
        && let Some(time) = time_base.calc_duration(duration)
    {
        return Some(time.as_secs_f64());
    }
    let (frames, rate) = (track.num_frames?, sample_rate?);
    (rate > 0).then(|| frames as f64 / f64::from(rate))
}

/// Normalized parser class used as part of the duration cache key so identical
/// bytes under distinct container hints never collide.
#[cfg(feature = "audio")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ProbeKind {
    Mp4,
    Mp3,
    Wav,
    Other,
}

#[cfg(feature = "audio")]
impl ProbeKind {
    fn of(media_type: &str) -> (Self, &str) {
        let essence = media_type.split(';').next().unwrap_or(media_type).trim();
        let kind = if essence.eq_ignore_ascii_case("audio/mp4")
            || essence.eq_ignore_ascii_case("audio/m4a")
            || essence.eq_ignore_ascii_case("audio/x-m4a")
        {
            Self::Mp4
        } else if essence.eq_ignore_ascii_case("audio/mpeg")
            || essence.eq_ignore_ascii_case("audio/mp3")
        {
            Self::Mp3
        } else if essence.eq_ignore_ascii_case("audio/wav")
            || essence.eq_ignore_ascii_case("audio/x-wav")
            || essence.eq_ignore_ascii_case("audio/wave")
        {
            Self::Wav
        } else {
            Self::Other
        };
        (kind, essence)
    }
}

/// Maximum entries kept in [`DURATION_CACHE`]. Bounded with FIFO eviction so a
/// long-lived server does not retain duration metadata for every closed
/// session's blobs and a single large session never thrashes the whole map.
#[cfg(feature = "audio")]
const AUDIO_DURATION_CACHE_MAX: usize = 1_024;

#[cfg(feature = "audio")]
type DurationCacheKey = (crate::BlobRef, ProbeKind);

#[cfg(feature = "audio")]
#[derive(Default)]
struct DurationCache {
    entries: HashMap<DurationCacheKey, Option<f64>>,
    order: VecDeque<DurationCacheKey>,
}

#[cfg(feature = "audio")]
impl DurationCache {
    fn get(&self, key: &DurationCacheKey) -> Option<Option<f64>> {
        self.entries.get(key).copied()
    }

    fn insert(&mut self, key: DurationCacheKey, value: Option<f64>) {
        if self.entries.contains_key(&key) {
            self.entries.insert(key, value);
            return;
        }
        if self.entries.len() >= AUDIO_DURATION_CACHE_MAX
            && let Some(evicted) = self.order.pop_front()
        {
            self.entries.remove(&evicted);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

#[cfg(feature = "audio")]
static DURATION_CACHE: LazyLock<Mutex<DurationCache>> =
    LazyLock::new(|| Mutex::new(DurationCache::default()));

/// How long the audio recording `bytes` (of `media_type`) plays, in seconds,
/// probed from container headers and exact packet durations without decoding
/// audio samples.
#[cfg(feature = "audio")]
pub fn duration_seconds(media_type: &str, bytes: &bytes::Bytes) -> Option<f64> {
    let (kind, essence) = ProbeKind::of(media_type);
    if kind == ProbeKind::Mp4 {
        #[cfg(feature = "mp4")]
        return crate::mp4::audio_seconds(bytes);
        #[cfg(not(feature = "mp4"))]
        return None;
    }
    if let Some(seconds) = probe_symphonia_seconds(kind, essence, bytes) {
        return Some(seconds);
    }
    if kind == ProbeKind::Wav {
        return short_pcm16_riff_seconds(bytes);
    }
    None
}

/// Whether `blob` under `media_type` already has a cached duration probe.
#[cfg(feature = "audio")]
pub fn is_duration_cached(blob: &crate::BlobRef, media_type: &str) -> bool {
    let (kind, _) = ProbeKind::of(media_type);
    DURATION_CACHE
        .lock()
        .is_ok_and(|cache| cache.entries.contains_key(&(blob.clone(), kind)))
}

/// Content-addressed cached wrapper over [`duration_seconds`], keyed by
/// `(blob, parser_class)` so repeated replays and token estimates probe each
/// recording at most once.
#[cfg(feature = "audio")]
pub fn cached_duration_seconds(
    blob: &crate::BlobRef,
    media_type: &str,
    bytes: &bytes::Bytes,
) -> Option<f64> {
    let (kind, _) = ProbeKind::of(media_type);
    let key = (blob.clone(), kind);
    if let Ok(cache) = DURATION_CACHE.lock()
        && let Some(cached) = cache.get(&key)
    {
        return cached;
    }
    let probed = duration_seconds(media_type, bytes);
    if let Ok(mut cache) = DURATION_CACHE.lock() {
        cache.insert(key, probed);
    }
    probed
}

#[cfg(feature = "audio")]
fn probe_symphonia_seconds(kind: ProbeKind, essence: &str, bytes: &bytes::Bytes) -> Option<f64> {
    let mut reader = open_symphonia(essence, bytes, kind == ProbeKind::Mp3).ok()?;
    if kind != ProbeKind::Mp3 && reader.format_info().format == FORMAT_ID_MP3 {
        reader = open_symphonia("audio/mpeg", bytes, true).ok()?;
    }
    let track = first_audio_track(reader.as_ref())?;
    let Some(CodecParameters::Audio(codec)) = &track.codec_params else {
        return None;
    };
    let sample_rate = codec.sample_rate;
    reader_duration_seconds(reader.as_mut(), track, sample_rate).ok()
}

/// Recovers duration from a canonical 44-byte PCM16 WAV whose RIFF length
/// omits the four-byte `WAVE` tag (a common writer quirk).
#[cfg(feature = "audio")]
fn short_pcm16_riff_seconds(bytes: &[u8]) -> Option<f64> {
    if bytes.len() <= 44
        || &bytes[..4] != b"RIFF"
        || &bytes[8..16] != b"WAVEfmt "
        || &bytes[36..40] != b"data"
    {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let channels = u16_at(22);
    let rate = u32_at(24);
    let stride = u16_at(32);
    let data_len = u32_at(40);
    let size = u32::try_from(bytes.len() - 8).ok()?;
    if u32_at(4) != size.checked_sub(4)?
        || u32_at(16) != 16
        || u16_at(20) != 1
        || u16_at(34) != 16
        || channels == 0
        || channels.checked_mul(2) != Some(stride)
        || rate == 0
        || rate.checked_mul(u32::from(stride)) != Some(u32_at(28))
        || data_len != size.checked_sub(36)?
        || !data_len.is_multiple_of(u32::from(stride))
    {
        return None;
    }
    let frames = data_len / u32::from(stride);
    let seconds = f64::from(frames) / f64::from(rate);
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

/// Raw PCM as a vendor sends it, without a header: signed little-endian
/// samples, interleaved by channel. Every value is checked when it is
/// made, so its rate, channels and sample size are ones a WAV header holds
/// and a player plays, read ones included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(try_from = "PcmFields")]
pub struct Pcm {
    sample_rate: u32,
    channels: u16,
    bits: u16,
}

/// What a read [`Pcm`] states, which [`Pcm::new`] checks.
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct PcmFields {
    sample_rate: u32,
    channels: u16,
    bits: u16,
}

impl TryFrom<PcmFields> for Pcm {
    type Error = BadPcm;

    fn try_from(fields: PcmFields) -> Result<Self, BadPcm> {
        Self::new(fields.sample_rate, fields.channels, fields.bits)
    }
}

/// Why PCM, or a vendor's statement of it, is not one this wraps.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BadPcm {
    #[error("its audio's type {0} does not say its sample rate")]
    NoRate(String),
    #[error("its audio's type {0} is not one this reads")]
    Malformed(String),
    #[error("its PCM of {sample_rate} Hz, {channels} channels and {bits} bits a sample is not one this wraps")]
    Unsupported { sample_rate: u32, channels: u16, bits: u16 },
    #[error("its PCM of {bytes} bytes does not end on a whole sample of {frame} bytes")]
    Unaligned { bytes: usize, frame: usize },
    #[error("its PCM of {0} bytes is too long for a WAV file")]
    TooLong(usize),
}

/// The largest rate a WAV file of this is made at, a studio's 384 kHz: the
/// header's byte rate is a 32-bit field, and players play no more.
const MAX_RATE: u32 = 384_000;
/// The most channels a WAV file of this holds, 7.1's eight, for the same
/// reason.
const MAX_CHANNELS: u16 = 8;
/// A WAV header's size: `RIFF`, `fmt ` and `data` with their lengths.
const WAV_HEADER: usize = 44;

impl Pcm {
    /// PCM at `sample_rate` Hz of `channels` channels and `bits` bits a
    /// sample, when a WAV file of it plays: 1 Hz to 384 kHz, one to eight
    /// channels, 8, 16, 24 or 32 bits.
    pub fn new(sample_rate: u32, channels: u16, bits: u16) -> Result<Self, BadPcm> {
        let rate = (1..=MAX_RATE).contains(&sample_rate);
        let channel_count = (1..=MAX_CHANNELS).contains(&channels);
        let size = matches!(bits, 8 | 16 | 24 | 32);
        if !(rate && channel_count && size) {
            return Err(BadPcm::Unsupported { sample_rate, channels, bits });
        }
        Ok(Self { sample_rate, channels, bits })
    }

    /// The PCM a media type such as `audio/L16;rate=24000;channels=2` states,
    /// read as its vendor sends it.
    ///
    /// - `audio/L16` (RFC 2586) and `audio/pcm` are 16-bit, at the `rate` the
    ///   type must state, of the `channels` it states or one, RFC 2586's
    ///   default.
    /// - Another type, a file's, gives none.
    /// - A type that states no rate, or a parameter that does not read, fails
    ///   rather than being guessed.
    /// - Google's `audio/L16` is little-endian, as its examples write it
    ///   straight into a WAV file.
    pub fn of_media_type(media_type: &str) -> Result<Option<Self>, BadPcm> {
        let mut parts = media_type.split(';').map(str::trim);
        let essence = parts.next().unwrap_or_default();
        if !essence.eq_ignore_ascii_case("audio/l16") && !essence.eq_ignore_ascii_case("audio/pcm") {
            return Ok(None);
        }
        let malformed = || BadPcm::Malformed(media_type.to_owned());
        let (mut rate, mut channels) = (None, None);
        for part in parts.filter(|part| !part.is_empty()) {
            let (name, value) = part.split_once('=').ok_or_else(malformed)?;
            let value = value.trim().trim_matches('"');
            match name.trim().to_ascii_lowercase().as_str() {
                "rate" => rate = Some(value.parse::<u32>().map_err(|_| malformed())?),
                "channels" => channels = Some(value.parse::<u16>().map_err(|_| malformed())?),
                // `codec=pcm`, as Google adds, and others say nothing of
                // the samples' shape.
                _ => {}
            }
        }
        let rate = rate.ok_or_else(|| BadPcm::NoRate(media_type.to_owned()))?;
        Self::new(rate, channels.unwrap_or(1), 16).map(Some)
    }

    pub fn sample_rate(self) -> u32 {
        self.sample_rate
    }

    pub fn channels(self) -> u16 {
        self.channels
    }

    pub fn bits(self) -> u16 {
        self.bits
    }

    /// The bytes of one sample of every channel.
    fn frame(self) -> usize {
        usize::from(self.channels) * usize::from(self.bits / 8)
    }

    /// Whether `bytes` of it are whole samples of every channel and fit a
    /// WAV file.
    pub fn check(self, bytes: usize) -> Result<(), BadPcm> {
        let frame = self.frame();
        if bytes % frame != 0 {
            return Err(BadPcm::Unaligned { bytes, frame });
        }
        u32::try_from(bytes)
            .ok()
            .and_then(|size| size.checked_add((WAV_HEADER - 8) as u32))
            .ok_or(BadPcm::TooLong(bytes))?;
        Ok(())
    }

    /// How long `bytes` of it play, in seconds.
    pub fn seconds(self, bytes: usize) -> f64 {
        bytes as f64 / (f64::from(self.sample_rate) * self.frame() as f64)
    }

    /// The WAV header of `bytes` of it, which comes before them in the
    /// file, once they are checked ([`Pcm::check`]).
    pub fn wav_header(self, bytes: usize) -> Result<[u8; WAV_HEADER], BadPcm> {
        self.check(bytes)?;
        let data = u32::try_from(bytes).map_err(|_| BadPcm::TooLong(bytes))?;
        // Within the checks of `new`: at most 384,000 × 8 × 4 bytes a
        // second and 32 bytes a frame.
        let frame = self.channels * (self.bits / 8);
        let byte_rate = self.sample_rate * u32::from(frame);
        let mut header = [0u8; WAV_HEADER];
        let mut at = 0;
        let mut put = |part: &[u8]| {
            header[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        };
        put(b"RIFF");
        put(&(data + (WAV_HEADER - 8) as u32).to_le_bytes());
        put(b"WAVEfmt ");
        put(&16u32.to_le_bytes());
        // 1: integer PCM.
        put(&1u16.to_le_bytes());
        put(&self.channels.to_le_bytes());
        put(&self.sample_rate.to_le_bytes());
        put(&byte_rate.to_le_bytes());
        put(&frame.to_le_bytes());
        put(&self.bits.to_le_bytes());
        put(b"data");
        put(&data.to_le_bytes());
        Ok(header)
    }
}

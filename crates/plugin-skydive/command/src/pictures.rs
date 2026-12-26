//! The pictures of a task's screen: decoded as the surface sends them, and
//! coded again as Skydive takes them.
//!
//! ```text
//! surface --> decode --> the picture as it is --> the task's window, its PNG
//!                             |
//!                             +--> scale --> code --> Skydive
//! ```
//!
//! A surface sends a picture when its screen changed. Skydive gets the screen
//! as it is ten times a second, changed or not: each picture says when it was
//! so, and a plan names the picture it was made on
//! (`crates/plugin-skydive/command/src/session.rs`).
//!
//! The work runs on a thread of its own, as a large picture takes longer than
//! the connection may wait.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images::{Image, ImageRef}};
use image::{ExtendedColorType, ImageEncoder as _, ImageFormat, codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder}};
use jush_live_view_coding::Picture;
use jush_shared_h264::parameters::decodable;
use jush_shared_openh264::Load;
use openh264::{
    decoder::{Decoder, DecoderConfig},
    encoder::{BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, Profile},
    formats::{RgbaSliceU8, YUVBuffer, YUVSource as _},
};
use tokio::sync::{mpsc, watch};

/// How often Skydive gets the screen.
const EVERY: Duration = Duration::from_millis(100);
/// The most pixels of a picture Skydive takes.
const LARGEST: (u32, u32) = (1920, 1088);
/// Both sides are multiples of it: the service refuses a picture that H.264
/// would crop.
const STEP: u32 = 16;
/// The bit rate, and how many pictures come from one key frame to the next, as
/// the service's own client sends them.
const BITS_PER_SECOND: u32 = 2_000_000;
const KEY_FRAME_EVERY: u32 = 20;

/// A picture as a surface sent it.
pub enum Coded {
    H264(Bytes),
    Jpeg(Bytes),
}

/// A picture for Skydive.
pub struct Sent {
    pub data: Vec<u8>,
    /// When the screen was so.
    pub at: Instant,
    /// Its size, which Skydive's coordinates are in.
    pub size: (u32, u32),
}

/// The picture of a screen of this size, as Skydive gets it: fitted into the
/// most pixels it takes, each side stretched to the nearest step.
pub fn fitted(picture: &Picture) -> (u32, u32) {
    let factor = (f64::from(LARGEST.0) / f64::from(picture.width))
        .min(f64::from(LARGEST.1) / f64::from(picture.height))
        .min(1.0);
    let side = |side: u32, most: u32| {
        let steps = (f64::from(side) * factor / f64::from(STEP)).round() as u32;
        (steps * STEP).clamp(STEP, most)
    };
    (side(picture.width, LARGEST.0), side(picture.height, LARGEST.1))
}

/// How many of the next pictures are key frames; none before the first ask.
type KeyFrames = Arc<Mutex<Option<u32>>>;

/// The pictures for Skydive.
pub struct Pictures {
    sent: mpsc::Receiver<Result<Sent, String>>,
    key_frames: KeyFrames,
}

impl Pictures {
    /// The next picture, or why there are no more.
    pub async fn next(&mut self) -> Option<Result<Sent, String>> {
        self.sent.recv().await
    }

    /// The next `count` pictures are key frames. The first ask starts them.
    pub fn key_frames(&self, count: u32) {
        *self.key_frames.lock().expect("the count is intact") = Some(count);
    }
}

/// Starts the thread: the surface's pictures go in, those for Skydive come
/// out, and the screen as it is shows at `shown`. It ends with either end of
/// the channels.
pub fn start(load: Load, shown: watch::Sender<Option<Arc<Picture>>>) -> (mpsc::Sender<Coded>, Pictures) {
    // Bounded: a thread that is behind holds back the surface, and a
    // connection that is behind the thread.
    let (screen, seen) = mpsc::channel(8);
    let (sent, pictures) = mpsc::channel(2);
    let key_frames = KeyFrames::default();
    let keys = key_frames.clone();
    let runtime = tokio::runtime::Handle::current();
    std::thread::Builder::new()
        .name("jush-skydive-h264".into())
        .spawn(move || {
            if let Err(reason) = run(&runtime, &load, seen, &shown, &sent, &keys) {
                let _ended = sent.blocking_send(Err(reason));
            }
        })
        .expect("the pictures' thread starts");
    (screen, Pictures { sent: pictures, key_frames })
}

fn run(
    runtime: &tokio::runtime::Handle,
    load: &Load,
    mut seen: mpsc::Receiver<Coded>,
    shown: &watch::Sender<Option<Arc<Picture>>>,
    sent: &mpsc::Sender<Result<Sent, String>>,
    key_frames: &KeyFrames,
) -> Result<(), String> {
    let mut eyes = Eyes { load: load.clone(), decoder: None };
    let mut coder = Coder { load: load.clone(), encoder: None, resizer: Resizer::new(), last: None };
    // The pictures since the last turn, of which only the newest is drawn.
    let mut waiting = Vec::new();
    let mut now: Option<Arc<Picture>> = None;
    let mut turn = Instant::now();
    loop {
        match runtime.block_on(async { tokio::time::timeout_at(turn.into(), seen.recv()).await }) {
            Ok(None) => return Ok(()),
            Ok(Some(coded)) => waiting.push(coded),
            Err(_) => {}
        }
        let at = Instant::now();
        if at < turn {
            continue;
        }
        turn = (turn + EVERY).max(at);
        // Every picture that came before `at` is part of the one said to be
        // of then.
        for _ in 0..seen.len() {
            waiting.extend(seen.try_recv());
        }
        if let Some(picture) = eyes.see(waiting.drain(..))? {
            let picture = Arc::new(picture);
            shown.send_replace(Some(picture.clone()));
            now = Some(picture);
        }
        let Some(picture) = &now else { continue };
        let key = {
            let mut asked = key_frames.lock().expect("the count is intact");
            let Some(count) = asked.as_mut() else { continue };
            let key = *count > 0;
            *count = count.saturating_sub(1);
            key
        };
        let (data, size) = coder.code(picture, key)?;
        if sent.blocking_send(Ok(Sent { data, at, size })).is_err() {
            return Ok(());
        }
    }
}

/// Decodes the surface's pictures.
struct Eyes {
    load: Load,
    decoder: Option<Decoder>,
}

impl Eyes {
    /// The newest of `pictures`; none when they show nothing.
    fn see(&mut self, pictures: impl ExactSizeIterator<Item = Coded>) -> Result<Option<Picture>, String> {
        let failed = |error: &dyn std::fmt::Display| format!("the screen's picture did not decode: {error}");
        let count = pictures.len();
        let mut newest = None;
        for (index, coded) in pictures.enumerate() {
            let last = index + 1 == count;
            match coded {
                Coded::Jpeg(bytes) if last => {
                    let image = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).map_err(|error| failed(&error))?;
                    let rgba = image.into_rgba8();
                    let (width, height) = rgba.dimensions();
                    newest = Some(Picture { rgba: rgba.into_raw(), width, height });
                }
                Coded::Jpeg(_) => {}
                // Each is made from the one before, so all are decoded.
                Coded::H264(unit) => {
                    let decoder = match &mut self.decoder {
                        Some(decoder) => decoder,
                        None => {
                            let api = (self.load)().map_err(|error| failed(&error))?;
                            let decoder = Decoder::with_api_config(api, DecoderConfig::new()).map_err(|error| failed(&error))?;
                            self.decoder.insert(decoder)
                        }
                    };
                    let decoded = decoder.decode(&decodable(&unit)).map_err(|error| failed(&error))?;
                    if let Some(decoded) = decoded.filter(|_| last) {
                        let (width, height) = decoded.dimensions();
                        let mut rgba = vec![0; width * height * 4];
                        decoded.write_rgba8(&mut rgba);
                        newest = Some(Picture {
                            rgba,
                            width: u32::try_from(width).map_err(|error| failed(&error))?,
                            height: u32::try_from(height).map_err(|error| failed(&error))?,
                        });
                    }
                }
            }
        }
        Ok(newest)
    }
}

/// Codes the pictures for Skydive, in the Constrained Baseline profile it
/// takes.
struct Coder {
    load: Load,
    /// The encoder, and the size it codes.
    encoder: Option<(Encoder, (u32, u32))>,
    resizer: Resizer,
    /// The picture coded last, and as the encoder takes it: a still screen is
    /// scaled once.
    last: Option<(Arc<Picture>, YUVBuffer)>,
}

impl Coder {
    /// `picture` coded, and its size.
    fn code(&mut self, picture: &Arc<Picture>, key: bool) -> Result<(Vec<u8>, (u32, u32)), String> {
        let failed = |error: &dyn std::fmt::Display| format!("the screen's picture did not encode: {error}");
        let size = fitted(picture);
        let encoder = match &mut self.encoder {
            Some((encoder, at)) if *at == size => encoder,
            encoder => {
                let config = EncoderConfig::new()
                    .profile(Profile::Baseline)
                    .bitrate(BitRate::from_bps(BITS_PER_SECOND))
                    .max_frame_rate(FrameRate::from_hz(1.0 / EVERY.as_secs_f32()))
                    .intra_frame_period(IntraFramePeriod::from_num_frames(KEY_FRAME_EVERY))
                    .skip_frames(false);
                let api = (self.load)().map_err(|error| failed(&error))?;
                let started = Encoder::with_api_config(api, config).map_err(|error| failed(&error))?;
                &mut encoder.insert((started, size)).0
            }
        };
        let yuv = match &mut self.last {
            Some((last, yuv)) if Arc::ptr_eq(last, picture) => yuv,
            last => {
                let yuv = scaled(&mut self.resizer, picture, size).map_err(|error| failed(&error))?;
                &mut last.insert((picture.clone(), yuv)).1
            }
        };
        if key {
            encoder.force_intra_frame();
        }
        let coded = encoder.encode(yuv).map_err(|error| failed(&error))?;
        Ok((coded.to_vec(), size))
    }
}

fn scaled(resizer: &mut Resizer, picture: &Picture, size: (u32, u32)) -> Result<YUVBuffer, String> {
    let dimensions = (size.0 as usize, size.1 as usize);
    if size == (picture.width, picture.height) {
        return Ok(YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&picture.rgba, dimensions)));
    }
    let source = ImageRef::new(picture.width, picture.height, &picture.rgba, PixelType::U8x4).map_err(|error| error.to_string())?;
    let mut target = Image::new(size.0, size.1, PixelType::U8x4);
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)).use_alpha(false);
    resizer.resize(&source, &mut target, &options).map_err(|error| error.to_string())?;
    Ok(YUVBuffer::from_rgba8_source(RgbaSliceU8::new(target.buffer(), dimensions)))
}

/// Writes `picture` to `path` as a PNG, through a file beside it, so a reader
/// finds the old one or the new one.
pub fn save(picture: &Picture, path: &Path) -> io::Result<()> {
    let partial = path.with_extension("png.partial");
    let file = io::BufWriter::new(std::fs::File::create(&partial)?);
    PngEncoder::new_with_quality(file, CompressionType::Fast, PngFilter::Adaptive)
        .write_image(&picture.rgba, picture.width, picture.height, ExtendedColorType::Rgba8)
        .map_err(io::Error::other)?;
    std::fs::rename(&partial, path)
}

/// The picture [`save`] wrote to `path`.
pub fn load(path: &Path) -> io::Result<Picture> {
    let image = image::load_from_memory_with_format(&std::fs::read(path)?, ImageFormat::Png).map_err(io::Error::other)?;
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Picture { rgba: rgba.into_raw(), width, height })
}

//! The operator's end of a surface
//! (`crates/live-view-protocol/src/surface.rs`): the screen a task works on.

use std::{
    collections::BTreeMap,
    io,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use jush_live_view_protocol::{
    CONTROL_FRAME, Frame, FrameSplitter, Platform,
    surface::{H264_FRAME, JPEG_FRAME, OperatorMessage, SurfaceMessage},
};
use jush_live_view::frames;
use jush_shared_local_socket::Stream;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, WriteHalf},
    sync::{mpsc, watch},
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

use crate::{peer::ntp_ms, pictures::Coded};

/// How to make a surface, as `jush skydive surface` prints it: the protocol of
/// `crates/live-view-protocol/src/surface.rs` in the words of whoever writes a
/// program for it, and a whole one.
pub const GUIDE: &str = concat!(include_str!("surface.md"), include_str!("surface.py"));

/// How long a surface may take to say what it is: it answers at once, and a
/// program that is no surface never does.
const GREETING: Duration = Duration::from_secs(10);

/// The last mark given. A program outlasts its connections, so an answer to an
/// earlier one may come late: it is of a lower mark, and answers no later one.
static MARKS: AtomicU32 = AtomicU32::new(0);

/// A surface this program operates; dropping it leaves.
pub struct Surface {
    pub name: String,
    /// The size its input's coordinates are in, and since when, in the
    /// pictures' time; 0 for the size it had first.
    size: watch::Receiver<((f64, f64), u64)>,
    input: mpsc::UnboundedSender<OperatorMessage>,
    /// The mark behind the last input it was given; 0 before the first. No two
    /// are the same, whichever surface they are for ([`MARKS`]).
    marked: u32,
    /// The last mark whose input it took or refused.
    taken: watch::Receiver<u32>,
    /// The marks whose input it refused, and why.
    refused: watch::Receiver<BTreeMap<u32, String>>,
    /// The last mark whose input its pictures show, and since when, in their
    /// time.
    reached: watch::Receiver<(u32, u64)>,
    /// Why it is gone, once it is.
    gone: watch::Receiver<Option<String>>,
    _reading: AbortOnDropHandle<()>,
    /// Ends by itself once the surface is dropped and what it was told last
    /// is written.
    _writing: tokio::task::JoinHandle<()>,
}

impl Surface {
    /// Operates the surface at the other end of `stream`, whose pictures go to
    /// `pictures`.
    pub async fn connect(stream: Stream, pictures: mpsc::Sender<Coded>, cancel: &CancellationToken) -> io::Result<Self> {
        let (reader, mut writer) = tokio::io::split(stream);
        // Skydive presses a Mac's shortcuts, as its service has no other
        // platform.
        writer.write_all(&frames::control(&OperatorMessage::Hello { platform: Platform::Mac })).await?;
        let mut messages = Messages { reader, frames: FrameSplitter::default() };
        let greeted = tokio::select! {
            () = cancel.cancelled() => return Err(io::ErrorKind::Interrupted.into()),
            greeted = tokio::time::timeout(GREETING, messages.next()) => greeted,
        };
        let (name, width, height) = match greeted {
            Ok(message) => match message? {
                Some(Said::Message(SurfaceMessage::Screen { name, width, height })) => (name, width, height),
                Some(Said::Message(SurfaceMessage::Gone { reason })) => return Err(io::Error::other(reason)),
                Some(_) => return Err(refused(format!("it answered hello with something else than its screen; {SEE}"))),
                None => return Err(io::ErrorKind::UnexpectedEof.into()),
            },
            Err(_) => return Err(refused(format!("it did not answer hello with its screen in {} seconds; {SEE}", GREETING.as_secs()))),
        };
        let (sized, size) = watch::channel(((f64::from(width), f64::from(height)), 0));
        let (ended, gone) = watch::channel(None);
        let (took, taken) = watch::channel(0);
        let (refuses, refused) = watch::channel(BTreeMap::new());
        let (marks, reached) = watch::channel((0, 0));
        let (input, inputs) = mpsc::unbounded_channel();
        let reading = tokio::spawn(async move {
            let reason = read(messages, &pictures, &sized, &took, &refuses, &marks).await;
            ended.send_replace(Some(reason));
        });
        Ok(Self {
            name,
            size,
            input,
            marked: 0,
            taken,
            refused,
            reached,
            gone,
            _reading: AbortOnDropHandle::new(reading),
            _writing: tokio::spawn(write(writer, inputs)),
        })
    }

    pub fn size(&self) -> (f64, f64) {
        self.size.borrow().0
    }

    /// Since when it has its size, in its pictures' time.
    pub fn sized(&self) -> u64 {
        self.size.borrow().1
    }

    /// Gives it `input`, and answers the mark that says when it
    /// [took](Self::took) it; a surface that is gone says so by
    /// [`Surface::gone`].
    pub fn give(&mut self, input: Vec<OperatorMessage>) -> u32 {
        self.marked = MARKS.fetch_add(1, Ordering::Relaxed) + 1;
        for message in input.into_iter().chain([OperatorMessage::Mark { mark: self.marked }]) {
            let _gone = self.input.send(message);
        }
        self.marked
    }

    /// Whether it took the input before `mark`; the reason when it refused it,
    /// and none while it does neither.
    pub fn took(&self, mark: u32) -> Option<Result<(), String>> {
        if *self.taken.borrow() < mark {
            return None;
        }
        Some(self.refused.borrow().get(&mark).map_or(Ok(()), |reason| Err(reason.clone())))
    }

    /// Since when its pictures show the last of the input it was given, in
    /// their time; none while they do not, and 0 before the first input.
    pub fn shown(&self) -> Option<u64> {
        let (mark, at) = *self.reached.borrow();
        (mark == self.marked).then_some(at)
    }

    /// Waits until it took more of the input or its pictures show more of it;
    /// the reason once it is gone.
    pub async fn moves(&mut self) -> Result<(), String> {
        tokio::select! {
            gone = self.gone.wait_for(Option::is_some) => match gone {
                Ok(reason) => Err(reason.clone().unwrap_or_default()),
                Err(_) => Err(LOST.to_owned()),
            },
            Ok(()) = self.taken.changed() => Ok(()),
            Ok(()) = self.reached.changed() => Ok(()),
        }
    }

    /// Waits until it is gone, and answers why.
    pub async fn gone(&mut self) -> String {
        match self.gone.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => LOST.to_owned(),
        }
    }
}

const LOST: &str = "its program ended";
const SEE: &str = "jush skydive surface shows what a screen says";

/// Hands on the pictures until the surface ends, and answers why it did.
async fn read(
    mut messages: Messages,
    pictures: &mpsc::Sender<Coded>,
    size: &watch::Sender<((f64, f64), u64)>,
    taken: &watch::Sender<u32>,
    refused: &watch::Sender<BTreeMap<u32, String>>,
    reached: &watch::Sender<(u32, u64)>,
) -> String {
    loop {
        match messages.next().await {
            Ok(Some(Said::Picture(picture))) => {
                // The task ended.
                if pictures.send(picture).await.is_err() {
                    return LOST.to_owned();
                }
            }
            Ok(Some(Said::Message(SurfaceMessage::Screen { width, height, .. }))) => {
                // Pictures that start over may be as large as before.
                let new = (f64::from(width), f64::from(height));
                size.send_if_modified(|size| {
                    let changed = size.0 != new;
                    if changed {
                        *size = (new, ntp_ms());
                    }
                    changed
                });
            }
            Ok(Some(Said::Message(SurfaceMessage::Taken { mark }))) => {
                took(taken, mark);
            }
            Ok(Some(Said::Message(SurfaceMessage::Refused { mark, reason }))) => {
                // First, so that who sees the mark answered sees how.
                refused.send_modify(|refused| {
                    refused.insert(mark, reason);
                });
                took(taken, mark);
            }
            Ok(Some(Said::Message(SurfaceMessage::Reached { mark }))) => {
                let at = ntp_ms();
                reached.send_if_modified(|reached| {
                    let newer = mark > reached.0;
                    if newer {
                        *reached = (mark, at);
                    }
                    newer
                });
            }
            Ok(Some(Said::Message(SurfaceMessage::Gone { reason }))) => return reason,
            Ok(None) => return LOST.to_owned(),
            Err(error) => return error.to_string(),
        }
    }
}

/// A mark was answered, and with it every one before; one of an earlier
/// connection may be answered late.
fn took(taken: &watch::Sender<u32>, mark: u32) {
    taken.send_if_modified(|taken| {
        let newer = mark > *taken;
        *taken = mark.max(*taken);
        newer
    });
}

async fn write(mut writer: WriteHalf<Stream>, mut inputs: mpsc::UnboundedReceiver<OperatorMessage>) {
    while let Some(input) = inputs.recv().await {
        // The reading side hears that the surface is gone.
        if writer.write_all(&frames::control(&input)).await.is_err() {
            return;
        }
    }
    let _closed = writer.shutdown().await;
}

fn refused(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

enum Said {
    Message(SurfaceMessage),
    Picture(Coded),
}

/// The surface's messages and pictures as they arrive.
struct Messages {
    reader: ReadHalf<Stream>,
    frames: FrameSplitter,
}

impl Messages {
    /// The next, or none once the surface ended its side.
    async fn next(&mut self) -> io::Result<Option<Said>> {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            if let Some(Frame { kind, payload }) = self.frames.next().map_err(refused)? {
                return match kind {
                    CONTROL_FRAME => {
                        jush_shared_types::decode_slice(&payload).map(|message| Some(Said::Message(message))).map_err(refused)
                    }
                    H264_FRAME => Ok(Some(Said::Picture(Coded::H264(payload)))),
                    JPEG_FRAME => Ok(Some(Said::Picture(Coded::Jpeg(payload)))),
                    kind => Err(refused(format!("a surface sent a frame of kind {kind}, which it does not send"))),
                };
            }
            match self.reader.read(&mut buffer).await? {
                0 => return Ok(None),
                count => self.frames.push(&buffer[..count]),
            }
        }
    }
}

//! A source offered as a surface
//! (`crates/live-view-protocol/src/surface.rs`): the socket another program on
//! the device operates it through.
//!
//! ```text
//! operator --> socket --> read ----> input::Input --> Deliver
//!          <-- socket <-- write <--- StreamView   <-- the source's stream
//! ```
//!
//! An operator joins the source's stream as one more viewer. It never says a
//! size, a bit rate or a frame rate, so what the user's own view shows stays
//! as it is, and it takes every picture that view does.
//!
//! The socket lives as long as the source. One operator uses it at a time.
//!
//! # Which pictures show an input
//!
//! The pictures wait on their way for the slowest viewer, so the time one
//! arrives doesn't tell what it shows. An operator's mark therefore goes the
//! whole way round, and its answer comes in order behind the first picture
//! that shows the input before it:
//!
//! ```text
//! mark --> input::Input --> Offer::drawn --> StreamView::mark --> a picture
//!          the source       the source       the capture codes    that has
//!          took the input   drew it          what it shows        the mark
//! ```

use std::{convert::Infallible, future::Future, io, sync::Arc, time::Duration};

use bytes::Bytes;
use jush_live_view_protocol::{
    CONTROL_FRAME, Frame, FrameSplitter, Platform, ViewerInput,
    surface::{H264_FRAME, OperatorMessage, SurfaceMessage},
};
use jush_shared_local_socket::{Listener, Stream};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, WriteHalf},
    sync::{Semaphore, watch},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    frames,
    input::{Deliver, Input, Item},
    stream::{Event, StreamView},
};

/// The pictures on their way to the operator at once: one being written, and
/// the next.
const WINDOW: u32 = 2;
/// How long a mark waits for its picture before the stream is asked for one
/// again: a capture whose commands are full drops one, and an operator that
/// never hears of its input never acts again.
const ASK_AGAIN: Duration = Duration::from_secs(1);
/// How long an operator waits for the one before it to leave, whose last input
/// a slow source may still be taking.
const LEAVES: Duration = Duration::from_secs(5);
/// How long an operator may take to read why the surface is gone.
const GOODBYE: Duration = Duration::from_secs(1);
/// Why a surface is gone whose source ended.
const CLOSED: &str = "it closed";

/// A source of pictures and input, offered to the device's other programs.
pub trait Offer: Send + Sync + 'static {
    /// What the source's pictures show ([`Source::Layout`](crate::stream::Source)).
    type Layout: Clone + PartialEq + Send + Sync + 'static;
    type Deliver: Deliver;

    /// What the surface is called, such as `Browser t1`.
    fn name(&self) -> String;
    /// Cancelled once the source is gone; the surface ends with it.
    fn ended(&self) -> CancellationToken;
    /// The size `layout`'s input coordinates are in.
    fn size(layout: &Self::Layout) -> (u32, u32);
    /// `input` as the source takes it.
    fn message(&self, input: ViewerInput) -> <Self::Deliver as Deliver>::Message;
    /// Resolves once the source drew what the input it took did, and its
    /// capture has that picture; or once it is clear that it draws nothing,
    /// as while a dialog holds a page.
    fn drawn(&self) -> impl Future<Output = ()> + Send;
    /// Lets an operator in, whose keys are those of `platform`; none when
    /// the source ends meanwhile.
    fn join(&self, platform: Platform) -> impl Future<Output = Option<Operating<Self>>> + Send
    where
        Self: Sized;
}

/// An operator's place in the source; dropping it leaves.
pub struct Operating<O: Offer> {
    pub view: StreamView<O::Layout>,
    /// The operator's input, which watches the source already.
    pub input: Input<O::Deliver>,
    /// What delivers it, which ends once the source took all of it.
    pub delivery: JoinHandle<()>,
    /// What leaves the source as it is dropped.
    pub membership: Box<dyn Send + Sync>,
}

/// Offers `source` at an address of its own, which it answers; the tasks run
/// on `tasks` until the source ends.
pub async fn offer<O: Offer>(source: O, tasks: &TaskTracker) -> io::Result<String> {
    let listener = Listener::bind(None).await?;
    let address = listener.endpoint().to_owned();
    tasks.spawn(accept(listener, Arc::new(source), tasks.clone()));
    Ok(address)
}

async fn accept<O: Offer>(mut listener: Listener, source: Arc<O>, tasks: TaskTracker) {
    let ended = source.ended();
    let place = Arc::new(Semaphore::new(1));
    loop {
        let connection = tokio::select! {
            () = ended.cancelled() => break,
            connection = listener.accept() => connection,
        };
        match connection {
            Ok(connection) => {
                let (source, place) = (source.clone(), place.clone());
                tasks.spawn(async move {
                    if let Err(error) = serve(connection, &*source, &place).await {
                        // The operator went, or sent what is no message.
                        tracing::info!(event = "surface.connection_failed", surface = source.name(), %error, "an operator's connection to a surface failed");
                    }
                });
            }
            Err(error) => {
                tracing::warn!(event = "surface.accept_failed", surface = source.name(), %error, "a surface takes no more operators");
                break;
            }
        }
    }
    if let Err(error) = listener.close() {
        tracing::warn!(event = "surface.close_failed", surface = source.name(), %error, "a surface's socket was not removed");
    }
}

/// Serves one operator until it leaves or the source ends.
async fn serve<O: Offer>(connection: Stream, source: &O, place: &Semaphore) -> io::Result<()> {
    let (reader, mut writer) = tokio::io::split(connection);
    let mut reader = Reader { reader, frames: FrameSplitter::default() };
    let ended = source.ended();
    let hello = tokio::select! {
        () = ended.cancelled() => return Ok(()),
        hello = reader.next() => hello?,
    };
    let platform = match hello {
        None => return Ok(()),
        Some(OperatorMessage::Hello { platform }) => platform,
        Some(_) => return Err(refused("an operator starts with hello")),
    };
    let place = tokio::select! {
        () = ended.cancelled() => return gone(&mut writer, CLOSED).await,
        place = tokio::time::timeout(LEAVES, place.acquire()) => place,
    };
    let Ok(Ok(_place)) = place else {
        return gone(&mut writer, "another program operates it").await;
    };
    let joined = tokio::select! {
        () = ended.cancelled() => None,
        joined = source.join(platform) => joined,
    };
    let Some(Operating { mut view, input, delivery, membership }) = joined else {
        return gone(&mut writer, CLOSED).await;
    };
    let (took, taken) = watch::channel(0);
    let (drew, drawn) = watch::channel(0);
    let result = tokio::select! {
        () = ended.cancelled() => Ok(Some(CLOSED.to_owned())),
        result = read(&mut reader, source, &input, &took) => result.map(|()| None),
        never = draw(source, taken.clone(), drew) => match never {},
        result = write::<O>(&mut writer, source, &mut view, taken, drawn) => result.map(Some),
    };
    // What the operator holds goes up before it leaves.
    input.control(Item::Release).await;
    drop((input, view));
    // A slow source may still be taking its last input, which lands in the
    // wrong place once the source has another size or another operator.
    if let Err(error) = delivery.await {
        tracing::error!(event = "surface.delivery_failed", surface = source.name(), %error, "an operator's input was not delivered to its end");
    }
    drop(membership);
    match result? {
        Some(reason) => gone(&mut writer, &reason).await,
        None => Ok(()),
    }
}

/// Delivers the operator's input until it ends its side.
async fn read<O: Offer>(
    reader: &mut Reader,
    source: &O,
    input: &Input<O::Deliver>,
    took: &watch::Sender<u32>,
) -> io::Result<()> {
    while let Some(message) = reader.next().await? {
        match message {
            OperatorMessage::Hello { .. } => return Err(refused("an operator says hello once")),
            OperatorMessage::Input { input: given } => input.send(source.message(given)),
            OperatorMessage::Release {} => input.control(Item::Release).await,
            OperatorMessage::Mark { mark } => input.control(Item::Mark { mark, taken: took.clone() }).await,
        }
    }
    Ok(())
}

/// Says to `drew` the newest mark whose input the source has `taken` and drew.
async fn draw<O: Offer>(source: &O, mut taken: watch::Receiver<u32>, drew: watch::Sender<u32>) -> Infallible {
    loop {
        if taken.changed().await.is_err() {
            // The reading side holds a sender, and ends both.
            std::future::pending::<()>().await;
        }
        let mark = *taken.borrow_and_update();
        source.drawn().await;
        drew.send_replace(mark);
    }
}

/// An operator's mark whose input the source drew, which no picture shows yet.
struct Awaited {
    mark: u32,
    /// The stream's mark, which the picture will have, or a later one.
    picture: u32,
    /// When the stream is asked again.
    again: Instant,
}

impl Awaited {
    fn ask_again<L>(&mut self, view: &StreamView<L>) {
        view.mark();
        self.again = Instant::now() + ASK_AGAIN;
    }
}

/// Writes the source's pictures until it has no more, and answers why. It says
/// each mark whose input the source has `taken` at once, and one whose input
/// it has `drawn` behind the first picture that shows it.
async fn write<O: Offer>(
    writer: &mut WriteHalf<Stream>,
    source: &O,
    view: &mut StreamView<O::Layout>,
    mut taken: watch::Receiver<u32>,
    mut drawn: watch::Receiver<u32>,
) -> io::Result<String> {
    let mut epoch = 0;
    // The first picture after a restart is a key frame: the ones on their way
    // to the other viewers then are made from pictures this one never had.
    let mut awaiting_key = true;
    let mut awaited: Option<Awaited> = None;
    loop {
        let again = awaited.as_ref().map(|awaited| awaited.again);
        let event = tokio::select! {
            // The reading side holds a sender, and the drawing side this one.
            Ok(()) = taken.changed() => {
                let mark = *taken.borrow_and_update();
                writer.write_all(&frames::control(&SurfaceMessage::Taken { mark })).await?;
                continue;
            }
            Ok(()) = drawn.changed() => {
                let mark = *drawn.borrow_and_update();
                awaited = Some(Awaited { mark, picture: view.mark(), again: Instant::now() + ASK_AGAIN });
                continue;
            }
            () = async { tokio::time::sleep_until(again.expect("a mark is awaited")).await }, if again.is_some() => {
                if let Some(awaited) = &mut awaited {
                    awaited.ask_again(view);
                }
                continue;
            }
            event = view.events.recv() => event,
        };
        let Some(event) = event else { break };
        match event {
            Event::Restart { epoch: started, layout, sequence, .. } => {
                epoch = started;
                awaiting_key = true;
                let (width, height) = O::size(&layout);
                let screen = SurfaceMessage::Screen { name: source.name(), width, height };
                writer.write_all(&frames::control(&screen)).await?;
                view.pace(epoch, sequence, WINDOW);
                // A new capture knows no mark.
                if let Some(awaited) = &mut awaited {
                    awaited.ask_again(view);
                }
            }
            Event::Frame(frame) if awaiting_key && !frame.key => view.pace(epoch, frame.sequence, WINDOW),
            Event::Frame(frame) => {
                awaiting_key = false;
                let head = frames::head(H264_FRAME, frame.data.len());
                writer.write_all(&head).await?;
                writer.write_all(&frame.data).await?;
                view.pace(epoch, frame.sequence, WINDOW);
                if let Some(shown) = awaited.take_if(|awaited| awaited.picture <= frame.mark) {
                    writer.write_all(&frames::control(&SurfaceMessage::Reached { mark: shown.mark })).await?;
                }
            }
            // The stream tries again by itself.
            Event::Failed(reason) => {
                tracing::warn!(event = "surface.capture_failed", surface = source.name(), reason, "a surface's capture failed");
            }
            Event::Unavailable(reason) | Event::Stopped(reason) => return Ok(reason),
        }
    }
    Ok(CLOSED.to_owned())
}

/// Tells the operator why the surface is gone; one that does not read is left,
/// so that it never holds the source's program back from ending.
async fn gone(writer: &mut WriteHalf<Stream>, reason: &str) -> io::Result<()> {
    let message: Bytes = frames::control(&SurfaceMessage::Gone { reason: reason.to_owned() });
    let told = async {
        writer.write_all(&message).await?;
        writer.shutdown().await
    };
    tokio::time::timeout(GOODBYE, told).await?
}

fn refused(reason: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// The operator's messages as they arrive.
struct Reader {
    reader: ReadHalf<Stream>,
    frames: FrameSplitter,
}

impl Reader {
    /// The next message, or none once the operator ended its side.
    async fn next(&mut self) -> io::Result<Option<OperatorMessage>> {
        let mut buffer = [0; 16 * 1024];
        loop {
            if let Some(Frame { kind, payload }) = self.frames.next().map_err(refused)? {
                if kind != CONTROL_FRAME {
                    return Err(refused("an operator sends control messages alone"));
                }
                return jush_shared_types::decode_slice(&payload).map(Some).map_err(refused);
            }
            match self.reader.read(&mut buffer).await? {
                0 => return Ok(None),
                count => self.frames.push(&buffer[..count]),
            }
        }
    }
}

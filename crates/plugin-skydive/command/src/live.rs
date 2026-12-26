//! A task's window: one invocation of `skydive.live` per page that shows it.
//!
//! The page sees the picture Skydive gets, where Skydive last acted, and the
//! task's texts and state. While the stream is not looked at, the view sends
//! nothing. The picture always comes as the stream's video, coded from the
//! screen's last picture, whether a connection works on the task or its file
//! was read, so every state shows it the same way.
//!
//! The window takes no input: the screen has a window of its own.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::sync::watch;
use tokio_util::{
    sync::CancellationToken,
    task::{AbortOnDropHandle, TaskTracker},
};

use jush_command_package_skydive_protocol::{
    live::{LiveModuleMessage, LiveViewerMessage, PICTURE_FAILED},
    skydive::Task,
};
use jush_command_protocol::{CommandError, Completion};
use jush_command_sdk::{InvocationContext, ResidentError};
use jush_live_view::{
    delivery::Delivery,
    stream::{Capture, CaptureEvent, Change, Event, Source, StartError, StreamHandle, StreamView},
    viewer::{FromPage, Shares, even, read, share},
    writer::Writer,
};
use jush_live_view_coding::{Picture, PictureCapture};
use jush_live_view_protocol::{LiveActivity, LiveKeyframe, SourceId};
use jush_shared_openh264::Codec;

use crate::tasks::{Open, Tasks, now};

/// How long the writer may take to deliver what is queued when a view ends.
const FLUSH: Duration = Duration::from_secs(2);

/// A task's pictures' own size, which the marks' points are in.
type Layout = (u32, u32);
type Watch = Arc<StreamHandle<Layout>>;

/// The streams of the tasks that are looked at, one per task, shared by its
/// viewers.
#[derive(Default)]
pub struct Hub {
    streams: Mutex<HashMap<(String, u64), (Watch, Shares)>>,
    viewers: AtomicU64,
    running: TaskTracker,
}

fn key(open: &Open) -> (String, u64) {
    (open.conversation.clone(), open.id.number())
}

impl Hub {
    fn join(&self, tasks: &Tasks, open: &Arc<Open>, viewer: u64, delivery: &mut Delivery) -> Joined {
        let mut streams = self.streams.lock().expect("the streams are intact");
        let (handle, shares) = streams
            .entry(key(open))
            .or_insert_with(|| {
                let shares = Shares::default();
                let source = TaskSource {
                    open: open.clone(),
                    picture: open.picture(),
                    shares: shares.clone(),
                    codec: tasks.codec().clone(),
                };
                let handle = StreamHandle::start(source, &self.running);
                // A picture needs no sizing for its viewers.
                handle.ready();
                (Arc::new(handle), shares)
            })
            .clone();
        delivery.rewatch();
        let stream = handle.join(viewer);
        if let Some((bitrate, fps, scale)) = delivery.applied() {
            stream.encoding(bitrate, fps, scale);
        }
        Joined { handle, shares, stream, picture: open.picture(), pixels: None }
    }

    fn leave(&self, open: &Open, joined: &Joined, viewer: u64) {
        joined.shares.leave(viewer);
        joined.handle.leave(viewer);
        let mut streams = self.streams.lock().expect("the streams are intact");
        if joined.handle.is_empty() {
            streams.remove(&key(open));
        }
    }

    /// Whether a window shows `open` to someone now.
    pub fn is_looked_at(&self, open: &Open) -> bool {
        self.streams.lock().expect("the streams are intact").contains_key(&key(open))
    }

    pub async fn close(&self) {
        self.streams.lock().expect("the streams are intact").clear();
        self.running.close();
        self.running.wait().await;
    }
}

/// A viewer's place in a task's stream.
struct Joined {
    handle: Watch,
    shares: Shares,
    stream: StreamView<Layout>,
    picture: watch::Receiver<Option<Arc<Picture>>>,
    /// The picture's size as the viewer's share of it was last told.
    pixels: Option<Layout>,
}

impl Joined {
    /// The stream's next event, or that the picture has another size.
    async fn next(&mut self) -> Heard {
        let told = self.pixels;
        tokio::select! {
            event = self.stream.events.recv() => Heard::Event(event),
            // The sender lives as long as the task.
            Ok(picture) = self.picture.wait_for(|picture| size(picture) != told) => {
                self.pixels = size(&picture);
                Heard::Resized
            }
        }
    }

    /// Viewer `viewer` shows the picture at `shown` device pixels.
    fn fit(&self, viewer: u64, shown: Option<(u32, u32)>) {
        if let (Some(shown), Some(pixels)) = (shown, self.pixels) {
            self.shares.show(viewer, share(shown, pixels));
        }
    }
}

/// What a viewer hears of the stream it joined.
enum Heard {
    Event(Option<Event<Layout>>),
    Resized,
}

/// A task as a source of pictures.
struct TaskSource {
    open: Arc<Open>,
    picture: watch::Receiver<Option<Arc<Picture>>>,
    shares: Shares,
    codec: Arc<dyn Codec>,
}

fn size(picture: &Option<Arc<Picture>>) -> Option<Layout> {
    picture.as_ref().map(|picture| (picture.width, picture.height))
}

impl Drop for TaskSource {
    fn drop(&mut self) {
        // This was the window's hold on the picture.
        self.picture = watch::channel(None).1;
        self.open.rest();
    }
}

impl Source for TaskSource {
    type Capture = TaskCapture;
    type Layout = Layout;

    fn name(&self) -> String {
        format!("{} ({})", self.open.id.as_str(), self.open.conversation)
    }

    fn ended(&self) -> CancellationToken {
        self.open.released.clone()
    }

    fn layout(&mut self, scale: f64) -> (Layout, (u32, u32)) {
        let (width, height) = size(&self.picture.borrow()).unwrap_or((2, 2));
        let scale = scale * self.shares.largest().unwrap_or(1.0);
        ((width, height), (even(width, scale), even(height, scale)))
    }

    /// Once there is a picture, and a viewer said how large it shows it.
    fn capturable(&mut self) -> bool {
        self.picture.borrow().is_some() && self.shares.largest().is_some()
    }

    fn changed(&mut self, _stopped: bool) -> impl Future<Output = Change> + Send {
        let mut picture = self.picture.clone();
        let mut shares = self.shares.subscribe();
        let released = self.open.released.clone();
        async move {
            let before = size(&picture.borrow_and_update());
            shares.borrow_and_update();
            tokio::select! {
                () = released.cancelled() => Change::Gone,
                // Pictures of one size follow each other in one capture.
                changed = picture.wait_for(|picture| size(picture) != before) => match changed {
                    Ok(_) => Change::Layout,
                    Err(_) => Change::Gone,
                },
                // The sender lives as long as the source.
                _ = shares.changed() => Change::Layout,
            }
        }
    }

    fn start(
        &mut self,
        size: (u32, u32),
        fps: u32,
        bitrate: u32,
        stop: &CancellationToken,
    ) -> impl Future<Output = Result<Option<TaskCapture>, StartError>> + Send {
        let codec = self.codec.clone();
        let mut picture = self.picture.clone();
        let stop = stop.clone();
        async move {
            let load = tokio::select! {
                () = stop.cancelled() => return Ok(None),
                load = codec.library() => load.map_err(|error| StartError::Unavailable(error.to_string()))?,
            };
            let (capture, shown) = PictureCapture::start(load, size, fps, bitrate);
            let feeding = tokio::spawn(async move {
                loop {
                    let now = picture.borrow_and_update().clone();
                    if let Some(now) = now {
                        shown.picture(now);
                    }
                    if picture.changed().await.is_err() {
                        return;
                    }
                }
            });
            Ok(Some(TaskCapture { capture, _feeding: AbortOnDropHandle::new(feeding) }))
        }
    }

    // A capture shows the picture as it is when it starts.
    fn redraw(&self) {}
}

struct TaskCapture {
    capture: PictureCapture,
    _feeding: AbortOnDropHandle<()>,
}

impl Capture for TaskCapture {
    fn next(&mut self) -> impl Future<Output = Option<CaptureEvent>> + Send {
        self.capture.next()
    }

    fn ack(&self, sequence: u32, window: u32) {
        self.capture.ack(sequence, window);
    }

    fn key_frame(&self) {
        self.capture.key_frame();
    }

    fn encoding(&self, bitrate: u32, fps: u32) {
        self.capture.encoding(bitrate, fps);
    }

    fn repeat(&self) {
        self.capture.repeat();
    }

    fn mark(&self, mark: u32) {
        self.capture.mark(mark);
    }
}

/// Serves one task's stream of a conversation's page.
pub async fn serve(tasks: Arc<Tasks>, hub: Arc<Hub>, context: InvocationContext) -> Result<Completion, ResidentError> {
    let (writer, writing) = Writer::<LiveModuleMessage>::start(context.output.clone());
    // Nothing is sent before the stream is looked at.
    writer.silent(true);
    let result = view(&tasks, &hub, &writer, context).await;
    drop(writer);
    let _flushed = tokio::time::timeout(FLUSH, writing).await;
    match result {
        Ok(()) => Ok(Completion { exit_code: 0, error: None }),
        Err(None) => Err(ResidentError::Cancelled),
        Err(Some(message)) => {
            Ok(Completion { exit_code: 2, error: Some(CommandError { code: "invalid_input".into(), message }) })
        }
    }
}

/// The view itself; `Err(None)` when it was cancelled, `Err(Some(_))` when
/// the page broke the protocol.
async fn view(
    tasks: &Tasks,
    hub: &Hub,
    writer: &Writer<LiveModuleMessage>,
    context: InvocationContext,
) -> Result<(), Option<String>> {
    let InvocationContext { request, input, cancellation, .. } = context;
    let (mut inbound, _reading) = read::<LiveViewerMessage>(input);
    let id = tokio::select! {
        () = cancellation.cancelled() => return Err(None),
        first = inbound.recv() => match first.transpose().map_err(Some)? {
            Some(FromPage::Message(LiveViewerMessage::Hello { task })) => task,
            Some(_) => return Err(Some("a view starts with hello".into())),
            None => return Ok(()),
        },
    };
    let Ok(open) = tasks.get(&request.context.conversation, &id) else {
        writer.control(&LiveModuleMessage::Gone {}).await;
        return Ok(());
    };
    let viewer = hub.viewers.fetch_add(1, Ordering::Relaxed);
    let source = SourceId::try_from(id.as_str()).expect("a task's id fits a picture's source");
    let mut task = open.task();
    let mut activity = open.activity().subscribe();
    let mut delivery = Delivery::new();
    let mut joined: Option<Joined> = None;
    // The size the window shows the picture at, once it said it.
    let mut shown: Option<(u32, u32)> = None;
    let result = loop {
        let due = delivery.due();
        let looked = joined.is_some();
        let heard = async {
            match joined.as_mut() {
                Some(joined) => joined.next().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = cancellation.cancelled() => break Err(None),
            () = open.released.cancelled() => {
                writer.control(&LiveModuleMessage::Gone {}).await;
                break Ok(());
            }
            message = inbound.recv() => match message.transpose() {
                Err(error) => break Err(Some(error)),
                Ok(None) => break Ok(()),
                Ok(Some(FromPage::Acks(acks))) => delivery.acknowledged(&acks, stream(&joined)),
                Ok(Some(FromPage::Message(message))) => match message {
                    LiveViewerMessage::Hello { .. } => break Err(Some("a view says hello once".into())),
                    LiveViewerMessage::Looked { looked: true } => {
                        if joined.is_none() {
                            writer.silent(false);
                            joined = Some(hub.join(tasks, &open, viewer, &mut delivery));
                            let now = task.borrow_and_update().clone();
                            say(writer, now).await;
                            let mark = *activity.borrow_and_update();
                            writer.control(&LiveModuleMessage::Activity { activity: mark }).await;
                            open.show_picture().await;
                        }
                    }
                    LiveViewerMessage::Looked { looked: false } => {
                        if let Some(left) = joined.take() {
                            hub.leave(&open, &left, viewer);
                            delivery.rewatch();
                            writer.silent(true);
                        }
                    }
                    LiveViewerMessage::Keyframe(LiveKeyframe { generation }) => delivery.key_frame(generation, stream(&joined)),
                    LiveViewerMessage::Shown { width, height } => {
                        shown = Some((width, height));
                        if let Some(joined) = &joined {
                            joined.fit(viewer, shown);
                        }
                    }
                },
            },
            changed = task.changed(), if looked => {
                // The sender lives as long as the task.
                if changed.is_ok() {
                    let now = task.borrow_and_update().clone();
                    say(writer, now).await;
                }
            }
            changed = activity.changed(), if looked => {
                if changed.is_ok() {
                    let mark: LiveActivity = *activity.borrow_and_update();
                    writer.control(&LiveModuleMessage::Activity { activity: mark }).await;
                }
            }
            heard = heard => match heard {
                Heard::Event(Some(event)) => picture(event, &source, &joined, &mut delivery, writer).await,
                // The stream ended with the task, or with this program.
                Heard::Event(None) => break Ok(()),
                Heard::Resized => {
                    if let Some(joined) = &joined {
                        joined.fit(viewer, shown);
                    }
                }
            },
            () = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                delivery.release(writer);
            }
        }
    };
    if let Some(left) = joined.take() {
        hub.leave(&open, &left, viewer);
    }
    result
}

fn stream(joined: &Option<Joined>) -> Option<&StreamView<Layout>> {
    joined.as_ref().map(|joined| &joined.stream)
}

async fn say(writer: &Writer<LiveModuleMessage>, task: Task) {
    writer.control(&LiveModuleMessage::Task { task, now: now() }).await;
}

async fn picture(
    event: Event<Layout>,
    source: &SourceId,
    joined: &Option<Joined>,
    delivery: &mut Delivery,
    writer: &Writer<LiveModuleMessage>,
) {
    match event {
        Event::Restart { epoch, width, height, layout: (picture_width, picture_height), scale, sequence } => {
            let generation = delivery.restart(epoch, width, height, scale, sequence, stream(joined));
            writer
                .control(&LiveModuleMessage::Stream { generation, width, height, picture_width, picture_height })
                .await;
        }
        Event::Frame(frame) => delivery.frame(source, &frame, stream(joined)),
        Event::Unavailable(reason) | Event::Failed(reason) | Event::Stopped(reason) => {
            writer.notice(PICTURE_FAILED, &reason).await;
        }
    }
}

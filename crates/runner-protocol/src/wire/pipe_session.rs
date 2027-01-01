//! One hop of a resumable pipe. Each connection owns only its lane and
//! incomplete messages. The pipe owns the numbers and the replay window.
//!
//!   producer -> PipeSend -- numbered frames --> PipeReceive -> one item
//!                        <- ack and grant -----                handoff
//!
//! Only the owner of the handoff advances `received`. Acknowledging an
//! item doesn't grant space for another: grants spend the receiver's budget.
//! A replacement uses the existing reservations, not a second window.

use std::io;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bytes::Bytes;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;

use super::{LaneControl, PipeFrame, PipeProbe, PipeSink, Read, Session};

// About 64 MiB across all users, directions and paths in this process.
// Reserve capacity, not allocations. A single window grows no larger than
// the replay kept for one direct stream (about 8 MiB).
const TOTAL: usize = 1024;
const INITIAL: usize = super::PIPE_LANE_CREDIT as usize;
const MAX: usize = 8 * 1024 * 1024 / super::PIPE_DATA_BYTES;
static POOL: Mutex<Pool> = Mutex::new(Pool { used: 0, ends: 0 });

struct Pool {
    used: usize,
    ends: usize,
}

/// An end reserves one frame to make progress, plus its fixed handoffs,
/// before dispatch. Extra frames are loans, repaid as traffic is confirmed.
pub struct PipeBuffers {
    fixed: usize,
    window: usize,
    held: Arc<Held>,
}

#[derive(Default)]
struct Held {
    count: AtomicUsize,
    detached: AtomicBool,
    released: Notify,
}

/// The socket scheduler or direct transport can still own a slice after
/// its producer stopped. Release the charge with the last slice, not on
/// acknowledgment or when a replacement takes over.
struct Charged {
    allocation: Bytes,
    held: Arc<Held>,
}

impl AsRef<[u8]> for Charged {
    fn as_ref(&self) -> &[u8] { &self.allocation }
}

impl Drop for Charged {
    fn drop(&mut self) {
        let mut pool = POOL.lock().expect("pipe budget");
        self.held.count.fetch_sub(1, Ordering::Relaxed);
        if self.held.detached.load(Ordering::Relaxed) { pool.used -= 1; }
        self.held.released.notify_one();
    }
}

impl PipeBuffers {
    pub fn admit(fixed: usize) -> io::Result<Self> {
        let mut pool = POOL.lock().expect("pipe budget");
        if fixed >= TOTAL - pool.used {
            return Err(io::Error::other("not enough room for another pipe"));
        }
        pool.used += fixed + 1;
        pool.ends += 1;
        Ok(Self { fixed, window: 1, held: Arc::default() })
    }

    /// `held` includes every outstanding promise to the other end. No
    /// reader can revoke credit and no writer can evict a replay frame.
    pub fn resize(&mut self, want: usize, held: usize) -> usize {
        let mut pool = POOL.lock().expect("pipe budget");
        pool.used -= self.window;
        let share = (TOTAL / pool.ends).saturating_sub(self.fixed);
        self.window = want.min(share).min(TOTAL - pool.used).min(MAX).max(held).max(self.charged()).max(1);
        pool.used += self.window;
        self.window
    }

    pub fn charged(&self) -> usize {
        self.held.count.load(Ordering::Relaxed)
    }

    pub fn charge(&self, allocation: Bytes) -> Bytes {
        assert!(self.held.count.fetch_add(1, Ordering::Relaxed) < self.window);
        Bytes::from_owner(Charged { allocation, held: self.held.clone() })
    }
}

impl Drop for PipeBuffers {
    fn drop(&mut self) {
        let mut pool = POOL.lock().expect("pipe budget");
        self.held.detached.store(true, Ordering::Relaxed);
        pool.used -= self.fixed + self.window - self.charged();
        pool.ends -= 1;
    }
}

/// The handshake is independent of data credit and the reader's handoff.
/// A first message can be in flight before both owners have synchronized.
enum Notice {
    Opening,
    Hello(LaneControl),
    Failed(io::ErrorKind, String),
}

enum Control {
    Ack(Bytes),
    Message(LaneControl),
}

/// The socket reader never waits for a lane, including when the consumer
/// isn't reading. The credit check runs before queueing a complete frame.
pub struct LaneFeed {
    data: mpsc::Sender<Bytes>,
    control: mpsc::Sender<Control>,
    probes: watch::Sender<Option<PipeProbe>>,
    room: Arc<AtomicUsize>,
    notice: watch::Sender<Notice>,
}

impl LaneFeed {
    pub fn push(&self, bytes: Bytes) -> io::Result<()> {
        if super::session::numbered(&bytes) {
            self.room.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                .map_err(|_| invalid("pipe credit exceeded"))?;
            return enqueue(&self.data, bytes);
        }
        // Even a control naming a device fits in the space for a move.
        // Don't turn control into bulk storage.
        if bytes.len() > 1024 { return Err(invalid("oversized pipe control")); }
        let control = if let Some(message) = super::session::own(&bytes) {
            let message = rmp_serde::from_slice(message).map_err(invalid)?;
            if matches!(*self.notice.borrow(), Notice::Opening) {
                self.notice.send_replace(Notice::Hello(message));
                return Ok(());
            }
            if let LaneControl::Probe(probe) = message {
                self.probes.send_replace(Some(probe));
                return Ok(());
            }
            Control::Message(message)
        } else if matches!(*self.notice.borrow(), Notice::Opening) {
            return Err(invalid("expected a pipe handshake"));
        } else {
            Control::Ack(bytes)
        };
        enqueue(&self.control, control)
    }

    pub async fn closed(&self) {
        self.data.closed().await;
    }

    pub fn fail(&self, error: io::Error) {
        self.notice.send_replace(Notice::Failed(error.kind(), error.to_string()));
    }
}

fn enqueue<T>(queue: &mpsc::Sender<T>, message: T) -> io::Result<()> {
    queue.try_send(message).map_err(|error| match error {
        mpsc::error::TrySendError::Closed(_) => lost(),
        mpsc::error::TrySendError::Full(_) => invalid("too many pipe messages"),
    })
}

type Write = Arc<dyn Fn(Bytes) -> bool + Send + Sync>;

/// One connection-local question or observation at a time. Newer probes
/// supersede old ones. Neither a full handoff nor exhausted data credit
/// can prevent an answer.
#[derive(Clone)]
pub struct LaneProbes {
    incoming: watch::Receiver<Option<PipeProbe>>,
    write: Write,
}

impl LaneProbes {
    pub async fn next(&mut self) -> io::Result<PipeProbe> {
        self.incoming.changed().await.map_err(|_| lost())?;
        Ok(self.incoming.borrow_and_update().expect("a probe"))
    }

    pub fn send(&self, probe: PipeProbe) -> io::Result<()> {
        tell(&self.write, LaneControl::Probe(probe))
    }
}

fn tell(write: &Write, control: LaneControl) -> io::Result<()> {
    let message = rmp_serde::to_vec_named(&control).expect("a lane control encodes");
    if write(super::own_frame(message).into()) { Ok(()) } else { Err(lost()) }
}

/// A single attempt. Dropping its feed detaches even a backpressured end.
pub struct LanePort {
    data: mpsc::Receiver<Bytes>,
    control: mpsc::Receiver<Control>,
    probes: watch::Receiver<Option<PipeProbe>>,
    room: Arc<AtomicUsize>,
    notice: watch::Receiver<Notice>,
    write: Write,
}

impl LanePort {
    pub fn pair(first: bool, write: impl Fn(Bytes) -> bool + Send + Sync + 'static) -> (LaneFeed, Self) {
        let (data, reading) = mpsc::channel(MAX);
        // Even a one-message window can have one ack and grant per item,
        // plus the sink announcement.
        let (control, controls) = mpsc::channel(2 * MAX + 1);
        let (notice, state) = watch::channel(Notice::Opening);
        let room = Arc::new(AtomicUsize::new(usize::from(first)));
        let (probes, probing) = watch::channel(None);
        let feed = LaneFeed { data, control, probes, room: room.clone(), notice };
        let port = Self { data: reading, control: controls, probes: probing, room, notice: state, write: Arc::new(write) };
        (feed, port)
    }

    pub fn detached(&self) -> impl Future<Output = io::Error> + Send + 'static {
        let mut state = self.notice.clone();
        async move {
            let _ = state.wait_for(|notice| matches!(notice, Notice::Failed(..))).await;
            match &*state.borrow() {
                Notice::Failed(kind, reason) => io::Error::new(*kind, reason.clone()),
                _ => lost(),
            }
        }
    }

    fn write(&self, bytes: Bytes) -> io::Result<()> {
        if (self.write)(bytes) { Ok(()) } else { Err(lost()) }
    }

    pub fn tell(&self, control: LaneControl) -> io::Result<()> {
        tell(&self.write, control)
    }

    pub fn probes(&self) -> LaneProbes {
        LaneProbes { incoming: self.probes.clone(), write: self.write.clone() }
    }

    pub fn hello(&self) -> impl Future<Output = io::Result<LaneControl>> + Send + 'static {
        let mut state = self.notice.clone();
        async move {
            let notice = state.wait_for(|notice| !matches!(notice, Notice::Opening)).await.map_err(|_| lost())?;
            match &*notice {
                Notice::Hello(hello) => Ok(hello.clone()),
                Notice::Failed(kind, reason) => Err(io::Error::new(*kind, reason.clone())),
                Notice::Opening => unreachable!(),
            }
        }
    }
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the pipe connection ended")
}

impl Session {
    /// The same numbered reader serves dedicated call output sockets and
    /// the shared pipe connection. Only a complete frame enters a handoff.
    pub fn read_pipe(&mut self, mut bytes: Bytes) -> io::Result<Option<PipeFrame>> {
        match self.read(&bytes).map_err(invalid)? {
            Read::Own(_) | Read::Duplicate | Read::Ack => Ok(None),
            Read::Skipped => {
                self.handled();
                Ok(None)
            }
            Read::Message(_) => {
                let message = bytes.split_off(super::NUMBERED_HEAD_BYTES);
                drop(bytes);
                super::decode_message(message).map(Some).map_err(invalid)
            }
        }
    }

    pub fn ack_timer(&self) -> impl Future<Output = ()> + Send + 'static {
        let due = self.ack_due();
        async move {
            match due {
                Some(due) => tokio::time::sleep_until(due).await,
                None => std::future::pending().await,
            }
        }
    }
}

pub struct PipeSend {
    session: Session,
    room: PipeBuffers,
    through: u64,
    cursor: u64,
    ended: bool,
    pub replayed_bytes: u64,
}

impl PipeSend {
    pub fn new(room: PipeBuffers) -> Self {
        Self { session: Session::new(), room, through: 0, cursor: 0, ended: false, replayed_bytes: 0 }
    }

    pub fn resume(&mut self, received: u64, through: u64) -> io::Result<()> {
        if !self.session.accepts(received) || through < received || through - received > MAX as u64
            || (through == received && (!self.ended || received != self.session.sent()))
        {
            return Err(invalid("invalid pipe resume position"));
        }
        self.session.resume(received).map_err(invalid)?;
        self.cursor = received;
        self.through = through;
        if self.ended { self.room.resize(1, self.session.unconfirmed()); }
        Ok(())
    }

    /// Only a brand-new source can use the one reserved item before the
    /// answer arrives. Don't replay that item on this same connection.
    pub fn first(&mut self, port: &LanePort, frame: PipeFrame) -> io::Result<()> {
        if self.session.sent() != 0 { return Err(invalid("pipe already started")); }
        self.transmit(port, frame)
    }

    pub fn opened(&mut self, received: u64, through: u64) -> io::Result<()> {
        if received != 0 || through < self.session.sent() { return Err(invalid("wrong initial pipe position")); }
        self.resume(received, through)?;
        self.cursor = self.session.sent();
        Ok(())
    }

    fn transmit(&mut self, port: &LanePort, frame: PipeFrame) -> io::Result<()> {
        self.ended = matches!(frame, PipeFrame::End { .. });
        self.cursor = self.cursor.checked_add(1).ok_or_else(|| invalid("pipe sequence overflow"))?;
        let bytes = self.session.stamp_pipe(frame, &self.room).ok_or_else(|| invalid("invalid pipe frame"))?;
        if self.ended { self.room.resize(1, self.session.unconfirmed()); }
        port.write(bytes)
    }

    pub fn confirmed_end(&self) -> bool {
        self.ended && self.session.unconfirmed() == 0
    }

    /// Called with a cancel-safe read from the surviving handoff. Don't
    /// poll it until both the receiver and the replay log have room.
    pub async fn advance(
        &mut self,
        port: &mut LanePort,
        next: impl Future<Output = io::Result<PipeFrame>>,
        sinks: Option<&watch::Sender<Option<PipeSink>>>,
    ) -> io::Result<()> {
        if self.cursor < self.through && self.cursor < self.session.sent() {
            let frame = self.session.pipe_replay(self.cursor).ok_or_else(|| invalid("pipe replay gap"))?;
            let data = super::pipe_frames::data_bytes(&frame[super::NUMBERED_HEAD_BYTES..]);
            port.write(frame)?;
            self.replayed_bytes = self.replayed_bytes.saturating_add(data);
            self.cursor += 1;
            return Ok(());
        }
        let held = self.session.unconfirmed();
        let confirmed = self.session.confirmed();
        let want = if self.ended { 1 } else { (self.through - confirmed) as usize };
        let size = self.room.resize(want, held);
        let charged = self.room.charged();
        let writable = !self.ended && self.cursor < self.through && charged < size;
        tokio::select! {
            message = port.control.recv() => {
                match message.ok_or_else(lost)? {
                    Control::Ack(bytes) if matches!(self.session.read(&bytes).map_err(invalid)?, Read::Ack) => {
                        if self.ended { self.room.resize(1, self.session.unconfirmed()); }
                        if self.session.confirmed() > self.cursor {
                            return Err(invalid("pipe acknowledgment ahead of this connection"));
                        }
                    }
                    Control::Message(message) => match message {
                        LaneControl::Grant { through } => {
                            let confirmed = self.session.confirmed();
                            if through < self.through || through - confirmed > MAX as u64 {
                                return Err(invalid("invalid pipe grant"));
                            }
                            self.through = through;
                        }
                        LaneControl::Sink(sink) if sinks.is_some() => {
                            sinks.expect("a source").send_replace(Some(sink));
                        }
                        _ => return Err(invalid("unexpected pipe control")),
                    },
                    _ => return Err(invalid("unexpected message to a pipe writer")),
                }
                Ok(())
            }
            () = self.room.held.released.notified(), if charged > held => Ok(()),
            frame = next, if writable => self.transmit(port, frame?),
        }
    }
}

pub struct PipeReceive {
    session: Session,
    room: PipeBuffers,
    through: u64,
    target: usize,
    batch: Option<usize>,
    since: u64,
    started: Instant,
    ended: bool,
}

impl PipeReceive {
    pub fn new(room: PipeBuffers) -> Self {
        Self {
            session: Session::new(), room, through: 0, target: INITIAL, batch: None, since: 0,
            started: Instant::now(), ended: false,
        }
    }

    /// A short-lived pipe for one batch would spend most of each batch
    /// doubling its credit. After the first prompt half-window, ask for
    /// its useful size in full frames. This is a hint, not a reservation:
    /// `resize` still limits every grant to the available fair share.
    pub fn for_batch(mut self, bytes: u64) -> Self {
        let frames = bytes.div_ceil(super::PIPE_DATA_BYTES as u64);
        self.batch = Some(frames.clamp(INITIAL as u64, MAX as u64) as usize);
        self
    }

    pub fn ended(&self) -> bool { self.ended }

    pub fn attach(&mut self, port: &LanePort, first: bool) -> io::Result<(u64, u64)> {
        self.session.read_again();
        let received = self.session.received();
        self.through = received;
        self.grant(port, usize::from(first))?;
        Ok((received, self.through))
    }

    fn grant(&mut self, port: &LanePort, first: usize) -> io::Result<()> {
        let received = self.session.received();
        let held = (self.through - received) as usize;
        let size = self.room.resize(if self.ended { 1 } else { self.target }, held);
        if !self.ended {
            self.through = received.checked_add(size as u64).ok_or_else(|| invalid("pipe grant overflow"))?;
            port.room.fetch_add(size - held - first, Ordering::Release);
        }
        Ok(())
    }

    /// The caller transfers the returned frame and the reservation together
    /// and calls `handled` without an intervening await. During a takeover a
    /// canceled wait needs no cursor repair: it committed nothing.
    pub async fn next<T>(
        &mut self,
        port: &mut LanePort,
        reserve: impl Future<Output = io::Result<T>>,
    ) -> io::Result<(PipeFrame, T)> {
        let (bytes, permit) = {
            let take = async {
                let permit = reserve.await?;
                let bytes = port.data.recv().await.ok_or_else(lost)?;
                Ok::<_, io::Error>((bytes, permit))
            };
            tokio::pin!(take);
            loop {
                tokio::select! {
                    result = &mut take => break result?,
                    control = port.control.recv() => return Err(if control.is_some() {
                        invalid("unexpected message to a pipe reader")
                    } else { lost() }),
                    () = self.session.ack_timer() => {
                        if let Some(ack) = self.session.ack_frame() {
                            if !(port.write)(ack.into()) { return Err(lost()); }
                        }
                        continue;
                    }
                };
            }
        };
        if self.ended || self.session.received() >= self.through {
            return Err(invalid("message after pipe end or beyond credit"));
        }
        let frame = self.session.read_pipe(bytes)?.ok_or_else(|| invalid("expected a numbered pipe message"))?;
        if matches!(frame, PipeFrame::Idle | PipeFrame::End { at: None, .. }) {
            return Err(invalid("missing pipe position"));
        }
        self.ended = matches!(frame, PipeFrame::End { .. });
        if self.ended {
            port.room.store(0, Ordering::Release);
            if !port.data.is_empty() { return Err(invalid("data after the pipe end")); }
        }
        Ok((frame, permit))
    }

    pub fn handled(&mut self, port: &LanePort) -> io::Result<()> {
        self.session.handled();
        let received = self.session.received();
        if self.ended {
            // No more credit is spendable. Return the loan before trying
            // the final ack, which can fail or be lost in flight.
            self.through = received;
            self.room.resize(1, 0);
        }
        let remaining = self.through - received;
        if self.ended || remaining <= (self.room.window / 2) as u64 {
            if let Some(ack) = self.session.ack_frame() {
                port.write(ack.into())?;
            }
            if self.ended { return Ok(()); }
            // Grow only for a consumer that drains a window promptly. A
            // slow one returns its loans instead of retaining an idle peak.
            let sample = if self.batch.is_some() { self.target / 2 } else { self.target };
            if received - self.since >= sample as u64 {
                self.target = if self.started.elapsed() <= std::time::Duration::from_secs(1) {
                    self.batch.unwrap_or((self.target * 2).min(MAX))
                } else {
                    INITIAL
                };
                self.since = received;
                self.started = Instant::now();
            }
            let before = self.through;
            self.grant(port, 0)?;
            if self.through > before {
                port.tell(LaneControl::Grant { through: self.through })?;
            }
        }
        Ok(())
    }
}

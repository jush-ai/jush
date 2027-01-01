//! A pipe between two devices on the pair's direct channel
//! (`crates/runner-protocol/src/wire/pipe_frames.rs`): the source moves its
//! bytes there once the pair's peer is connected, and back to the relay when
//! the channel goes; the sink follows each move. No byte is lost or repeated.
//!
//! ```text
//! source                          relay                        sink
//!   0..N        ------------------------------------------->   0..N
//!   move{direct, at: N}  ------------------------------------>  waits for the
//!   N..M        ========== direct channel ==================>  channel
//!   channel gone; G = what the sink said it took
//!   move{relay, at: G}   ------------------------------------>  drops G..M
//!   G..         ------------------------------------------->   G..
//! ```
//!
//! The source keeps encoded bytes until the sink's reader takes them. A
//! direct total or a fresh observation through both lanes (`super::watchdog`)
//! can release them. The source drops the old channel before replay; the
//! sink discards any overlap before decoding. The end always goes by relay.
//!
//! The pairs are the runner's ([`PipePairs`]): this crate knows no peer, only
//! channels that carry bytes.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use bytes::Bytes;
use jush_runner_protocol::pairs::PairRoute;
use jush_runner_protocol::wire::{PipeBuffers, PipeFrame, PipePath, PipeReading};
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use futures_util::StreamExt as _;
use tokio::sync::watch;
use tokio::time::Instant;

use super::watchdog;

/// The runner's pairs with the other runners of the user, as pipes use them
/// (`crates/runner-direct/src/pairs.rs`).
pub trait PipePairs: Send + Sync + 'static {
    /// A pipe's place among the connections of this runner's pair with the
    /// runner of `device`, which starts on the relay and may move as
    /// `route` lets it. It keeps the pair's peer up, and has a failed one
    /// tried again, while it lives.
    fn relay(&self, device: String, route: PairRoute) -> BoxFuture<'static, Box<dyn PairPlace>>;
    /// The channel the runner of `device` opens for pipe `pipe`'s bytes from
    /// `at` on, whose sink this runner is, once it arrives; none once this
    /// runner's pairs ended. A channel from an earlier move, which its source
    /// left, is not it.
    fn accept(&self, device: String, pipe: String, at: u64, generation: u64) -> BoxFuture<'static, Option<Box<dyn SinkChannel>>>;
}

/// The pairs of the runner's connection to the backend now, none between
/// two connections.
pub type CurrentPairs = watch::Receiver<Option<std::sync::Arc<dyn PipePairs>>>;

/// A pipe's place among its pair's connections.
pub trait PairPlace: Send + Sync {
    /// Resolves once the pair's peer is connected and has room for the pipe,
    /// which then counts as direct; false once the pairs ended. The source
    /// keeps the future until it resolves: one dropped after the peer had room
    /// would leave the pipe counted direct on the relay.
    fn ready(&self) -> BoxFuture<'static, bool>;
    /// Opens a channel for pipe `pipe`'s bytes from `at` on, on the peer
    /// [`PairPlace::ready`] found; none when it could not, which puts the
    /// pipe back on the relay.
    fn open(&self, pipe: String, at: u64, generation: u64) -> BoxFuture<'_, Option<Box<dyn SourceChannel>>>;
    /// The pipe's channel went: it is on the relay.
    fn relayed(&self);
}

/// A channel of a pair's peer that carries a pipe's bytes, at the pipe's source.
/// Dropped before [`SourceChannel::end`], it tells the sink that it failed.
pub trait SourceChannel: Send + Sync {
    /// Time without byte progress before checking this peer.
    fn stall_after(&self) -> Duration;
    /// Whether the peer answered a datagram during the shared round.
    fn probe(&self, span: Duration) -> BoxFuture<'static, bool>;
    /// Sends `bytes` as the channel's window lets it; false once it went.
    fn send(&self, bytes: Bytes) -> BoxFuture<'_, bool>;
    /// Says that the source sent everything; false once it went.
    fn end(&self) -> BoxFuture<'_, bool>;
    /// The bytes the sink took, from the channel's first.
    fn taken(&self) -> watch::Receiver<u64>;
    /// Resolves once the channel went.
    fn gone(&self) -> BoxFuture<'_, ()>;
}

/// A channel of a pair's peer that carries a pipe's bytes, at the pipe's sink.
pub trait SinkChannel: Send + Sync {
    /// The pipe's byte its first byte is, as its header says.
    fn at(&self) -> u64;
    /// The source's next bytes, or its end; none once the channel went.
    fn receive(&mut self) -> BoxFuture<'_, Option<Carried>>;
    /// The sink's reader took `bytes`, which the channel tells its source.
    fn took(&self, bytes: usize);
}

/// What a pipe's channel carries.
#[derive(Debug, PartialEq, Eq)]
pub enum Carried {
    Bytes(Bytes),
    /// The source sent everything it sends on the channel.
    End,
}

/// What a pipe's relay leg carries to its sink, besides its end.
#[derive(Debug, PartialEq, Eq)]
pub enum Relayed {
    Bytes(Bytes),
    /// The bytes from `at` on come over `to`; `source` is the source's
    /// device, as the backend names it.
    Moved { to: PipePath, at: u64, generation: u64, source: String },
    End(u64),
}

impl Relayed {
    pub(super) fn from_frame(frame: PipeFrame) -> io::Result<Self> {
        match frame {
            PipeFrame::Data(bytes) => Ok(Self::Bytes(bytes)),
            PipeFrame::Moved { to, at, generation, source } => Ok(Self::Moved { to, at, generation, source }),
            PipeFrame::End { result: Err(reason), .. } => Err(io::Error::other(reason)),
            PipeFrame::End { result: Ok(()), at: Some(at) } => Ok(Self::End(at)),
            _ => Err(invalid("missing pipe end position".into())),
        }
    }
}

/// The bytes the source keeps on the channel until the sink took them.
struct Unconfirmed {
    /// The pipe's byte the channel's first is.
    base: u64,
    /// The pipe's byte the first kept one is.
    from: u64,
    kept: VecDeque<Bytes>,
}

impl Unconfirmed {
    fn new(base: u64) -> Self {
        Self {
            base,
            from: base,
            kept: VecDeque::new(),
        }
    }

    fn keep(&mut self, bytes: Bytes) {
        self.kept.push_back(bytes);
    }

    fn release(&mut self, confirmed: u64) {
        while let Some(front) = self.kept.front_mut() {
            let end = self.from + front.len() as u64;
            if end <= confirmed {
                self.from = end;
                self.kept.pop_front();
            } else {
                if confirmed > self.from {
                    let cut = (confirmed - self.from) as usize;
                    *front = front.slice(cut..);
                    self.from = confirmed;
                }
                break;
            }
        }
    }

    /// Where the pipe moves back to the relay, and the bytes it sends there
    /// again.
    fn take(self) -> (u64, VecDeque<Bytes>) {
        (self.from, self.kept)
    }
}

/// The most bytes a source sends on a channel before the sink took the first.
/// A sink comes to the channel only once its reader took everything the relay
/// brought, and a channel it does not come to in time closes: what was sent
/// there goes again on the relay, so it is kept to little.
const BEFORE_TAKEN: u64 = 256 * 1024;

/// A pipe's source on its direct channel. A blocked QUIC write borrows
/// only the channel. Its confirmations and watchdog must keep running.
pub(crate) struct DirectSource {
    channel: Box<dyn SourceChannel>,
    pending: Pending,
    room: PipeBuffers,
}

struct Pending {
    taken: watch::Receiver<u64>,
    /// Totals on the direct stream must be monotonic in their own right.
    /// A fresh relay observation can be ahead of a delayed direct total.
    last_taken: u64,
    sent: u64,
    bytes: Unconfirmed,
    monitored: Option<(CurrentPairs, watchdog::Watchdog)>,
}

pub(crate) struct LeftChannel {
    pub(crate) at: u64,
    pub(crate) again: VecDeque<Bytes>,
    /// A producer item that never entered the direct window is new data,
    /// not part of its replay.
    pub(crate) unsent: Option<Bytes>,
    pub(crate) cause: Option<&'static str>,
    pub(crate) invalid: bool,
}

#[derive(Clone, Copy)]
enum Stop {
    Invalid,
    Control,
    Left(&'static str),
}

impl Pending {
    fn confirm(&mut self, total: u64) -> Result<(), Stop> {
        if total > self.sent { return Err(Stop::Invalid); }
        let at = self.bytes.base.checked_add(total).ok_or(Stop::Invalid)?;
        if at <= self.bytes.from { return Ok(()); }
        self.bytes.release(at);
        if let Some((_, watchdog)) = &mut self.monitored { watchdog.progress(); }
        Ok(())
    }

    fn direct(&mut self) -> Result<(), Stop> {
        let total = *self.taken.borrow_and_update();
        if total < self.last_taken { return Err(Stop::Invalid); }
        self.last_taken = total;
        self.confirm(total)
    }

    fn fenced(&self) -> bool {
        self.monitored.as_ref().is_some_and(|(pairs, _)| pairs.has_changed().unwrap_or(true))
    }

    async fn progress(&mut self, channel: &dyn SourceChannel, blocked: bool) -> Result<(), Stop> {
        let offered = self.bytes.base + self.sent;
        let check = async {
            let Some((pairs, watchdog)) = &mut self.monitored else { return std::future::pending().await };
            tokio::select! {
                biased;
                _ = pairs.changed() => Err(Stop::Control),
                decision = watchdog.wait(channel, self.bytes.from, offered, blocked) => Ok(decision),
            }
        };
        let decision = tokio::select! {
            biased;
            changed = self.taken.changed() => {
                if self.fenced() { return Err(Stop::Control); }
                changed.map_err(|_| Stop::Left("channel_closed"))?;
                return self.direct();
            }
            () = channel.gone() => return Err(Stop::Left("channel_closed")),
            decision = check => decision?,
        };
        if decision.at < self.bytes.from { return Ok(()); }
        self.confirm(decision.at - self.bytes.base)?;
        match decision.leave {
            Some(cause) => Err(Stop::Left(cause)),
            None => Ok(()),
        }
    }

    /// Never restart a partially completed write after a new total. Only
    /// leaving the channel can cancel it, with all its bytes still covered.
    async fn write(&mut self, channel: &dyn SourceChannel, mut write: BoxFuture<'_, bool>) -> Result<(), Stop> {
        loop {
            if self.fenced() { return Err(Stop::Control); }
            tokio::select! {
                biased;
                sent = &mut write => return sent.then_some(()).ok_or(Stop::Left("channel_closed")),
                result = self.progress(channel, true) => result?,
            }
        }
    }
}

impl DirectSource {
    pub(super) fn new(
        channel: Box<dyn SourceChannel>, at: u64, room: PipeBuffers, generation: u64,
        pairs: CurrentPairs, probes: Option<watchdog::Relay>,
    ) -> Self {
        let pending = Pending {
            taken: channel.taken(), last_taken: 0, sent: 0, bytes: Unconfirmed::new(at),
            monitored: probes.map(|relay| (pairs, watchdog::Watchdog::new(generation, relay))),
        };
        Self { channel, pending, room }
    }

    pub(super) async fn send(&mut self, bytes: Bytes) -> Result<(), LeftChannel> {
        // Keep one charge per retained block. The first cumulative report
        // removes the smaller speculative limit. A full window waits for
        // progress instead of relying on the transport's send buffer.
        loop {
            let held = self.pending.bytes.kept.len();
            // The transport may still hold an acknowledged slice. Ask for
            // room beyond all live allocations, not just the replay suffix.
            let capacity = self.room.resize(self.room.charged() + 1, held);
            let before_first = self.pending.bytes.from == self.pending.bytes.base;
            if (!before_first || self.pending.sent.saturating_add(bytes.len() as u64) <= BEFORE_TAKEN)
                && self.room.charged() < capacity
            {
                break;
            }
            if held == 0 {
                let mut left = self.leave(Some(Stop::Left("window_full")));
                left.unsent = Some(bytes);
                return Err(left);
            }
            if let Err(mut left) = self.taken().await {
                left.unsent = Some(bytes);
                return Err(left);
            }
        }
        let bytes = self.room.charge(bytes);
        self.pending.bytes.keep(bytes.clone());
        self.pending.sent += bytes.len() as u64;
        let result = self.pending.write(&*self.channel, self.channel.send(bytes)).await;
        result.map_err(|stop| self.leave(Some(stop)))
    }

    pub(super) async fn taken(&mut self) -> Result<(), LeftChannel> {
        let result = self.pending.progress(&*self.channel, false).await;
        result.map_err(|stop| self.leave(Some(stop)))
    }

    pub(super) async fn finish(mut self) -> LeftChannel {
        if let Err(stop) = self.pending.write(&*self.channel, self.channel.end()).await {
            return self.leave(Some(stop));
        }
        while !self.pending.bytes.kept.is_empty() {
            if let Err(left) = self.taken().await { return left; }
        }
        self.leave(None)
    }

    pub(super) fn disconnected(mut self) -> LeftChannel {
        self.leave(Some(Stop::Control))
    }

    fn leave(&mut self, stop: Option<Stop>) -> LeftChannel {
        let invalid = matches!(stop, Some(Stop::Invalid)) || (!matches!(stop, Some(Stop::Control))
            && !self.pending.fenced() && self.pending.direct().is_err());
        let cause = match stop {
            Some(Stop::Invalid) => Some("invalid_total"),
            Some(Stop::Control) => Some("control"),
            Some(Stop::Left(reason)) => Some(reason),
            None => None,
        };
        let unconfirmed = std::mem::replace(&mut self.pending.bytes, Unconfirmed::new(0));
        let (at, again) = unconfirmed.take();
        LeftChannel { at, again, unsent: None, cause, invalid }
    }
}

/// Where a sink reads a pipe's bytes from.
enum Following {
    /// The relay, dropping the first `skip` bytes, which it holds already.
    Relay { skip: u64 },
    /// The relay said the bytes go direct: the source's channel is on its way.
    Awaiting(BoxFuture<'static, Option<Box<dyn SinkChannel>>>),
    Direct(Box<dyn SinkChannel>),
    /// The channel ended or went: the relay says where the pipe goes on.
    Left,
}

/// The sink of pipe `pipe`: its bytes, in order, once each, from its relay
/// leg `relay` and the direct channels its moves name, which `pairs` brings.
pub(crate) fn follow(
    pipe: String,
    relay: BoxStream<'static, io::Result<Relayed>>,
    pairs: CurrentPairs,
    position: Option<watchdog::Position>,
) -> BoxStream<'static, io::Result<Bytes>> {
    struct Sink {
        pipe: String,
        relay: BoxStream<'static, io::Result<Relayed>>,
        /// The pairs a move's channel arrives on: those of the runner's
        /// connection at the move.
        pairs: CurrentPairs,
        following: Following,
        /// The pipe's bytes the sink holds.
        at: u64,
        generation: u64,
        position: Option<watchdog::Position>,
        over: bool,
    }

    impl Sink {
        /// The next bytes, none at the pipe's end.
        async fn next(&mut self) -> Option<io::Result<Bytes>> {
            /// What the sink heard while it followed.
            enum Heard {
                Relay(Option<io::Result<Relayed>>),
                Accepted(Option<Box<dyn SinkChannel>>),
                Carried(Option<Carried>),
            }
            let requested = Instant::now();
            let mut returned: Option<(Instant, u64)> = None;
            if matches!(self.following, Following::Direct(_)) && let Some(position) = &self.position {
                position.update(self.at, PipeReading::Reading);
            }
            loop {
                if self.over {
                    return None;
                }
                let heard = match &mut self.following {
                    Following::Relay { .. } | Following::Left => Heard::Relay(self.relay.next().await),
                    Following::Awaiting(accepting) => tokio::select! {
                        biased;
                        _ = self.pairs.changed(), if self.position.is_some() => Heard::Accepted(None),
                        item = self.relay.next() => Heard::Relay(item),
                        channel = accepting => Heard::Accepted(channel),
                    },
                    Following::Direct(channel) => tokio::select! {
                        biased;
                        _ = self.pairs.changed(), if self.position.is_some() => Heard::Carried(None),
                        item = self.relay.next() => Heard::Relay(item),
                        carried = channel.receive() => Heard::Carried(carried),
                    },
                };
                match heard {
                    Heard::Relay(item) => {
                        if let Following::Relay { skip } = &mut self.following {
                            let item = match item {
                                Some(Ok(item)) => item,
                                Some(Err(error)) => return self.fail(error),
                                None if self.position.is_some() || *skip != 0 => {
                                    return self.fail(invalid("the pipe closed without its complete end".into()));
                                }
                                None => {
                                    self.over = true;
                                    return None;
                                }
                            };
                            match item {
                                Relayed::Bytes(mut bytes) => {
                                    if *skip > 0 {
                                        let dropped = (*skip).min(bytes.len() as u64);
                                        bytes = bytes.slice(dropped as usize..);
                                        *skip -= dropped;
                                    }
                                    if bytes.is_empty() {
                                        continue;
                                    }
                                    let Some(at) = self.at.checked_add(bytes.len() as u64) else {
                                        return self.fail(invalid("pipe position overflow".into()));
                                    };
                                    if let Some((switched, overlap)) = returned {
                                        tracing::info!(
                                            event = "pipe.relay_resumed", pipe = %self.pipe, generation = self.generation,
                                            at = self.at, overlap_bytes = overlap,
                                            read_wait_ms = requested.elapsed().as_millis() as u64,
                                            first_new_byte_ms = switched.elapsed().as_millis() as u64,
                                            "a pipe read the first new relay byte after a direct move"
                                        );
                                    }
                                    self.at = at;
                                    return Some(Ok(bytes));
                                }
                                Relayed::End(at) => {
                                    if *skip != 0 || at != self.at {
                                        return self.fail(invalid("the pipe ended at the wrong position".into()));
                                    }
                                    self.over = true;
                                    return None;
                                }
                                Relayed::Moved { to, at, generation, source } => {
                                    if *skip != 0 { return self.fail(invalid("unfinished pipe replay".into())); }
                                    returned = None;
                                    if let Err(error) = self.moved(to, at, generation, source) {
                                        return self.fail(error);
                                    }
                                }
                            }
                        } else if let Some(error) = self.on_relay(item) {
                            return self.fail(error);
                        } else if self.position.is_some() && let Following::Relay { skip } = self.following {
                            returned = Some((Instant::now(), skip));
                        }
                    }
                    Heard::Accepted(None) | Heard::Carried(Some(Carried::End) | None) => {
                        self.following = Following::Left;
                        if let Some(position) = &self.position { position.update(self.at, PipeReading::Lost); }
                    }
                    Heard::Accepted(Some(channel)) => {
                        if channel.at() != self.at {
                            return self.fail(invalid(format!(
                                "the direct channel starts at byte {}, where the pipe is at {}",
                                channel.at(),
                                self.at
                            )));
                        }
                        self.following = Following::Direct(channel);
                    }
                    Heard::Carried(Some(Carried::Bytes(bytes))) => {
                        if let Following::Direct(channel) = &self.following {
                            channel.took(bytes.len());
                        }
                        let Some(at) = self.at.checked_add(bytes.len() as u64) else {
                            return self.fail(invalid("pipe position overflow".into()));
                        };
                        self.at = at;
                        if let Some(position) = &self.position { position.update(at, PipeReading::Paused); }
                        return Some(Ok(bytes));
                    }
                }
            }
        }

        /// What the relay says while the bytes go direct: only a move back.
        fn on_relay(&mut self, item: Option<io::Result<Relayed>>) -> Option<io::Error> {
            match item {
                Some(Ok(Relayed::Moved { to, at, generation, source })) => self.moved(to, at, generation, source).err(),
                Some(Ok(Relayed::End(_))) => Some(invalid("the pipe ended on the direct path".into())),
                Some(Ok(Relayed::Bytes(_))) => Some(invalid("the relay carried bytes while they went direct".into())),
                Some(Err(error)) => Some(error),
                None => Some(invalid("the pipe ended while its bytes went direct".into())),
            }
        }

        fn moved(&mut self, to: PipePath, at: u64, generation: u64, source: String) -> io::Result<()> {
            if self.position.is_some() {
                let valid = match to {
                    PipePath::Direct => matches!(self.following, Following::Relay { skip: 0 })
                        && self.generation.checked_add(1) == Some(generation),
                    PipePath::Relay => !matches!(self.following, Following::Relay { .. }) && self.generation == generation,
                };
                if !valid { return Err(invalid("stale pipe move".into())); }
                self.generation = generation;
            }
            match to {
                PipePath::Relay => {
                    if at > self.at {
                        return Err(invalid(format!(
                            "the pipe moved back at byte {at}, past the {} it holds",
                            self.at
                        )));
                    }
                    if let Some(position) = &self.position { position.relayed(); }
                    self.following = Following::Relay { skip: self.at - at };
                }
                PipePath::Direct => {
                    if at != self.at {
                        return Err(invalid(format!(
                            "the pipe moved direct at byte {at}, where it is at {}",
                            self.at
                        )));
                    }
                    let pairs = self.pairs.borrow_and_update().clone();
                    if let Some(position) = &self.position { position.moved(generation, at, &self.pairs); }
                    self.following = match pairs {
                        Some(pairs) => Following::Awaiting(pairs.accept(source, self.pipe.clone(), at, generation)),
                        // No pairs, no channel: the source finds its
                        // channel gone and moves back.
                        None => {
                            if let Some(position) = &self.position { position.update(at, PipeReading::Lost); }
                            Following::Left
                        }
                    };
                }
            }
            Ok(())
        }

        fn fail(&mut self, error: io::Error) -> Option<io::Result<Bytes>> {
            self.over = true;
            Some(Err(error))
        }
    }

    let sink = Sink {
        pipe,
        relay,
        pairs,
        following: Following::Relay { skip: 0 },
        at: 0,
        generation: 0,
        position,
        over: false,
    };
    futures_util::stream::unfold(sink, |mut sink| async move {
        sink.next().await.map(|item| (item, sink))
    })
    .boxed()
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

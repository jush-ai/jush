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
//! The source keeps what it sent on the channel until the sink says it took it,
//! which the sink does once its reader did, so the source holds about the
//! channel's window at the most. A pipe that ends on the channel waits for the sink to take
//! everything, moves back to the relay at its last byte, and ends there, so the
//! relay always carries the end.
//!
//! The pairs are the runner's ([`PipePairs`]): this crate knows no peer, only
//! channels that carry bytes.

use std::collections::VecDeque;
use std::io;

use bytes::Bytes;
use jush_runner_protocol::pairs::PairRoute;
use jush_runner_protocol::wire::{PipeBuffers, PipeFrame, PipePath};
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use futures_util::StreamExt as _;
use tokio::sync::watch;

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
    fn accept(&self, device: String, pipe: String, at: u64) -> BoxFuture<'static, Option<Box<dyn SinkChannel>>>;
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
    fn open(&self, pipe: String, at: u64) -> BoxFuture<'_, Option<Box<dyn SourceChannel>>>;
    /// The pipe's channel went: it is on the relay.
    fn relayed(&self);
}

/// A channel of a pair's peer that carries a pipe's bytes, at the pipe's source.
/// Dropped before [`SourceChannel::end`], it tells the sink that it failed.
pub trait SourceChannel: Send + Sync {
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

    /// The sink took the first `taken` of the channel's bytes: those go.
    fn confirm(&mut self, taken: u64, sent: u64) -> bool {
        let Some(confirmed) = self.base.checked_add(taken) else { return false };
        if taken > sent || confirmed < self.from { return false; }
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
        true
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

/// A pipe's source on its direct channel.
pub(crate) struct DirectSource {
    pub(crate) channel: Box<dyn SourceChannel>,
    taken: watch::Receiver<u64>,
    /// The bytes it sent on the channel.
    sent: u64,
    unconfirmed: Unconfirmed,
    room: PipeBuffers,
}

/// Why a source left its channel.
pub(crate) struct LeftChannel {
    /// The pipe's byte it moves back to the relay at.
    pub(crate) at: u64,
    /// What it sends there again, from `at` on.
    pub(crate) again: VecDeque<Bytes>,
    pub(crate) invalid: bool,
}

impl DirectSource {
    /// The source's bytes from `at` on go over `channel`.
    pub(crate) fn new(channel: Box<dyn SourceChannel>, at: u64, room: PipeBuffers) -> Self {
        let taken = channel.taken();
        Self {
            channel,
            taken,
            sent: 0,
            unconfirmed: Unconfirmed::new(at),
            room,
        }
    }

    /// Sends `bytes` on the channel, past the first [`BEFORE_TAKEN`] only once
    /// the sink took some; the channel's end when it went.
    pub(crate) async fn send(&mut self, bytes: Bytes) -> Result<(), LeftChannel> {
        // Keep one charge per retained block. The first cumulative report
        // removes the smaller speculative limit. A full window waits for
        // progress instead of relying on the transport's send buffer.
        loop {
            let held = self.unconfirmed.kept.len();
            let capacity = self.room.resize(held + 1, held);
            let before_first = self.unconfirmed.from == self.unconfirmed.base;
            if (!before_first || self.sent.saturating_add(bytes.len() as u64) <= BEFORE_TAKEN)
                && self.room.charged() < capacity
            {
                break;
            }
            if held == 0 {
                // An old transport still holds a slice. Don't block the
                // relay on a loan that isn't available.
                let mut left = self.leave();
                left.again.push_back(bytes);
                return Err(left);
            }
            if let Err(mut left) = self.taken().await {
                left.again.push_back(bytes);
                return Err(left);
            }
        }
        let bytes = self.room.charge(bytes);
        self.unconfirmed.keep(bytes.clone());
        self.sent += bytes.len() as u64;
        let sent = tokio::select! {
            sent = self.channel.send(bytes) => sent,
            () = self.channel.gone() => false,
        };
        if sent { Ok(()) } else { Err(self.leave()) }
    }

    /// Resolves when the sink took more, or with the channel's end when it
    /// went.
    pub(crate) async fn taken(&mut self) -> Result<(), LeftChannel> {
        let changed = tokio::select! {
            biased;
            changed = self.taken.changed() => changed.is_ok(),
            () = self.channel.gone() => false,
        };
        if changed {
            let taken = *self.taken.borrow_and_update();
            if self.unconfirmed.confirm(taken, self.sent) { Ok(()) } else {
                let mut left = self.leave();
                left.invalid = true;
                Err(left)
            }
        } else {
            Err(self.leave())
        }
    }

    /// Ends the channel once the source sent everything, and waits until the
    /// sink took it all: then the pipe moves back to the relay at its last
    /// byte, with nothing to send again.
    pub(crate) async fn finish(mut self) -> LeftChannel {
        let ended = tokio::select! {
            ended = self.channel.end() => ended,
            () = self.channel.gone() => false,
        };
        if !ended {
            return self.leave();
        }
        while !self.unconfirmed.kept.is_empty() {
            if let Err(left) = self.taken().await {
                return left;
            }
        }
        self.leave()
    }

    /// Leaves the channel at the last byte the sink took.
    fn leave(&mut self) -> LeftChannel {
        let taken = *self.taken.borrow_and_update();
        let invalid = !self.unconfirmed.confirm(taken, self.sent);
        let unconfirmed = std::mem::replace(&mut self.unconfirmed, Unconfirmed::new(0));
        let (at, again) = unconfirmed.take();
        LeftChannel { at, again, invalid }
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
    numbered: bool,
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
        numbered: bool,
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
            loop {
                if self.over {
                    return None;
                }
                let heard = match &mut self.following {
                    Following::Relay { .. } | Following::Left => Heard::Relay(self.relay.next().await),
                    Following::Awaiting(accepting) => tokio::select! {
                        channel = accepting => Heard::Accepted(channel),
                        item = self.relay.next() => Heard::Relay(item),
                    },
                    Following::Direct(channel) => tokio::select! {
                        biased;
                        carried = channel.receive() => Heard::Carried(carried),
                        item = self.relay.next() => Heard::Relay(item),
                    },
                };
                match heard {
                    Heard::Relay(item) => {
                        if let Following::Relay { skip } = &mut self.following {
                            let item = match item {
                                Some(Ok(item)) => item,
                                Some(Err(error)) => return self.fail(error),
                                None if self.numbered || *skip != 0 => {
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
                                    if let Err(error) = self.moved(to, at, generation, source) {
                                        return self.fail(error);
                                    }
                                }
                            }
                        } else if let Some(error) = self.on_relay(item) {
                            return self.fail(error);
                        }
                    }
                    Heard::Accepted(None) => {
                        // The pairs ended: the source's channel went with
                        // them, and the relay says where the bytes go on.
                        self.following = Following::Left;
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
                        return Some(Ok(bytes));
                    }
                    Heard::Carried(Some(Carried::End) | None) => self.following = Following::Left,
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
            if self.numbered {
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
                    self.following = Following::Relay { skip: self.at - at };
                }
                PipePath::Direct => {
                    if at != self.at {
                        return Err(invalid(format!(
                            "the pipe moved direct at byte {at}, where it is at {}",
                            self.at
                        )));
                    }
                    let pairs = self.pairs.borrow().clone();
                    self.following = match pairs {
                        Some(pairs) => Following::Awaiting(pairs.accept(source, self.pipe.clone(), at)),
                        // No pairs, no channel: the source finds its
                        // channel gone and moves back.
                        None => Following::Left,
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
        numbered,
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

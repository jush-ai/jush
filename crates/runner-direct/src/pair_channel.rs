//! A channel of a pair's peer (`jush_runner_protocol::pairs`), one QUIC stream:
//! a forwarded connection's (`crate::forward`), or a pipe's bytes between two
//! moves (`crates/runner-process/src/pipes/moves.rs`), whose source has the
//! stream's [`PipeOut`] and whose sink its [`PipeIn`].
//!
//! What a side leaves without ending it is reset, so the other side never takes
//! bytes that stopped midway for all of them.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::{Bytes, BytesMut};
use garde::Validate as _;
use jush_runner_protocol::direct::MESSAGE_BYTES;
use jush_runner_protocol::pairs::PairHeader;
use noq::{RecvStream, SendStream, VarInt, WriteError};
use tokio::io::AsyncReadExt as _;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

/// Counts a channel among its peer's until it is dropped.
pub(crate) struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(channels: &Arc<AtomicUsize>) -> Self {
        channels.fetch_add(1, Ordering::Relaxed);
        Self(channels.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// This side's half of a channel. Dropped before its end, it is reset: QUIC
/// would end it instead, as if everything had been sent.
pub(crate) struct Sending {
    stream: SendStream,
    ended: bool,
}

impl Sending {
    pub(crate) async fn write(&mut self, bytes: Bytes) -> Result<(), WriteError> {
        self.stream.write_chunk(bytes).await
    }

    /// Says that this side sent everything; false once the channel went.
    pub(crate) fn end(&mut self) -> bool {
        self.ended = true;
        self.stream.finish().is_ok()
    }

    /// Resolves once everything up to this side's end arrived, with true, or
    /// once the other side takes no more or the peer ended, with false.
    pub(crate) fn arrived(&self) -> impl Future<Output = bool> + Send + 'static {
        let stopped = self.stream.stopped();
        async move { matches!(stopped.await, Ok(None)) }
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        if !self.ended {
            // One the other side stopped has nothing left to reset.
            let _ = self.stream.reset(VarInt::from_u32(0));
        }
    }
}

/// A channel of a pair's peer, as a byte stream both ways.
pub struct PairChannel {
    pub(crate) sending: Sending,
    pub(crate) receiving: RecvStream,
    pub(crate) counted: Counted,
}

impl PairChannel {
    /// A stream as one of the peer's `channels`.
    pub(crate) fn new(sending: SendStream, receiving: RecvStream, channels: &Arc<AtomicUsize>) -> Self {
        Self {
            sending: Sending {
                stream: sending,
                ended: false,
            },
            receiving,
            counted: Counted::new(channels),
        }
    }

    /// Says what the channel, which this side opened, carries; false once it
    /// went.
    pub(crate) async fn begin(&mut self, header: &PairHeader) -> bool {
        let header = serde_json::to_vec(header).expect("a header serializes");
        let length = u16::try_from(header.len()).expect("a header is short");
        let mut bytes = Vec::with_capacity(2 + header.len());
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&header);
        self.sending.write(bytes.into()).await.is_ok()
    }

    /// What the channel, which the other side opened, carries; none when it
    /// does not say so, or went.
    pub(crate) async fn header(&mut self) -> Option<PairHeader> {
        let mut length = [0; 2];
        self.receiving.read_exact(&mut length).await.ok()?;
        let mut header = vec![0; usize::from(u16::from_be_bytes(length))];
        self.receiving.read_exact(&mut header).await.ok()?;
        serde_json::from_slice::<PairHeader>(&header)
            .ok()
            .filter(|header| header.validate().is_ok())
    }

    /// Ends a verdict's channel, which tells the other side that it was read.
    pub(crate) fn heard(mut self) {
        self.sending.end();
    }

    /// Waits until the other side ended a verdict's channel, or it went.
    pub(crate) async fn acknowledged(mut self) {
        self.sending.end();
        // The other side says nothing but its end.
        let _ = self.receiving.read_to_end(0).await;
    }

    /// The channel as the source of its pipe has it.
    pub fn source(self) -> PipeOut {
        let Self {
            sending,
            mut receiving,
            counted,
        } = self;
        let (told, taken) = watch::channel(0);
        let gone = CancellationToken::new();
        let going = gone.clone().drop_guard();
        let listening = tokio::spawn(async move {
            let _going = going;
            let mut total = [0; 8];
            while receiving.read_exact(&mut total).await.is_ok() {
                told.send_replace(u64::from_be_bytes(total));
            }
        });
        PipeOut {
            sending: Mutex::new(sending),
            taken,
            gone,
            _listening: AbortOnDropHandle::new(listening),
            _counted: counted,
        }
    }

    /// The channel as the sink of its pipe has it.
    pub fn sink(self) -> PipeIn {
        let Self {
            mut sending,
            receiving,
            counted,
        } = self;
        let (took, mut taken) = watch::channel(0u64);
        // It outlives the sink until it told the last total, so that the source
        // sends nothing again that arrived.
        tokio::spawn(async move {
            while taken.changed().await.is_ok() {
                let total = *taken.borrow_and_update();
                if sending.write(Bytes::copy_from_slice(&total.to_be_bytes())).await.is_err() {
                    return;
                }
            }
            sending.end();
        });
        PipeIn {
            receiving,
            took,
            buffer: BytesMut::new(),
            _counted: counted,
        }
    }
}

/// A pipe's channel at its source.
pub struct PipeOut {
    sending: Mutex<Sending>,
    taken: watch::Receiver<u64>,
    gone: CancellationToken,
    _listening: AbortOnDropHandle<()>,
    _counted: Counted,
}

impl PipeOut {
    /// Sends `bytes`, as fast as the sink takes them; false once the channel
    /// went.
    pub async fn send(&self, bytes: Bytes) -> bool {
        self.sending.lock().await.write(bytes).await.is_ok()
    }

    /// Says that the source sent everything; false once the channel went.
    pub async fn end(&self) -> bool {
        self.sending.lock().await.end()
    }

    /// The bytes the sink took, from the channel's first, as they grow.
    pub fn taken(&self) -> watch::Receiver<u64> {
        self.taken.clone()
    }

    /// Resolves once the channel went.
    pub async fn gone(&self) {
        self.gone.cancelled().await;
    }
}

/// A pipe's channel at its sink.
pub struct PipeIn {
    receiving: RecvStream,
    took: watch::Sender<u64>,
    buffer: BytesMut,
    _counted: Counted,
}

/// The channel went: its peer ended, or the other side left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the direct channel closed")]
pub struct ChannelGone;

impl PipeIn {
    /// The source's next bytes, none after its last.
    pub async fn receive(&mut self) -> Result<Option<Bytes>, ChannelGone> {
        // A QUIC segment can be one packet. Hand off everything already
        // contiguous, up to one pipe read, without waiting for another
        // packet or registering a relay wait and a total for each one.
        if self.buffer.capacity() == 0 { self.buffer.reserve(MESSAGE_BYTES); }
        let count = self.receiving.read_buf(&mut self.buffer).await.map_err(|_| ChannelGone)?;
        Ok((count != 0).then(|| self.buffer.split().freeze()))
    }

    /// The sink took `bytes` more, which its source then never sends again.
    pub fn took(&self, bytes: usize) {
        self.took.send_modify(|total| *total += bytes as u64);
    }
}

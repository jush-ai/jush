//! The data of a forwarded call pipe. Encode before choosing a path, decode
//! after joining the paths: even a replay from the middle of a header is a
//! replay of the same bytes. Neither the relay nor the direct channel needs
//! to know where a block ends.

use std::{cell::RefCell, io};

use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{Stream, StreamExt, stream::{self, BoxStream}};
use jush_runner_protocol::wire::{PIPE_BLOCK_BYTES, PIPE_BLOCK_HEADER};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio_util::io::StreamReader;
use zstd::zstd_safe::{CCtx, DCtx, find_frame_compressed_size};

thread_local! {
    // One-shot calls reuse the worker's allocations, never a dictionary or
    // history. No borrow spans a wait on a pipe.
    static ENCODER: RefCell<Encoder> = RefCell::new(Encoder {
        context: CCtx::create(),
        scratch: vec![0; PIPE_BLOCK_BYTES],
    });
    static DECODER: RefCell<DCtx<'static>> = RefCell::new(DCtx::create());
}

struct Encoder {
    context: CCtx<'static>,
    scratch: Vec<u8>,
}

impl Encoder {
    fn block(&mut self, bytes: &[u8]) -> Bytes {
        // A nonempty frame needs the magic, frame header, block header,
        // and at least one byte. Don't even try if that can't pay.
        const MIN_FRAME: usize = 4 + 2 + 3 + 1;
        let payload = if bytes.len() > PIPE_BLOCK_HEADER + MIN_FRAME
            && let Ok(n) = self.context.compress(&mut self.scratch[..bytes.len()], bytes, 1)
            && n + PIPE_BLOCK_HEADER < bytes.len()
        {
            &self.scratch[..n]
        } else {
            bytes
        };
        // The direct channel holds unconfirmed blocks against its byte
        // window. A small frame must not keep a whole read's allocation.
        let mut block = BytesMut::with_capacity(PIPE_BLOCK_HEADER + payload.len());
        block.put_u16((bytes.len() - 1) as u16);
        block.put_u16((payload.len() - 1) as u16);
        block.extend_from_slice(payload);
        block.freeze()
    }
}

struct Source {
    pipe: String,
    input: BoxStream<'static, io::Result<Bytes>>,
    pending: Bytes,
    original_bytes: u64,
    encoded_bytes: u64,
}

/// Split a large read, but never wait for another to fill a block.
pub(super) fn encode(
    pipe: String,
    input: BoxStream<'static, io::Result<Bytes>>,
) -> impl Stream<Item = io::Result<Bytes>> {
    let source = Source {
        pipe,
        input,
        pending: Bytes::new(),
        original_bytes: 0,
        encoded_bytes: 0,
    };
    stream::try_unfold(source, |mut source| async move {
        while source.pending.is_empty() {
            let Some(bytes) = source.input.next().await else {
                if source.original_bytes != 0 {
                    tracing::info!(
                        event = "pipe.encoded",
                        pipe = %source.pipe,
                        original_bytes = source.original_bytes,
                        encoded_bytes = source.encoded_bytes,
                        "a pipe finished encoding"
                    );
                }
                return Ok(None);
            };
            source.pending = bytes?;
        }
        let bytes = source.pending.split_to(source.pending.len().min(PIPE_BLOCK_BYTES));
        let block = ENCODER.with_borrow_mut(|encoder| encoder.block(&bytes));
        source.original_bytes += bytes.len() as u64;
        source.encoded_bytes += block.len() as u64;
        Ok(Some((block, source)))
    })
}

/// An end at a block boundary is EOF. Within either the header or the
/// payload, `read_exact` reports truncation instead.
pub(super) fn decode(
    input: BoxStream<'static, io::Result<Bytes>>,
) -> BoxStream<'static, io::Result<Bytes>> {
    stream::try_unfold(StreamReader::new(input), |mut reader| async move {
        if reader.fill_buf().await?.is_empty() {
            return Ok(None);
        }
        let original = usize::from(reader.read_u16().await?) + 1;
        let size = usize::from(reader.read_u16().await?) + 1;
        if size > original {
            return Err(invalid_block());
        }
        let mut payload = vec![0; size];
        reader.read_exact(&mut payload).await?;
        let bytes = if size == original {
            payload
        } else {
            // Zstandard accepts concatenated frames. The pipe names one,
            // with a hard output bound even if its own header says more.
            if find_frame_compressed_size(&payload) != Ok(size) {
                return Err(invalid_block());
            }
            let mut bytes = Vec::with_capacity(original);
            let n = DECODER.with_borrow_mut(|context| context.decompress(&mut bytes, &payload));
            if n != Ok(original) {
                return Err(invalid_block());
            }
            bytes
        };
        Ok(Some((Bytes::from(bytes), reader)))
    })
    .boxed()
}

fn invalid_block() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid compressed pipe block")
}

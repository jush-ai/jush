//! The live view's frames over a user stream: a four-byte big-endian length, a
//! kind, then the payload. The stream itself has no message boundaries; a
//! picture travels in chunks of at most 16 KiB.

use bytes::{Bytes, BytesMut};
use serde::Serialize;

use jush_command_sdk::{Input, ResidentError};
use jush_live_view_protocol::{CONTROL_FRAME, FrameSplitter, SourceId, VIDEO_FRAME, VideoHeader};

use crate::stream::EncodedFrame;

pub use jush_live_view_protocol::Frame;

/// A stream the page ended inside a frame: a defect of the page, which ends
/// the view.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("the stream ended inside a live frame")]
    Unfinished,
}

/// Splits the page's bytes into frames as they arrive.
pub struct Reader {
    input: Input,
    frames: FrameSplitter,
}

impl Reader {
    pub fn new(input: Input) -> Self {
        Self {
            input,
            frames: FrameSplitter::default(),
        }
    }

    /// The next frame, or none once the page ended its side.
    pub async fn next(&mut self) -> Result<Option<Frame>, ResidentError> {
        loop {
            if let Some(frame) = self.frames.next().map_err(ResidentError::failed)? {
                return Ok(Some(frame));
            }
            match self.input.next().await? {
                Some(chunk) => self.frames.push(&chunk),
                None if self.frames.is_empty() => return Ok(None),
                None => return Err(ResidentError::failed(FrameError::Unfinished)),
            }
        }
    }
}

/// What precedes the payload of a frame of `kind`, `payload_length` bytes
/// long, for a payload that is written as it is.
pub fn head(kind: u8, payload_length: usize) -> [u8; 5] {
    let length = u32::try_from(1 + payload_length).expect("live frames are bounded").to_be_bytes();
    [length[0], length[1], length[2], length[3], kind]
}

/// A frame of `kind` whose payload `write` appends, `payload_length` bytes.
pub fn framed(kind: u8, payload_length: usize, write: impl FnOnce(&mut BytesMut)) -> Bytes {
    let mut bytes = BytesMut::with_capacity(5 + payload_length);
    bytes.extend_from_slice(&head(kind, payload_length));
    write(&mut bytes);
    bytes.freeze()
}

/// A control message to the page.
pub fn control(message: &impl Serialize) -> Bytes {
    let json = serde_json::to_vec(message).expect("live messages serialize");
    framed(CONTROL_FRAME, json.len(), |bytes| {
        bytes.extend_from_slice(&json)
    })
}

/// The chunks of a picture of `source` to the page, in the viewer's stream
/// generation; none for a frame too large to number its chunks, which no
/// encoder sends.
pub fn chunks(source: &SourceId, generation: u32, frame: &EncodedFrame) -> Option<Vec<Bytes>> {
    let pieces = frame.data.chunks(VideoHeader::CHUNK_DATA);
    let chunks = u16::try_from(pieces.len().max(1)).ok()?;
    let header = |chunk: u16| {
        let mut head = Vec::with_capacity(VideoHeader::BYTES);
        VideoHeader {
            source: source.clone(),
            generation,
            sequence: frame.sequence,
            chunk,
            chunks,
            key: frame.key,
            padding: false,
            timestamp: frame.timestamp,
            width: frame.width,
            height: frame.height,
        }
        .write(&mut head);
        head
    };
    if frame.data.is_empty() {
        let head = header(0);
        return Some(vec![framed(VIDEO_FRAME, head.len(), |bytes| bytes.extend_from_slice(&head))]);
    }
    Some(
        pieces
            .zip(0..)
            .map(|(piece, chunk)| {
                let head = header(chunk);
                framed(VIDEO_FRAME, head.len() + piece.len(), |bytes| {
                    bytes.extend_from_slice(&head);
                    bytes.extend_from_slice(piece);
                })
            })
            .collect(),
    )
}

/// A padding chunk of `source` to the page, in the viewer's stream
/// generation: chunk `chunk` of probe `probe`'s `chunks`, `bytes` long on
/// the wire, at most [`CHUNK_BYTES`](jush_live_view_protocol::CHUNK_BYTES).
pub fn padding(source: &SourceId, generation: u32, probe: u32, chunk: u16, chunks: u16, bytes: usize) -> Bytes {
    let mut head = Vec::with_capacity(VideoHeader::BYTES);
    VideoHeader {
        source: source.clone(),
        generation,
        sequence: probe,
        chunk,
        chunks,
        key: false,
        padding: true,
        timestamp: 0.0,
        width: 0,
        height: 0,
    }
    .write(&mut head);
    let filler = bytes.saturating_sub(5 + head.len()).min(VideoHeader::CHUNK_DATA);
    framed(VIDEO_FRAME, head.len() + filler, |out| {
        out.extend_from_slice(&head);
        out.resize(out.len() + filler, 0);
    })
}

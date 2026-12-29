//! DEFLATE for a page's text pieces. Only a lane's owner can opt a message
//! into a series. A different series on the same lane starts afresh, even
//! when its first piece happens to look just like the last one.

use std::cell::RefCell;
use std::collections::HashMap;

use bytes::Bytes;
use flate2::{Compress, Compression, FlushCompress, Status};
use jush_backend_user_shard::shard::lane::Series;
use jush_shared_lanes::LANE_PIECE_BYTES;
use jush_web_api_protocol::connection::{DEFLATE, DEFLATE_NEXT, DEFLATE_START};

/// One per writer. A slice of the original message could retain many MiB for
/// the lifetime of a lane, so the dictionary owns only the piece it needs.
pub(super) type Dictionaries = HashMap<u32, (Series, Box<[u8]>)>;

/// A smaller body including its length, or none to send the original piece.
pub(super) fn encode(
    dictionaries: &mut Dictionaries,
    lane: u32,
    series: Option<&Series>,
    piece: &[u8],
) -> Option<(u8, Bytes)> {
    let previous = series.and_then(|key| dictionaries.get(&lane).filter(|(last, _)| key.continues(last)));
    let dictionary = previous.map(|(_, bytes)| bytes.as_ref());
    let body = ENCODER.with_borrow_mut(|encoder| encoder.compress(piece, dictionary))?;
    let Some(key) = series else {
        return Some((DEFLATE, body));
    };
    let coding = if previous.is_some() { DEFLATE_NEXT } else { DEFLATE_START };
    dictionaries.insert(lane, (key.clone(), piece.into()));
    Some((coding, body))
}

thread_local! {
    // Reuse the allocation, never the history. A worker writes one piece at
    // a time without yielding, even when it serves many connections.
    static ENCODER: RefCell<Encoder> = RefCell::new(Encoder {
        // Level 2 is the first level that builds a dynamic Huffman tree for
        // long pieces. Higher levels spend much longer for little gain.
        stream: Compress::new(Compression::new(2), false),
        body: [0; LANE_PIECE_BYTES],
    });
}

struct Encoder {
    stream: Compress,
    body: [u8; LANE_PIECE_BYTES],
}

impl Encoder {
    fn compress(&mut self, piece: &[u8], dictionary: Option<&[u8]>) -> Option<Bytes> {
        self.stream.reset();
        if let Some(bytes) = dictionary {
            self.stream.set_dictionary(bytes).ok()?;
        }
        let len = u16::try_from(piece.len()).ok()?;
        self.body[..2].copy_from_slice(&len.to_be_bytes());
        let status = self.stream.compress(piece, &mut self.body[2..], FlushCompress::Finish).ok()?;
        let end = 2 + self.stream.total_out() as usize;
        (status == Status::StreamEnd && end < piece.len()).then(|| Bytes::copy_from_slice(&self.body[..end]))
    }
}

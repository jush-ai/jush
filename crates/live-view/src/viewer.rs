//! What a viewer's page says, read by a task of its own, and how large each
//! viewer of a source shows it.

use std::{collections::HashMap, sync::Arc};

use garde::Validate;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, watch};
use tokio_util::task::AbortOnDropHandle;

use jush_command_sdk::Input;
use jush_live_view_protocol::{ACK_FRAME, CONTROL_FRAME, ChunkAck};

use crate::frames::Reader;

/// What the page sends: control messages, and acknowledgements of the video
/// chunks.
pub enum FromPage<M> {
    Message(M),
    Acks(Vec<ChunkAck>),
}

/// The page's messages, read by one task: a read the viewer's other events
/// interrupted would leave its demand for input open, and the next read
/// would make a second one, which the runner refuses. The channel ends with
/// the page's side, after a refusal of a frame the protocol refuses.
pub fn read<M>(page: Input) -> (mpsc::Receiver<Result<FromPage<M>, String>>, AbortOnDropHandle<()>)
where
    M: DeserializeOwned + Validate<Context = ()> + Send + 'static,
{
    // Bounded: a loop that stops reading holds back the page, not memory.
    let (messages, inbound) = mpsc::channel(64);
    let mut reader = Reader::new(page);
    let task = tokio::spawn(async move {
        loop {
            let delivered = match next(&mut reader).await {
                Ok(None) => break,
                Err(error) => {
                    // A view that ended meanwhile hears of nothing more.
                    let _ended = messages.send(Err(error)).await;
                    break;
                }
                Ok(Some(message)) => messages.send(Ok(message)).await.is_ok(),
            };
            if !delivered {
                break;
            }
        }
    });
    (inbound, AbortOnDropHandle::new(task))
}

/// The page's next message; none once it ended its side, a refusal for a
/// frame the protocol refuses.
async fn next<M>(reader: &mut Reader) -> Result<Option<FromPage<M>>, String>
where
    M: DeserializeOwned + Validate<Context = ()>,
{
    let Some(frame) = reader.next().await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    match frame.kind {
        CONTROL_FRAME => jush_shared_types::decode_slice(&frame.payload)
            .map(|message| Some(FromPage::Message(message)))
            .map_err(|error| error.to_string()),
        ACK_FRAME => ChunkAck::split(&frame.payload)
            .map(|acks| Some(FromPage::Acks(acks)))
            .map_err(|error| error.to_string()),
        kind => Err(format!("the page sent a frame of kind {kind}, which it does not send")),
    }
}

/// The share of a source's pixels each of its viewers shows it at, at most
/// all of them. Its pictures take the largest, so each viewer's panel shows
/// them at its own pixels or scaled down from a larger panel's; none until a
/// viewer says. A view says its size once it settled, so a drag of the
/// panel's edge restarts no capture at every step.
#[derive(Clone, Default)]
pub struct Shares(Arc<watch::Sender<HashMap<u64, f64>>>);

impl Shares {
    /// Viewer `viewer` shows the source at `share` of its pixels.
    pub fn show(&self, viewer: u64, share: f64) {
        self.0.send_if_modified(|shares| shares.insert(viewer, share) != Some(share));
    }

    pub fn leave(&self, viewer: u64) {
        self.0.send_modify(|shares| {
            shares.remove(&viewer);
        });
    }

    /// The largest; none until a viewer says.
    pub fn largest(&self) -> Option<f64> {
        self.0.borrow().values().copied().reduce(f64::max)
    }

    /// Follows the changes.
    pub fn subscribe(&self) -> watch::Receiver<HashMap<u64, f64>> {
        self.0.subscribe()
    }
}

/// The share of a source of `pixels` that a view showing it at `shown`
/// device pixels needs, by the long sides, so a turn changes nothing.
pub fn share(shown: (u32, u32), pixels: (u32, u32)) -> f64 {
    let long = |(width, height): (u32, u32)| f64::from(width.max(height).max(1));
    (long(shown) / long(pixels)).min(1.0)
}

/// `side` scaled, made even, which H.264's chroma needs.
pub fn even(side: u32, scale: f64) -> u32 {
    let scaled = (f64::from(side) * scale).round() as u32;
    (scaled & !1).max(2)
}

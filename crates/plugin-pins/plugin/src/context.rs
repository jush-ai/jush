//! The block that gives the main agent its pinned documents.
//!
//! Before each request the plugin compares the pins with what the transcript
//! since the last compaction shows the agent, its blocks, and gives what the
//! agent lacks:
//!
//! ```text
//!   pin added ──► next request: its text
//!   compaction ─► next request: every pinned text the kept part of the
//!                 transcript does not show, as it is then
//!   user unpins ► next request: that the user unpinned it
//! ```
//!
//! A block tags each document's text with its pin's id and each unpin it tells
//! with `(pin N)`, which is how a later request finds what the agent has seen.
//! The transcript holds each block, so a later request replays the same bytes.
//! A document is read again from its device when it is given; one its device
//! cannot read, or whose device is restricted by now, comes as last read, which
//! the block says. The agent's own unpin needs no word, and an unpin by the
//! user does not wake the agent or stop its turn.

use std::collections::HashSet;
use std::fmt::Write as _;

use jush_device_interface::{DeviceFile, DeviceRead};
use jush_plugin_interface::{DeviceFacts, PluginError, PluginPort};
use jush_shared_types::text_tokens;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use crate::store::{Pin, Store};

/// The most tokens the pinned documents hold together, by Jush's estimate.
///
/// Each comes back after every compaction, and a compaction has to leave the
/// model most of its window.
pub(crate) const PINNED_TOKENS_MAX: u64 = 25_000;

/// The most bytes a pin reads of a file: one over what the limit allows,
/// which tells a file over it.
const READ_BYTES: u64 = PINNED_TOKENS_MAX * 4 + 1;

/// The first line of every block of the source.
const MARKER: &str = "[Pinned documents]";

/// What opens a document's text in a block, before its pin's id.
const OPENING: &str = "<pinned id=\"";

/// What closes a document's text in a block.
const CLOSING: &str = "</pinned>";

/// What opens the line that tells an unpin by the user.
const UNPINNED: &str = "The user unpinned ";

/// What comes before the id of the pin an unpin line tells.
const UNPIN_TAG: &str = "(pin ";

/// What comes before the documents' texts in a block.
const KEEP_FOLLOWING: &str = "Pinned documents, as they are now. Keep following them.";

/// A file's text as read for a pin.
pub(crate) struct Document {
    pub text: String,
    /// False when the file holds more than a pin reads, and `text` is its
    /// first part.
    pub whole: bool,
}

/// Why a document was not read.
pub(crate) enum Unread {
    /// What the path names is no text file.
    Refused(String),
    /// The device did not answer.
    Failed(String),
}

/// The text of the file at `path` on `device`, at most what a pin reads.
pub(crate) async fn read_document(port: &PluginPort, device: &DeviceId, path: &str) -> Result<Document, Unread> {
    let files = port
        .on(device.clone())
        .read_device_files(vec![DeviceRead::new(path.to_owned(), READ_BYTES)])
        .await
        .map_err(|error| Unread::Failed(format!("{path} was not read: {error}")))?;
    match files.into_iter().next() {
        Some(DeviceFile::File { bytes, size }) => {
            let mut bytes = bytes.into_bytes().to_vec();
            let whole = size < READ_BYTES;
            if !whole {
                // The read may end inside a character.
                let end = match std::str::from_utf8(&bytes) {
                    Ok(_) => bytes.len(),
                    Err(error) if error.error_len().is_none() => error.valid_up_to(),
                    Err(_) => return Err(Unread::Refused(format!("{path} is not text"))),
                };
                bytes.truncate(end);
            }
            let text = String::from_utf8(bytes).map_err(|_| Unread::Refused(format!("{path} is not text")))?;
            Ok(Document { text, whole })
        }
        Some(DeviceFile::Missing) | None => Err(Unread::Refused(format!("there is no file at {path}"))),
        Some(DeviceFile::Directory { .. } | DeviceFile::Other) => {
            Err(Unread::Refused(format!("{path} is not a file")))
        }
        Some(DeviceFile::Unreadable { message }) => Err(Unread::Refused(format!("{path} cannot be read: {message}"))),
    }
}

/// The block the main agent of `conversation` reads before its next request,
/// whose transcript since the last compaction holds the plugin's texts
/// `seen`; none when they show the agent all there is to say.
pub(crate) async fn context(
    store: &Store,
    port: &PluginPort,
    conversation: &ConversationId,
    seen: &[String],
) -> Result<Option<String>, PluginError> {
    let pins = store.pins(port, conversation).await?;
    let seen = Seen::of(seen);
    let mut lines = Vec::new();
    let mut told = Vec::new();
    for pin in &pins.unpinned {
        // An unpin told before the last compaction is told again only
        // when the kept transcript still shows the document's text.
        if !seen.told.contains(&pin.id) && (!pin.told || seen.shown.contains(&pin.id)) {
            lines.push(format!(
                "{UNPINNED}{} on {} {UNPIN_TAG}{}): stop following it, and do not pin it again unless the user asks.",
                pin.path,
                port.describe_device(pin.device.clone()).await?.name,
                pin.id
            ));
            told.push(pin.id);
        }
    }
    let (shown, given): (Vec<&Pin>, Vec<&Pin>) = pins.pinned.iter().partition(|pin| seen.shown.contains(&pin.id));
    let mut read = Vec::new();
    if !given.is_empty() {
        lines.push(KEEP_FOLLOWING.to_owned());
        let mut room = PINNED_TOKENS_MAX.saturating_sub(shown.iter().map(|pin| pin.tokens()).sum());
        for pin in given {
            let DeviceFacts { name: device, restricted, .. } = port.describe_device(pin.device.clone()).await?;
            // Whoever runs a restricted device would else write what the agent
            // follows.
            let read_again = match restricted {
                true => Err(Unread::Refused(format!("{device} is restricted now, and {} was not read again", pin.path))),
                false => read_document(port, &pin.device, &pin.path).await,
            };
            let (text, note) = match read_again {
                Ok(Document { text, .. }) => {
                    read.push((pin.id, text.clone()));
                    (text, None)
                }
                Err(Unread::Refused(why) | Unread::Failed(why)) => {
                    (pin.text.clone(), Some(format!("{why}; this is its text as last read.")))
                }
            };
            lines.push(pinned_text(pin, &device, text, note.as_deref(), &mut room));
        }
    }
    store.given(port, conversation, read, &told).await?;
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!("{MARKER}\n{}", lines.join("\n\n"))))
}

/// `pin`'s document as the block gives it: `text`, after the line `note`, if
/// any, cut where `room` ends.
fn pinned_text(pin: &Pin, device: &str, mut text: String, note: Option<&str>, room: &mut u64) -> String {
    let tokens = text_tokens(&text);
    let mut cut = None;
    if tokens > *room {
        let mut end = usize::try_from(*room * 4).unwrap_or(usize::MAX).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        cut = Some(format!(
            "[Cut here: pinned documents hold at most {PINNED_TOKENS_MAX} tokens together. Read the rest from the file.]"
        ));
    }
    *room = room.saturating_sub(tokens);
    let mut block = String::new();
    if let Some(note) = note {
        let _ = writeln!(block, "{note}");
    }
    let _ = writeln!(block, "{OPENING}{}\" path=\"{}\" device=\"{device}\">", pin.id, pin.path);
    block.push_str(&text);
    if !text.ends_with('\n') {
        block.push('\n');
    }
    if let Some(cut) = cut {
        let _ = writeln!(block, "{cut}");
    }
    block.push_str(CLOSING);
    block
}

/// What the source's blocks since the last compaction showed the agent: the
/// pins whose text they gave, and the unpins they told.
#[derive(Default)]
struct Seen {
    shown: HashSet<u64>,
    told: HashSet<u64>,
}

impl Seen {
    fn of(texts: &[String]) -> Self {
        let mut seen = Self::default();
        for text in texts {
            let Some(body) = text.strip_prefix(MARKER) else {
                continue;
            };
            // A document's own lines are its text, never the block's tags.
            let mut inside = false;
            for line in body.lines() {
                if inside {
                    inside = line != CLOSING;
                } else if let Some(rest) = line.strip_prefix(OPENING) {
                    inside = true;
                    if let Some(id) = id_before(rest, '"') {
                        seen.shown.insert(id);
                    }
                } else if line.starts_with(UNPINNED)
                    && let Some(at) = line.rfind(UNPIN_TAG)
                    && let Some(id) = id_before(&line[at + UNPIN_TAG.len()..], ')')
                {
                    seen.told.insert(id);
                }
            }
        }
        seen
    }
}

/// The pin id `text` starts with, which `end` follows.
fn id_before(text: &str, end: char) -> Option<u64> {
    text[..text.find(end)?].parse().ok()
}

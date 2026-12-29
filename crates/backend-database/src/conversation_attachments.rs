//! The conversation's attachments, the files its messages sent and those the
//! agent uploaded
//! (`crates/backend-device-access/src/attachment_commands.rs`).
//!
//! A sent file's bytes, and those `jush attachment upload` stores, are a blob of
//! the conversation owner's namespace. The conversation's `attachments` table
//! holds one row per attachment, keyed by its number in the conversation's
//! `attachment` sequence, with:
//!
//! - the file's name, its media type and its size;
//! - an image's or a video's size in pixels;
//! - its blob;
//! - the node of the agent that uploaded it, none for a file the user sent;
//! - the file an upload was copied from, its device and its full path, which
//!   a card of a file that is no image or video opens in the Files window
//!   in the copy's place while the page can read it; none for a file the user
//!   sent, and never in a share's snapshot, which shows only the copy.
//!
//! Extra places a device read those bytes belong to the blob, not to the
//! card. Only an owner's descriptions include them. They confer no access.
//!
//! A row is written once, or copied into a Fork's destination or, under a
//! number of its own there, into the conversation of an agent that a message
//! names it to, and never changes.
//!
//! An attachment belongs to the conversation: a reply of any of its agents shows
//! any attachment it has, whoever stored it, as [`read_all`] reads them. The node
//! only records who stored one, which also decides which rows [`uploaded_after`]
//! announces: an agent's upload, never a file the user sent.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::str::FromStr;

use jush_conversation_lane_protocol::{AttachmentSourceDto, ConversationAttachment};

use jush_shared_types::{BlobRef, NodeId, PixelSize};
use jush_web_api_protocol::ids::DeviceId;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::StorageError;
use super::columns::decode;

const TABLE: &str = "attachments";

/// An attachment's number as the model and the page write it: `a3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttachmentNumber(pub u64);

impl fmt::Display for AttachmentNumber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "a{}", self.0)
    }
}

/// Text that names no attachment number.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} is no attachment number such as a3")]
pub struct NotAnAttachment(String);

impl FromStr for AttachmentNumber {
    type Err = NotAnAttachment;

    /// `a` and a number from 1, written without leading zeros, as
    /// [`fmt::Display`] writes it, within the range the column holds, so a
    /// number past it names no attachment rather than failing a query.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || NotAnAttachment(text.to_owned());
        let digits = text.strip_prefix('a').ok_or_else(refused)?;
        if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(refused());
        }
        let number: i64 = digits.parse().map_err(|_| refused())?;
        u64::try_from(number).map(Self).map_err(|_| refused())
    }
}

/// The attachment tags of one outgoing message. Choose the files and
/// rewrite their numbers from the same, nonoverlapping spans.
pub struct Tagged<'a> {
    text: &'a str,
    tags: Vec<Tag>,
}

struct Tag {
    span: Range<usize>,
    /// Repeated IDs and overlapping tags have no single reference.
    id: Option<(Range<usize>, AttachmentNumber)>,
}

/// A reply shows fewer tags (`shares::named_attachments`): a message to
/// another agent can name a file within a sentence, with other attributes
/// or even in code.
pub fn tagged(text: &str) -> Tagged<'_> {
    let mut tags: Vec<Tag> = Vec::new();
    for (start, opening) in text.rmatch_indices("<attachment") {
        let at = start + opening.len();
        // Replacing a tag inside a quoted attribute can turn a malformed
        // outer tag into a valid reference. Read from the right so we can
        // also recognize that outer span with each inner tag opaque.
        let Some(mut tag) = tag_at(text, start, at, &[]).or_else(|| {
            tags.last()?;
            tag_at(text, start, at, &tags)
        }) else { continue };
        while let Some(inner) = tags.last() && inner.span.start < tag.span.end {
            tag.span.end = tag.span.end.max(inner.span.end);
            tag.id = None;
            tags.pop();
        }
        tags.push(tag);
    }
    Tagged { text, tags }
}

impl Tagged<'_> {
    /// The distinct files to look up in the sending conversation.
    pub fn numbers(&self) -> BTreeSet<AttachmentNumber> {
        self.tags.iter().filter_map(|tag| tag.id.as_ref().map(|(_, number)| *number)).collect()
    }

    /// A number not carried could name a different file at the destination,
    /// even one uploaded later, so replace the whole tag on a miss.
    pub fn renumbered(self, numbers: &BTreeMap<AttachmentNumber, AttachmentNumber>) -> String {
        let mut written = String::with_capacity(self.text.len());
        let mut copied = 0;
        for tag in self.tags.into_iter().rev() {
            if let Some((place, number)) = tag.id && let Some(number) = numbers.get(&number) {
                written.push_str(&self.text[copied..place.start]);
                written.push_str(&number.to_string());
                copied = place.end;
            } else {
                written.push_str(&self.text[copied..tag.span.start]);
                written.push_str("[Attachment unavailable]");
                copied = tag.span.end;
            }
        }
        written.push_str(&self.text[copied..]);
        written
    }
}

/// A message that must go on without any files.
pub fn without_files(text: &str) -> String {
    tagged(text).renumbered(&BTreeMap::new())
}

fn tag_at(text: &str, start: usize, mut at: usize, mut nested: &[Tag]) -> Option<Tag> {
    let mut id = None;
    let mut repeated = false;
    loop {
        let rest = text[at..].trim_start();
        if let Some(after) = rest.strip_prefix("/>") {
            return Some(Tag { span: start..text.len() - after.len(), id: (!repeated).then_some(id?) });
        }
        // White space sets each attribute off.
        if rest.len() == text.len() - at {
            return None;
        }
        let name_end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))?;
        let (name, rest) = rest.split_at(name_end);
        let value = rest.strip_prefix("=\"")?;
        let begin = text.len() - value.len();
        let mut end = begin + value.find('"')?;
        while let Some((inner, more)) = nested.split_last() && inner.span.start < end {
            end = inner.span.end + text[inner.span.end..].find('"')?;
            nested = more;
        }
        at = end + 1;
        if name == "id" {
            repeated = id.is_some();
            id = Some((begin..end, text[begin..end].parse().ok()?));
        }
    }
}

/// One attachment's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRow {
    pub number: AttachmentNumber,
    /// The file's name, without its directory.
    pub name: String,
    /// The media type the backend read from the bytes.
    pub media_type: String,
    pub size: u64,
    /// An image's or a video's size in pixels, read from its header when
    /// the row was written; none for any other file, and for one whose
    /// header does not give it.
    pub pixels: Option<PixelSize>,
    pub blob: BlobRef,
    /// The file it was copied from; none for a file the user sent, for an
    /// upload stored before uploads kept it, and in a share's snapshot.
    pub source: Option<AttachmentSource>,
}

impl AttachmentRow {
    /// The attachment as a reply shows it.
    pub fn description(self) -> ConversationAttachment {
        ConversationAttachment {
            id: self.number.to_string(),
            name: self.name,
            media_type: self.media_type,
            size: self.size,
            width: self.pixels.map(|pixels| pixels.width),
            height: self.pixels.map(|pixels| pixels.height),
            blob: self.blob,
            copies: Vec::new(),
            source: self.source.map(|source| AttachmentSourceDto {
                device: source.device,
                path: source.path,
            }),
        }
    }
}

/// The file of a device an attachment was copied from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentSource {
    /// The device whose runner ran the upload.
    pub device: DeviceId,
    /// The file's full path, as that device writes it.
    pub path: String,
}

/// An attachment's row with who stored it: the node of the agent whose
/// `jush attachment upload` did, a side question's included; none for a
/// file the user sent, or uploaded from a command the user ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAttachment {
    pub row: AttachmentRow,
    pub node: Option<NodeId>,
    /// Extra paths, oldest first. A fork carries them once per blob.
    pub copies: Vec<AttachmentSource>,
}

/// Writes `rows` in `transaction`, the caller's, which gives their numbers
/// or copies them. A retried fork can meet its previous copy, but a number
/// that doesn't name the expected blob isn't a successful write.
pub fn insert(transaction: &Transaction<'_>, rows: &[StoredAttachment]) -> Result<(), StorageError> {
    let mut insert = transaction.prepare_cached(
        "INSERT INTO attachments (number, name, media_type, size, width, height, blob, node_id, source_device, source_path)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (number) DO NOTHING",
    )?;
    for StoredAttachment { row, node, copies } in rows {
        let written = insert.execute(params![
            column(row.number.0),
            row.name,
            row.media_type,
            column(row.size),
            row.pixels.map(|pixels| pixels.width),
            row.pixels.map(|pixels| pixels.height),
            row.blob.as_str(),
            node.as_ref().map(NodeId::as_str),
            row.source.as_ref().map(|source| source.device.as_str()),
            row.source.as_ref().map(|source| source.path.as_str()),
        ])?;
        if written == 0 && read(transaction, row.number)?.is_none_or(|stored| stored.blob != row.blob) {
            return Err(StorageError::Corrupt {
                table: TABLE,
                column: "number",
                reason: format!("{} does not name the file being stored", row.number),
            });
        }
        remember_copies(transaction, row, copies)?;
    }
    Ok(())
}

/// The attachment `number`; none when the conversation has none by it.
pub fn read(
    connection: &Connection,
    number: AttachmentNumber,
) -> Result<Option<AttachmentRow>, StorageError> {
    connection
        .prepare_cached(
            "SELECT number, name, media_type, size, width, height, blob, source_device, source_path
             FROM attachments WHERE number = ?1",
        )?
        .query_row([column(number.0)], |row| Ok(decode_row(row)))
        .optional()?
        .transpose()
}

/// The conversation's first attachment whose bytes are the blob `blob`;
/// none when it has none. A medium a tool showed takes its number, so the
/// same bytes keep one number however often they are shown.
pub fn with_blob(connection: &Connection, blob: &BlobRef) -> Result<Option<AttachmentRow>, StorageError> {
    connection
        .prepare_cached(
            "SELECT number, name, media_type, size, width, height, blob, source_device, source_path
             FROM attachments WHERE blob = ?1 ORDER BY number LIMIT 1",
        )?
        .query_row([blob.as_str()], |row| Ok(decode_row(row)))
        .optional()?
        .transpose()
}

/// The attachments of `numbers` and their extra paths, in number order.
pub fn read_all(
    connection: &Connection,
    numbers: &BTreeSet<AttachmentNumber>,
) -> Result<Vec<(AttachmentRow, Vec<AttachmentSource>)>, StorageError> {
    let mut rows = Vec::new();
    for number in numbers {
        if let Some(row) = read(connection, *number)? {
            rows.push(with_copies(connection, row)?);
        }
    }
    Ok(rows)
}

/// All the new paths of an attachment, even on a duplicate upload.
pub fn remember_copies(
    transaction: &Transaction<'_>, row: &AttachmentRow, copies: &[AttachmentSource],
) -> Result<bool, StorageError> {
    let mut added = false;
    for copy in copies {
        if row.source.as_ref() != Some(copy) {
            added |= remember_copy(transaction, &row.blob, copy)?;
        }
    }
    Ok(added)
}

/// Remember a path once, even when several commands find the same file.
pub fn remember_copy(
    transaction: &Transaction<'_>,
    blob: &BlobRef,
    copy: &AttachmentSource,
) -> Result<bool, StorageError> {
    let inserted = transaction.prepare_cached(
        "INSERT INTO blob_copies (blob, device, path) VALUES (?1, ?2, ?3)
         ON CONFLICT (blob, device, path) DO NOTHING",
    )?.execute(params![blob.as_str(), copy.device.as_str(), copy.path])?;
    Ok(inserted != 0)
}

/// Another number's source is evidence too, never this card's action.
/// The caller can carry the paths in the order they became known.
fn with_copies(
    connection: &Connection, row: AttachmentRow,
) -> Result<(AttachmentRow, Vec<AttachmentSource>), StorageError> {
    let mut statement = connection.prepare_cached(
        "SELECT device, path FROM (
           SELECT source_device AS device, source_path AS path, 0 AS id FROM attachments
             WHERE blob = ?1 AND source_device IS NOT NULL
           UNION ALL SELECT device, path, id FROM blob_copies WHERE blob = ?1
         ) GROUP BY device, path ORDER BY max(id), device, path",
    )?;
    let mut rows = statement.query([row.blob.as_str()])?;
    let mut copies = Vec::new();
    while let Some(source) = rows.next()? {
        let copy = decode_copy(source)?;
        if Some(&copy) != row.source.as_ref() {
            copies.push(copy);
        }
    }
    Ok((row, copies))
}

fn decode_copy(row: &Row<'_>) -> Result<AttachmentSource, StorageError> {
    Ok(AttachmentSource {
        device: decode("blob_copies", "device", DeviceId::try_from(row.get::<_, String>("device")?))?,
        path: row.get("path")?,
    })
}

/// The owner's descriptions. A share uses `description` alone, on a row
/// read from its snapshot without a source.
pub fn descriptions(
    connection: &Connection,
    numbers: &BTreeSet<AttachmentNumber>,
    blobs: &BTreeSet<BlobRef>,
) -> Result<Vec<ConversationAttachment>, StorageError> {
    let mut rows = read_all(connection, numbers)?;
    for blob in blobs {
        if let Some(row) = with_blob(connection, blob)? && !numbers.contains(&row.number) {
            rows.push(with_copies(connection, row)?);
        }
    }
    Ok(rows.into_iter().map(|(row, copies)| {
        let mut description = row.description();
        description.copies = copies.into_iter().rev()
            .map(|copy| AttachmentSourceDto { device: copy.device, path: copy.path }).collect();
        description
    }).collect())
}

/// The two independently increasing cursors of an open page. An upload
/// can give a user-sent attachment its first device copy without taking a
/// new attachment number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttachmentCursor {
    pub number: u64,
    pub copy: u64,
}

/// The descriptions added since the page opened or last caught up.
pub fn uploaded_after(connection: &Connection, after: AttachmentCursor) -> Result<Vec<ConversationAttachment>, StorageError> {
    let mut statement = connection.prepare_cached(
        "SELECT number FROM attachments WHERE number > ?1 AND node_id IS NOT NULL
         UNION SELECT min(number) FROM attachments WHERE blob IN
            (SELECT blob FROM blob_copies WHERE id > ?2) GROUP BY blob ORDER BY 1",
    )?;
    let mut rows = statement.query(params![column(after.number), column(after.copy)])?;
    let mut numbers = BTreeSet::new();
    while let Some(row) = rows.next()? {
        numbers.insert(AttachmentNumber(decode(TABLE, "number", u64::try_from(row.get::<_, i64>(0)?))?));
    }
    descriptions(connection, &numbers, &BTreeSet::new())
}

/// The attachment `number` as the snapshot of the share `token` keeps it;
/// none when it keeps none by it.
pub fn read_shared(
    connection: &Connection,
    token: &str,
    number: AttachmentNumber,
) -> Result<Option<AttachmentRow>, StorageError> {
    connection
        .prepare_cached(
            "SELECT number, name, media_type, size, width, height, blob,
               NULL AS source_device, NULL AS source_path
             FROM share_attachments WHERE token = ?1 AND number = ?2",
        )?
        .query_row(params![token, column(number.0)], |row| Ok(decode_row(row)))
        .optional()?
        .transpose()
}

/// The latest attachment and copy, zero before the first of each.
/// Numbers are given and their rows written in one transaction, so every
/// number up to it that has no row never will.
pub fn last(connection: &Connection) -> Result<AttachmentCursor, StorageError> {
    let (number, copy): (i64, i64) = connection.prepare_cached(
        "SELECT coalesce((SELECT max(number) FROM attachments), 0),
                coalesce((SELECT max(id) FROM blob_copies), 0)",
    )?.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(AttachmentCursor {
        number: decode(TABLE, "number", u64::try_from(number))?,
        copy: decode("blob_copies", "id", u64::try_from(copy))?,
    })
}

/// Every attachment of the conversation, by number, with who stored it,
/// which a Fork copies into its destination.
pub fn all(connection: &Connection) -> Result<Vec<StoredAttachment>, StorageError> {
    let mut copies = BTreeMap::<String, Vec<AttachmentSource>>::new();
    let mut paths = connection.prepare_cached("SELECT blob, device, path FROM blob_copies ORDER BY id")?;
    let mut sources = paths.query([])?;
    while let Some(source) = sources.next()? {
        copies.entry(source.get("blob")?).or_default().push(decode_copy(source)?);
    }
    let mut statement = connection.prepare_cached(
        "SELECT number, name, media_type, size, width, height, blob, node_id, source_device, source_path
         FROM attachments ORDER BY number",
    )?;
    let mut rows = statement.query([])?;
    let mut attachments = Vec::new();
    while let Some(row) = rows.next()? {
        let node: Option<String> = row.get("node_id")?;
        attachments.push(StoredAttachment {
            copies: copies.remove(&row.get::<_, String>("blob")?).unwrap_or_default(),
            row: decode_row(row)?,
            node: node.map(|node| decode(TABLE, "node_id", NodeId::try_from(node))).transpose()?,
        });
    }
    Ok(attachments)
}

/// A count as the INTEGER column holds it. Numbers come from a sequence and
/// sizes are at most an upload's, far below the column's range.
fn column(value: u64) -> i64 {
    i64::try_from(value).expect("an attachment's number and size fit the column")
}

fn decode_row(row: &Row<'_>) -> Result<AttachmentRow, StorageError> {
    let number = decode(TABLE, "number", u64::try_from(row.get::<_, i64>("number")?))?;
    Ok(AttachmentRow {
        number: AttachmentNumber(number),
        name: row.get("name")?,
        media_type: row.get("media_type")?,
        size: decode(TABLE, "size", u64::try_from(row.get::<_, i64>("size")?))?,
        pixels: decode_pixels(row)?,
        blob: decode(
            TABLE,
            "blob",
            BlobRef::try_from(row.get::<_, String>("blob")?),
        )?,
        source: decode_source(row)?,
    })
}

/// A row's source, which it holds both halves of or neither.
fn decode_source(row: &Row<'_>) -> Result<Option<AttachmentSource>, StorageError> {
    let device: Option<String> = row.get("source_device")?;
    let path: Option<String> = row.get("source_path")?;
    match (device, path) {
        (Some(device), Some(path)) => Ok(Some(AttachmentSource {
            device: decode(TABLE, "source_device", DeviceId::try_from(device))?,
            path,
        })),
        (None, None) => Ok(None),
        _ => decode(TABLE, "source_path", Err("a row holds a source's device and path, or neither")),
    }
}

/// A row's width and height, which it holds both or neither of.
fn decode_pixels(row: &Row<'_>) -> Result<Option<PixelSize>, StorageError> {
    let width: Option<u32> = row.get("width")?;
    let height: Option<u32> = row.get("height")?;
    match (width, height) {
        (Some(width), Some(height)) => Ok(Some(PixelSize { width, height })),
        (None, None) => Ok(None),
        _ => decode(TABLE, "height", Err("a row holds a width and a height, or neither")),
    }
}

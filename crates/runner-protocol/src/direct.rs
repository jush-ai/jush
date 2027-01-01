//! A direct channel between a page and its device's runner
//! (`crates/runner-direct/src/lib.rs`): what the backend's introduction tells the runner,
//! and each operation's channel as the page and the runner speak it, its
//! header, answers and limits. The page receives these types too.

use std::collections::BTreeMap;
use std::time::Duration;

use jush_command_protocol::{
    ColorScheme, CommandLocale, PackageDescriptor, conversation_name, without_nul,
};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use jush_shared_types::ReadAt;

use crate::files::{DirectoryEntry, Drive, FileWatchRequest};

/// The most bytes of one binary message on a channel: a data channel's own
/// messages are limited by the browsers and by SCTP.
pub const MESSAGE_BYTES: usize = 64 * 1024;
/// The most bytes either end keeps queued on one channel; it writes more as
/// the queue drains, so that a channel holds a bounded amount in memory.
/// Larger queues measured slower, not faster.
pub const QUEUE_BYTES: usize = 256 * 1024;
/// The most bytes the runner keeps queued on a live view's `video` channel,
/// so that a view the network cannot keep up with does not hold frames without
/// end: the view's own window, not the queue, limits it
/// (`crates/runner-direct/src/lib.rs`).
pub const VIDEO_QUEUE_BYTES: usize = 2 * 1024 * 1024;
/// The most peers a runner keeps; it refuses another offer with `busy`. Each
/// peer holds sockets and a thread of the runner.
pub const MAX_PEERS: usize = 8;
/// The most channels one peer keeps open; another is refused with `busy`. A
/// page's peer's share one SCTP association, whose streams are limited.
pub const MAX_CHANNELS: usize = 64;
/// How long the page waits for a peer to connect, and the runner keeps one
/// that has not.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A transfer that makes no progress, on either path, releases its resources.
/// As with nginx's send timeout, a slow reader that keeps up can go on.
pub const TRANSFER_IDLE: Duration = Duration::from_secs(60);
/// The unit of a content index. A seek checks at most two extra blocks,
/// and one upload window of digests covers 256 GiB.
pub const READ_BLOCK_BYTES: u64 = 1024 * 1024;
/// How long a watch channel stays silent before it says `heartbeat`, as the
/// relay's watch does.
pub const WATCH_HEARTBEAT: Duration = Duration::from_secs(30);

/// The label of a peer's probe channel, unordered and never retransmitted,
/// on which the runner sends back each message as it arrives.
pub const PROBE_LABEL: &str = "probe";

/// The probes a measurement of a direct path and its relay sends on each,
/// a page's (`packages/web/src/direct/measure.ts`) and a pair of runners'
/// (`crates/runner-direct/src/measure.rs`) alike.
pub const MEASURE_PROBES: usize = 20;
/// The time between a measurement's probes.
pub const PROBE_EVERY: Duration = Duration::from_millis(100);
/// How long a probe may take before it counts as lost.
pub const PROBE_LOST: Duration = Duration::from_secs(2);
/// The most probes the direct path may lose and be no worse than the relay.
pub const WORSE_LOST_PROBES: usize = 1;
/// How much slower than the relay's the direct path's latency may be.
pub const WORSE_LATENCY: Duration = Duration::from_millis(20);

/// The most STUN servers a backend names: a browser's ICE agent asks each one.
pub const MAX_STUN_URLS: usize = 8;
/// The most characters of a candidate a page or a runner trickles: a decoded
/// candidate is not trusted to be short.
pub const CANDIDATE_CHARS: usize = 512;

/// A STUN server pages and runners ask for the address the internet sees
/// them at (`crates/runner-direct/src/lib.rs`), as a `stun:` URL:
/// `stun:host` or `stun:host:port`, port 3478 when it names none (RFC 7064),
/// with an IPv6 host in brackets. The page passes it to the browser as it
/// is; the runner resolves its host.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StunUrl {
    url: String,
    host: String,
    port: u16,
}

/// Why text is no `stun:` URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a stun: URL, such as stun:stun.cloudflare.com:3478")]
pub struct NotAStunUrl(String);

/// The port of a STUN server whose URL names none.
pub const STUN_PORT: u16 = 3478;

impl StunUrl {
    /// The server's host: a name, an IPv4 address, or an IPv6 address
    /// without its brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn as_str(&self) -> &str {
        &self.url
    }
}

impl TryFrom<String> for StunUrl {
    type Error = NotAStunUrl;

    fn try_from(url: String) -> Result<Self, Self::Error> {
        let invalid = || NotAStunUrl(url.clone());
        let rest = url
            .strip_prefix("stun:")
            .filter(|rest| !rest.starts_with('/'))
            .ok_or_else(invalid)?;
        let (host, port) = match rest.strip_prefix('[') {
            Some(bracketed) => {
                let (host, after) = bracketed.split_once(']').ok_or_else(invalid)?;
                host.parse::<std::net::Ipv6Addr>().map_err(|_| invalid())?;
                let port = match after {
                    "" => None,
                    after => Some(after.strip_prefix(':').ok_or_else(invalid)?),
                };
                (host, port)
            }
            None => match rest.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            },
        };
        let named = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
        if !named {
            return Err(invalid());
        }
        let port = match port {
            Some(port) => port.parse::<u16>().ok().filter(|port| *port != 0).ok_or_else(invalid)?,
            None => STUN_PORT,
        };
        Ok(Self {
            host: host.to_owned(),
            port,
            url,
        })
    }
}

impl std::str::FromStr for StunUrl {
    type Err = NotAStunUrl;

    fn from_str(url: &str) -> Result<Self, Self::Err> {
        Self::try_from(url.to_owned())
    }
}

impl From<StunUrl> for String {
    fn from(url: StunUrl) -> Self {
        url.url
    }
}

impl std::fmt::Display for StunUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.url)
    }
}

impl JsonSchema for StunUrl {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "StunUrl".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "string", "pattern": "^stun:" })
    }
}

/// The user stream a stream name opens: an operation of a published package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResidentBinding {
    #[garde(dive)]
    pub package: PackageDescriptor,
    #[garde(length(min = 1))]
    pub operation: String,
}

/// What the runner needs of the introducing user to act as the relay
/// would, which only the backend knows: the user streams the user's
/// plugins declare, by name, and the locale and color scheme a command of
/// the user's receives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Introduction {
    /// The backend's id for this introduction. The page cannot select
    /// one on a channel. Losing it ends the controls it admitted.
    #[garde(length(min = 1))]
    pub peer: String,
    #[garde(dive)]
    pub streams: BTreeMap<String, ResidentBinding>,
    #[garde(dive)]
    pub locale: CommandLocale,
    #[garde(skip)]
    pub color_scheme: ColorScheme,
}

/// Whom the backend introduces to a runner: a page of the device's owner,
/// with what the runner needs of the user, or another runner of the owner's,
/// by its device, for a port forward or a pipe between the two
/// (`crates/runner-direct/src/pairs.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Introduced {
    Page {
        /// The page's offer.
        #[garde(length(min = 1))]
        sdp: String,
        #[garde(dive)]
        page: Introduction,
        /// The page's peer for live views, whose association runs without
        /// SCTP's congestion window and carries only their `stream` and
        /// `video` channels (`crates/runner-direct/src/lib.rs`).
        #[serde(default)]
        #[garde(skip)]
        live: bool,
    },
    Runner {
        /// The offering runner's end of the peer.
        #[garde(dive)]
        end: crate::pairs::PairEnd,
        #[garde(length(min = 1))]
        device: String,
        /// The pair's route, which the answering runner may not have heard
        /// otherwise: only a forward's listening end and a pipe's source
        /// ask for a path.
        #[garde(skip)]
        route: crate::pairs::PairRoute,
    },
}

/// A runner's answer to an offer, to a page's in kind and to a runner's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerAnswer {
    Page {
        #[garde(length(min = 1))]
        sdp: String,
    },
    Runner {
        /// The answering runner's end of the peer.
        #[garde(dive)]
        end: crate::pairs::PairEnd,
    },
}

/// A credit on a page's channel that grants it
/// (`crates/runner-direct/src/channel.rs`): the receiver lets the sender send
/// `grant` bytes more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub grant: u32,
}

/// Why a runner did not answer an offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfferRefusal {
    /// The runner keeps as many peers as it may.
    Busy,
    /// The offer is not one the runner can answer.
    InvalidOffer,
}

/// A window control carries the arguments of one command, never its input stream.
pub const CONTROL_ARGUMENT_BYTES: usize = jush_command_protocol::MAX_METADATA_BYTES;

/// The only part of a control request the backend sees. An unnamed
/// device means the primary at admission, not any reachable device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowControl {
    #[garde(custom(conversation_name))]
    pub conversation: String,
    #[garde(length(min = 1))]
    pub plugin: String,
    #[garde(length(min = 1))]
    pub method: String,
    #[garde(skip)]
    pub primary: bool,
}

/// A control first answers `Opened` when the backend has admitted it.
/// Only then does the page send the JSON arguments and `WriteEnd`. The
/// second answer counts the bytes of JSON or gives the plugin's refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlReply {
    Result { length: u32 },
    Refused { reason: String, message: String },
    Failed {},
}

/// A document already held by the page needs only a content check. An
/// image needs its bytes, up to the space left in the preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HtmlRead {
    Document {
        #[garde(skip)]
        digest: jush_shared_types::BlobRef,
    },
    Image {
        #[garde(range(min = 1, max = crate::wire::UPLOAD_CHUNK_BYTES))]
        length: u64,
    },
}

/// One browser buffer, reused for every attempt at this interval. The
/// relay and direct channel both check its whole digest, even on a suffix.
pub const UPLOAD_WINDOW_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UploadWindow {
    #[garde(range(min = 1, max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub attempt: u64,
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub offset: u64,
    #[garde(skip)]
    pub digest: jush_shared_types::BlobRef,
}

/// The position after the stage owner finished any pending write. A
/// conflict leaves it to the page to send the suffix in a newer attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WindowReceipt {
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub offset: u64,
    pub conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum UploadState {
    Opening,
    Receiving {
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        offset: u64,
    },
    Ready,
    Publishing,
    Published,
    Cancelled,
    Failed { error: ChannelError },
    /// There is no evidence that another write would be safe.
    Unknown,
}

impl UploadState {
    pub fn settled(&self) -> bool {
        matches!(self, Self::Published | Self::Cancelled | Self::Failed { .. } | Self::Unknown)
    }
}

/// The page's first message on a channel: the operation, and the
/// conversation it acts for with the directory its work starts in, as the
/// conversation's summary names them (`crates/runner-direct/src/lib.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(
    tag = "op",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ChannelHeader {
    Control {
        #[garde(dive)]
        control: WindowControl,
    },
    /// Opens the user stream `stream`; its input bytes follow. A live
    /// view's names the `video` channel opened for it on a live peer, which
    /// carries its pictures' chunks and their acknowledgements.
    Stream {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1))]
        stream: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        #[schemars(with = "Option<BTreeMap<String, serde_json::Value>>")]
        args: Option<serde_json::Map<String, serde_json::Value>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        video: Option<u32>,
    },
    /// A live view's `video` channel, reliable and unordered, which the
    /// runner answers with [`VideoOpened`]; the view's `stream` then names
    /// it.
    Video {},
    /// A file's bytes from `offset`, `length` of them or to the end; a
    /// `version` the file no longer has answers `file_changed`.
    Read {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1), custom(without_nul))]
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        offset: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        length: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1)))]
        version: Option<String>,
        /// Only pages that grant back the bytes they consume ask for credit.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[garde(skip)]
        credit: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(dive)]
        proof: Option<ReadProof>,
    },
    /// A local resource of an HTML document. Read the URL's decoded place
    /// from the device root, not a relative path from the working directory.
    Html {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1), custom(without_nul))]
        place: String,
        #[garde(dive)]
        read: HtmlRead,
    },
    /// Only the snapshot `copy` names can answer this request.
    Blob {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(dive)]
        copy: BlobCopy,
    },
    /// Only the peer the backend admitted can supply this window. No
    /// page channel can choose a destination or publish a staged upload.
    Upload {
        #[garde(length(equal = 32))]
        ticket: String,
        #[garde(dive)]
        window: UploadWindow,
    },
    /// Writes the bytes that follow to `path`, then `{ end: true }`.
    Write {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1), custom(without_nul))]
        path: String,
        #[garde(skip)]
        replace: bool,
    },
    /// A file's text, unless the file still has the `version` named.
    Text {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1), custom(without_nul))]
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1)))]
        version: Option<String>,
    },
    /// The conversation's Git read, optionally rooted at another working tree.
    Git {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        directory: Option<crate::files::AbsolutePath>,
        #[garde(dive)]
        query: crate::files::GitQuery,
    },
    /// A file at a revision or both sides of its change, as on the relay.
    GitFile {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        directory: Option<crate::files::AbsolutePath>,
        #[garde(skip)]
        file: crate::files::GitFile,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        range: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[garde(skip)]
        head: bool,
    },
    /// A directory's entries. Without a path, list the conversation's
    /// directory, or home for a device picker (no conversation or cwd).
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(custom(conversation_name)))]
        conversation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1), custom(without_nul)))]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1), custom(without_nul)))]
        path: Option<String>,
        /// Older pages need the entire listing in one message.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[garde(skip)]
        body: bool,
    },
    /// The device's Windows logical drives; empty on Unix.
    Drives {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(custom(conversation_name)))]
        conversation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1), custom(without_nul)))]
        cwd: Option<String>,
    },
    /// Makes a directory with its parents.
    Mkdir {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(custom(conversation_name)))]
        conversation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1), custom(without_nul)))]
        cwd: Option<String>,
        #[garde(length(min = 1), custom(without_nul))]
        path: String,
    },
    /// Deletes a file, or a directory with everything in it.
    Delete {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1), custom(without_nul))]
        path: String,
    },
    /// Searches the names and the text of the files under `root`
    /// (`crates/runner-protocol/src/search.rs`): the runner answers
    /// [`Opened`], then the search's lines as bytes, until the search ends or
    /// the channel closes.
    Search {
        #[garde(custom(conversation_name))]
        conversation: String,
        #[garde(length(min = 1), custom(without_nul))]
        cwd: String,
        #[garde(length(min = 1), custom(without_nul))]
        root: String,
        #[garde(dive)]
        query: crate::search::SearchQuery,
    },
    /// The file watch; `subscribe`, `unsubscribe` and `renew` messages
    /// follow, as on the relay.
    Watch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(custom(conversation_name)))]
        conversation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(inner(length(min = 1), custom(without_nul)))]
        cwd: Option<String>,
        /// Outside a working tree, including a home directory on a second device.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[garde(skip)]
        outside: bool,
    },
}

/// The original interval `[start, end)` and the evidence for joining
/// its next bytes to an earlier read, never authority to read a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct ReadProof {
    #[garde(skip)]
    pub stamp: jush_shared_types::BlobRef,
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub start: u64,
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub end: u64,
    #[garde(skip)]
    pub check: ReadCheck,
}

/// On the first move the reader knows only what it has received. From
/// then on it holds the digest the runner made in that same pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadCheck {
    Prefix { hash: jush_shared_types::BlobRef },
    Interval { hash: jush_shared_types::BlobRef },
}

/// A change to the open file invalidates the stamp. Only an answer that
/// verified a proof also names the digest of the original interval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadMark {
    pub stamp: jush_shared_types::BlobRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<jush_shared_types::BlobRef>,
    /// The exact bytes returned by the resumed request, checked before
    /// the worker hands them to the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<jush_shared_types::BlobRef>,
}

/// A candidate path and the immutable content it must hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct BlobCopy {
    #[garde(length(min = 1), custom(without_nul))]
    pub path: String,
    #[garde(skip)]
    pub blob: jush_shared_types::BlobRef,
    #[garde(range(min = 1, max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub size: u64,
    #[garde(dive)]
    pub read: BlobRead,
}

/// The page pulls at most one upload window at a time so the browser's
/// receive queue cannot grow to hold a movie a player has paused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BlobRead {
    Original {
        #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        offset: u64,
        #[garde(range(min = 1, max = crate::wire::UPLOAD_CHUNK_BYTES))]
        length: u64,
    },
    Preview {
        #[garde(skip)]
        preset: jush_shared_types::preview::BlobPreview,
    },
}

/// The data channel's subprotocol opts into a local check or a sealed
/// window. An older runner still understands the unmodified blob request.
pub const BLOB_CHECK: &str = "jush.blob.check.v1";
pub const BLOB_SEALED: &str = "jush.blob.v1";

/// Only the authenticated channel carries these values. `binding` confirms
/// the runner's ICE address and the browser's UDP port, not a URL to follow.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BlobDelivery {
    /// The bytes still follow on this channel. The GET has an empty body.
    Check { binding: String, ticket: String },
    /// The GET carries one checked window and its GCM tag. Key and nonce
    /// are standard Base64, fresh for this window.
    Sealed { binding: String, ticket: String, key: String, nonce: String },
}

impl std::fmt::Debug for BlobDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::Check { .. } => "Check", Self::Sealed { .. } => "Sealed" })
    }
}

/// The plaintext byte count. A poster also names its source's dimensions
/// after rotation, as the server's header does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct BlobOpened {
    #[garde(range(min = 1, max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<BlobDelivery>,
}

/// The page's last message on a `write` or `control` channel: the bytes are complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct WriteEnd {
    pub end: bool,
}

/// The page's message on a user stream, a direct `stream` channel or a
/// relayed stream's socket, in the user stream's own layer beside the
/// plugin's bytes: whether anyone watches it now. A stream starts watched; one
/// that is not keeps no conversation, device or Cloud active
/// (`crates/backend-user-shard/src/lifecycle/mod.rs`), and the page keeps it
/// open to show what it last showed at once when it is watched again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct StreamWatched {
    pub watched: bool,
}

/// A text message the page sends on a channel after its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageMessage {
    WriteEnd(WriteEnd),
    Watch(FileWatchRequest),
}

/// The runner's first message when it refuses an operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelRefusal {
    pub error: ChannelError,
}

/// Why an operation failed: the code and HTTP status the relay's route
/// answers for the same failure, and the runner's words. A `text` of a file
/// that is binary or too large also carries the file's version and the
/// device's number before it read, as the relay's 415 and 413 carry its ETag
/// and `X-Jush-Read-At`, since such a file is an answer like any other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelError {
    pub code: ChannelErrorCode,
    pub status: u16,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<ReadAt>,
}

impl ChannelError {
    pub fn new(code: ChannelErrorCode, status: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
            version: None,
            read_at: None,
        }
    }

    /// Identical write failures on the direct channel and at the shard.
    pub fn write(code: Option<&str>, message: String) -> Self {
        use crate::files::FsFailure;
        use ChannelErrorCode::*;
        match code {
            Some("EISDIR") => Self::new(IsDirectory, 409, "A directory is at this path"),
            Some("EEXIST") => Self::new(FileExists, 409, "A file is already at this path"),
            _ => match FsFailure::of(code) {
                FsFailure::NotFound => Self::new(FsError, 404, message),
                FsFailure::Forbidden => Self::new(FsError, 403, message),
                FsFailure::Failed => Self::new(DeviceOperationFailed, 500, message),
            },
        }
    }

    /// Git's wire codes have the same meaning on both paths. Only history
    /// reads use not_found for a missing branch or commit.
    pub fn git(code: &str, message: String, history: bool, at: ReadAt) -> Self {
        use ChannelErrorCode::*;
        let (code, status) = match code {
            "ENOENT" if history => (NotFound, 404),
            "ENOENT" => (FsError, 404),
            "EACCES" | "EPERM" => (FsError, 403),
            "timeout" => (ChangesTimeout, 503),
            "not_repository" => (NotRepository, 409),
            "ambiguous" => (Ambiguous, 409),
            "too_large" => (FileTooLarge, 413),
            "not_text" => (NotText, 415),
            _ => (ChangesFailed, 500),
        };
        Self { read_at: Some(at), ..Self::new(code, status, message) }
    }

    /// The failure as an answer of the file at `version`, read at `read_at`.
    pub fn of_file(mut self, version: String, read_at: ReadAt) -> Self {
        self.version = Some(version);
        self.read_at = Some(read_at);
        self
    }
}

/// The codes a channel's refusal carries, spelled as the relay's
/// `ErrorCode` spells them, and `busy` for a peer at its limit of channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelErrorCode {
    FsError,
    FileChanged,
    IsDirectory,
    FileExists,
    ProtectedPath,
    FileTooLarge,
    NotText,
    DirectoryTooLarge,
    NotFound,
    ChangesTimeout,
    NotRepository,
    Ambiguous,
    ChangesFailed,
    DeviceOperationFailed,
    UnknownStream,
    /// No control has run. Ask the ordinary route, which can give the
    /// reason for refusal or serve a binding unavailable to this peer.
    ControlUnavailable,
    /// A sealed window couldn't be prepared. Don't send ordinary bytes
    /// until the consumer has actually asked for that range.
    LocalUnavailable,
    StreamFailed,
    InvalidMessage,
    /// The answer is larger than one message on the channel carries; the
    /// relay, whose messages are larger, answers it.
    TooLarge,
    Busy,
}

/// The runner's first message when it carries out an operation that
/// answers nothing more: `stream`, `write`, `mkdir`, `delete`, `watch` and
/// `search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    pub ok: bool,
}

impl Opened {
    pub fn new() -> Self {
        Self { ok: true }
    }
}

impl Default for Opened {
    fn default() -> Self {
        Self::new()
    }
}

/// A `video` channel's answer: its number on the peer, which the view's
/// `stream` names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoOpened {
    pub ok: bool,
    pub id: u32,
}

/// A `read`'s answer: the file's size, version and modification time,
/// which the relay's raw route answers in `Last-Modified`, and the device's
/// number before it read, as the relay's `X-Jush-Read-At`; its bytes follow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct ReadOpened {
    pub ok: bool,
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub size: u64,
    pub version: String,
    pub modified_at: jush_shared_types::Timestamp,
    pub read_at: ReadAt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<ReadMark>,
}

impl ReadOpened {
    /// The answer for a file of `size` bytes at `version`, modified at
    /// `modified` and read at `read_at`; none for a time out of range.
    pub fn new(size: u64, version: String, modified: crate::wire::Timestamp, read_at: ReadAt, mark: Option<ReadMark>) -> Option<Self> {
        Some(Self {
            ok: true,
            size,
            version,
            mark,
            modified_at: jush_shared_types::Timestamp::from_millisecond(modified.0).ok()?,
            read_at,
        })
    }
}

/// A single answer sent in pieces. The receiver must see exactly `length`
/// bytes, including for an empty file, before publishing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct BodyOpened {
    pub ok: bool,
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub length: u64,
    /// The complete revision's size, including on HEAD and unsatisfiable ranges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub size: Option<u64>,
    pub read_at: ReadAt,
}

/// A `text`'s answer: the file's version, whether it is the one the header
/// named, in which case no text follows, and the device's number before it
/// read, as the relay's `X-Jush-Read-At`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub struct TextOpened {
    pub ok: bool,
    pub version: String,
    pub unchanged: bool,
    #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub length: u64,
    pub read_at: ReadAt,
}

/// A `list`'s answer, the relay's `{ path, home, entries }`, with the
/// device's number before it listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listed {
    pub ok: bool,
    pub path: String,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "jush_shared_types::Nullable<String>")]
    pub home: Option<String>,
    pub entries: Vec<DirectoryEntry>,
    pub read_at: ReadAt,
}

/// A `drives` answer, the relay's `{ drives }`, with the device's number
/// before it listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DrivesListed {
    pub ok: bool,
    pub drives: Vec<Drive>,
    pub read_at: ReadAt,
}

/// Why the backend did not introduce a runner to the other runner of a
/// forward: that runner refused the offer, or the two may not talk
/// directly now, its runner not connected included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialRefusal {
    Busy,
    InvalidOffer,
    Unavailable,
}

serde_plain::derive_display_from_serialize!(OfferRefusal);
serde_plain::derive_display_from_serialize!(ChannelErrorCode);

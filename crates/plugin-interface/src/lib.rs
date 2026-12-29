//! The plugin contract and nothing that implements it.
//!
//! A plugin is a factory, shared by every shard thread, that carries its
//! manifest and makes one instance per user core. An instance receives
//! requests as data and acts only through its port, whose every operation is
//! one message and one answer.
//!
//! A plugin linked into the backend passes the messages as Rust values. A
//! program's plugin takes the same messages as JSON over a lane of each core's
//! connection, each numbered by its request ([`wire`]).
//!
//! ```text
//!                  Request, Reply, port messages (this crate's types)
//! plugin host  <------------------------------------------------>  plugin
//!              linked in: a call of the trait, messages as Rust values
//!              a program's: the same messages as JSON, on a lane
//! ```
//!
//! # Messages only
//!
//! Everything a plugin receives is a message, so no plugin ever receives a live
//! object: no device handle, no callback into the backend, no reference to a
//! session or a core. That is:
//!
//! - what lets a program's plugin, in any language, take the same messages
//!   over a lane;
//! - why a plugin's values change by versioned compare-and-set rather than by a
//!   callback inside a transaction;
//! - why a plugin names the directories a device must hold instead of writing to
//!   a device.
//!
//! # Rules
//!
//! Three rules keep the two transports the same:
//!
//! - Every message type is serializable and has a JSON Schema (serde and
//!   schemars), so a type that could not cross a wire does not compile into the
//!   contract, and a program's side of it is generated (`bun run contracts`).
//! - A plugin that runs over a port depends only on contracts. A built-in
//!   plugin's native hooks are separate and never travel over this port.
//! - A service joins the port when a plugin needs it, as devices did, and never
//!   as an operation shaped for one plugin among the others.
//!
//! A blob a value or a directory names is never removed while it names it.
//!
//! This crate must not implement a plugin or a transport to a process, depend
//! on the agent's crates, or carry a live object in any message.

mod conversation_sender;
mod conversations;
mod manifest;
mod plugin;
mod port;
mod providers;
mod realtime;
mod request;
mod stops;
mod subagents;
mod web;
pub mod wire;

pub use jush_shared_types::{ContextBlockKind, ContextPlace, ContextRole};
pub use manifest::{
    Commands, Constant, JUSH_ROOT, JUSH_SUMMARY, EXECUTION_SOURCE, Feature, Manifest, Method, OAuth, Page,
    Placement, PluginId, PluginIdError, ReplyBlock, Scope, State, Stream,
};
pub use web::{
    SecretName, SecretNameError, StoredSecret, WebFailure, WebHeader, WebMethod, WebRequest,
    WebResponse,
};
pub use conversation_sender::{ConversationSender, conversation_notice_lead};
pub use conversations::{
    AgentFacts, AncestorAgent, CallingAgent, CommandRun, ConversationFacts, Delivery, EndedTurn, Reach, SavedRest, ScratchFile, TranscriptAt,
    TurnError, TurnStanding,
    conversation_name, delivered, first_bytes, turn_end_words,
};
pub use plugin::{CommandPlugin, NoRequests, Plugin, PluginFactory, PluginFile, PortHandled, decode_args};
pub use port::{
    COMMAND_SETTINGS, CallKind, DirectoryFile, DirectoryPath, DeviceDirectory, PluginPort, PluginTransport, PortAnswer, PortFailure, PortMessage, PortRefusal,
    CoreDevice, DeviceFacts, GitEntry, GitFile, GitRefusal, GitTree, Machine, MachineGpu, MachineUsage,
    DeviceReport, StoredReport, StoredValue,
};
pub use providers::{
    AskedVideo, AudioAsk, AudioFacts, AudioFileFormat, AudioOption, AudioVoices, MadeAudio, PcmShape, VoiceInfo,
    CustomSizeRule, EntryStatus, ImageAsk, ImageAspect, ImageFacts, ImageFormat, ImageGifAsk, ImageInput, ImageKind,
    ImageSizeAsk, MadeImage,
    MadeVideo, MediaListing, MediaModel, MediaPrice, MediaRefusal, MediaUnlisted, ModelEntry, PriceRate, Unable,
    SentSource, VideoAsk, VideoChange, VideoFacts, VideoResolution, VideoSourceAsk, VideoStep,
};
pub use realtime::{RealtimeAsk, RealtimeRefusal, RealtimeSession};
pub use request::{PluginError, Reply, Request, RunAction, RunMessage, ShellDevice, SourceBlock, WatchSubject};
pub use stops::{Stops, Tidied};
pub use subagents::{OfferedModel, OfferedProfile, SubagentOffer};
/// What a project or home search names to watch (`Reply::Search`).
pub use jush_web_api_protocol::files::SubscriptionKind;
/// What a plugin asks the user's small model ([`PortMessage::AskModel`]).
pub use jush_web_api_protocol::small_requests::SmallAsk;
/// Whose core an instance serves (`PluginFactory::instance`).
pub use jush_web_api_protocol::ids::UserId;

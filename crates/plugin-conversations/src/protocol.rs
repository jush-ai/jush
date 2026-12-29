//! What the plugin and the server that runs it say to each other
//! (`PortMessage::Starter`): the conversation list is the server's, which
//! reads and changes it for the plugin, and hears through the plugin what the
//! core tells of a conversation.

use jush_conversation_lane_protocol::CacheMiss;
use jush_conversation_list_protocol::encode;
use jush_plugin_interface::{EndedTurn, PluginPort, PortFailure};
use jush_shared_types::{AgentMessage, BlockId, Currency, InputGuard, Labels, NodeId, SourceFacts, Timestamp, TurnId};
use jush_web_api_protocol::conversations::{ConversationStatus, CostWindow};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use jush_web_api_protocol::usage::CallSum;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The server supplies the plugin identity and the time, and carries
/// attachments from the actual author to the actual recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub from: ConversationId,
    pub to: ConversationId,
    pub id: TurnId,
    pub text: String,
    pub lead: String,
    pub facts: SourceFacts,
    pub labels: Labels,
    pub assignment: Option<TurnId>,
}

/// A lost answer is neither of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Posted {
    Rejected(String),
    Delivered { waits_until: Option<Timestamp> },
}

/// What the plugin asks of the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ToServer {
    Author { conversation: ConversationId },
    Numbered { conversation: ConversationId, number: u64 },
    Post { post: Box<Post> },
    Register { job: String, wake: Box<crate::wakes::Wake> },
    Waiting { sender: ConversationId, guard: Option<InputGuard> },
    Prepare { from: ConversationId, to: ConversationId, text: String },
    /// A prepared notice from a release that did not keep its timestamp.
    PreparedAt { to: ConversationId, id: BlockId },
    Reply { sender: ConversationId, guard: Option<InputGuard>, message: Box<AgentMessage> },
    /// A page of the user's conversations, those `query` finds as the app's
    /// Search does, or every one without it; answered with a
    /// [`ListedPage`].
    List {
        query: Option<String>,
        /// A single page for this project, with active and archived roots listed separately.
        project: Option<ProjectId>,
        /// Only the archived ones, last archived first.
        archived: bool,
        /// From 1.
        page: u64,
    },
    /// The other roots in an active pool's project, or null outside a pool.
    Peers { conversation: ConversationId },
    /// The user's projects, answered as a list of [`ProjectRow`].
    Projects {},
    /// Titles `conversation`; answered with null.
    Rename { conversation: ConversationId, title: String },
    /// Creates a conversation that starts where `from`, whose agent asked for
    /// it, works, or in `project`, with `from`'s settings. Without `title` it
    /// is titled from `brief`, its first message, which the plugin sends.
    /// Answered with [`Created`].
    New {
        from: ConversationId,
        project: Option<ProjectId>,
        title: Option<String>,
        brief: String,
    },
    /// What `conversation`'s calls to model vendors cost; answered with a
    /// [`CostAnswer`], null for a conversation the user does not have.
    Cost { conversation: ConversationId },
    /// Work is about to start in `conversation`, by a message of the user's
    /// that says `message` when one starts it: the list titles an untitled
    /// conversation from it. Answered with the reason it may not start, null
    /// when it may.
    Starting {
        conversation: ConversationId,
        message: Option<String>,
    },
    /// `conversation` started or stopped running, and `last_turn` is its
    /// latest turn that ended. Once it stopped, `asked_turn` is the last of
    /// those the user asked for and has yet to see, which its row shows as
    /// unread. Answered with null.
    Running {
        conversation: ConversationId,
        running: bool,
        last_turn: Option<EndedTurn>,
        asked_turn: Option<(EndedTurn, u64)>,
    },
    /// The result of this message and end in one saved path. A former
    /// child node can still be named by a wake left during an upgrade.
    MessageResult {
        conversation: ConversationId,
        child: Option<NodeId>,
        message: BlockId,
        end: Option<BlockId>,
    },
    /// `conversation` was made, before anyone hears of it: the list puts it
    /// in the project of the directory it works in. Answered with null.
    Made { conversation: ConversationId },
    /// `conversation` works in `directory` on `device` from now on, which
    /// puts it in the project there. `device` is none for a directory on a
    /// Cloud that was never made. Answered with null.
    Moved {
        conversation: ConversationId,
        device: Option<DeviceId>,
        directory: String,
    },
}

/// What the server answers to `message`.
pub(crate) async fn ask<T: DeserializeOwned>(port: &PluginPort, message: ToServer) -> Result<T, PortFailure> {
    let answer = port.starter(encode(&message)).await?;
    Ok(serde_json::from_value(answer).expect("the server answers what the message asks"))
}

/// The conversation a [`ToServer::New`] created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Created {
    pub conversation: ConversationId,
    /// Its title by then; none while it has none.
    pub title: Option<String>,
}

/// Only the newest peers fit in the prompt of a large project. The
/// command lists the whole project regardless of this display limit.
pub const INLINE_PEERS: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPeers {
    pub titles: Vec<(ConversationId, Option<String>)>,
    pub more: usize,
}

/// One page of conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedPage {
    /// None past the last page.
    pub conversations: Vec<ConversationRow>,
    pub pages: u64,
    /// The most the search finds, when it found that many: more may match.
    pub capped: Option<u64>,
}

/// A conversation as `jush conversation list` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationRow {
    pub id: ConversationId,
    /// Null while it has none.
    pub title: Option<String>,
    /// The name of the workspace it is in.
    pub workspace: String,
    /// The name of its project; null when it runs in none.
    pub project: Option<String>,
    /// Where it stands, as its sidebar row shows it.
    pub status: ConversationStatus,
    /// When it was archived; null while it is not.
    pub archived_at: Option<Timestamp>,
    /// When it last changed.
    pub changed_at: Timestamp,
}

/// A project as `jush conversation projects` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    /// The name of the workspace it is in.
    pub workspace: String,
    /// The name of the device it is on.
    pub device: String,
    /// Its directory on that device.
    pub directory: String,
}

/// A conversation's cost, with whether its price leaves out calls whose price
/// was not recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CostAnswer {
    pub cost: ConversationCost,
    pub unpriced: bool,
}

/// A conversation's cost, as `jush conversation cost --json` prints it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationCost {
    pub conversation: ConversationId,
    pub title: Option<String>,
    #[serde(flatten)]
    pub sum: CallSum,
    /// The share of the turn calls' prompt tokens the cache served.
    pub hit_rate: Option<f64>,
    /// The calls that ended in the last day and the last hour.
    pub windows: Vec<WindowCost>,
    /// Each agent that made a call, by number, 0 the main agent.
    pub agents: Vec<AgentRow>,
    pub models: Vec<ModelRow>,
    pub purposes: Vec<PurposeRow>,
    pub media: Vec<MediaRow>,
    /// The subscription accounts that answered calls, in the order they
    /// first did.
    pub accounts: Vec<AccountRow>,
    /// How many times an agent's turn call was answered by another account
    /// than its previous one.
    pub account_switches: u64,
    /// The turn calls that missed the cache, by why.
    pub misses: Vec<MissRow>,
    /// The calls not answered, by how they ended.
    pub not_answered: Vec<OutcomeRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowCost {
    pub window: CostWindow,
    #[serde(flatten)]
    pub sum: CallSum,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentRow {
    pub agent: u64,
    /// The subagent's profile; null for the main agent and a subagent of
    /// none.
    pub profile: Option<String>,
    #[serde(flatten)]
    pub sum: CallSum,
    pub hit_rate: Option<f64>,
    /// Its share of the conversation's price.
    pub share: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelRow {
    pub model: String,
    /// The provider entry's name in Settings, or its id once it is gone.
    pub entry: String,
    #[serde(flatten)]
    pub sum: CallSum,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PurposeRow {
    /// `turn`, `compaction`, `title`, `suggested_replies`, `image`, `video`
    /// or `audio`.
    pub purpose: String,
    #[serde(flatten)]
    pub sum: CallSum,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaRow {
    /// `image`, `video` or `audio`.
    pub kind: String,
    pub requests: u64,
    pub answered: u64,
    /// The seconds of video or audio made.
    pub seconds: Option<f64>,
    /// What the vendor said the calls cost, in `currency`; null for calls
    /// it said nothing of.
    pub vendor_cost: Option<f64>,
    pub currency: Option<Currency>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccountRow {
    pub entry: String,
    /// What the user knows the account by; null for the accounts of an
    /// entry that only the user who configures it sees, which count as one.
    pub account: Option<String>,
    #[serde(flatten)]
    pub sum: CallSum,
    pub first_call_at: Timestamp,
    pub last_call_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MissRow {
    pub miss: CacheMiss,
    pub calls: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeRow {
    /// `cancelled` or the failure code of a refused call.
    pub outcome: String,
    #[serde(flatten)]
    pub sum: CallSum,
}

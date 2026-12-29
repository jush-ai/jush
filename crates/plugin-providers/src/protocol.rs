//! What the plugin asks of the server that runs it (`PortMessage::Starter`),
//! and what the server answers. A refusal is in the words the agent reads.

use jush_plugin_interface::{PluginPort, PortFailure};
use jush_shared_types::{FileExtension, NodeId, QuotaKind, QuotaScope, QuotaUnit, QuotaWindow, ThinkingForm, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::providers::{Availability, ConfiguredModel, CredentialKind, ModelKind, ProviderDto};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::rust::double_option;

/// What the plugin asks of the server. Where a message names an `entry` by
/// text, it is the entry's id, else its name, which must be one entry's alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ToServer {
    /// The user's entries in their order, with `all` those and the models the
    /// user turned off too; answered as a list of [`ListedEntry`].
    List { all: bool, caller: Option<Caller> },
    /// One entry; answered with a [`ServedEntry`].
    Entry { entry: String, caller: Option<Caller> },
    /// Adds the entry `body` describes, as `POST /providers` takes it;
    /// answered with its id.
    Add { body: Map<String, Value> },
    /// Changes the entry as `PATCH /providers/:id` takes `patch`; answered
    /// with its id.
    Edit { entry: String, patch: Map<String, Value> },
    /// Removes the entry; answered with a [`RemovedEntry`].
    Remove { entry: String },
    /// Puts the entries named first, in this order, and the others after them;
    /// answered with null.
    Order { entries: Vec<String> },
    /// Turns the entry, or its model `model`, on or off in the model menu;
    /// answered with the entry's id.
    ShowInMenu {
        entry: String,
        model: Option<String>,
        shown: bool,
    },
    /// Limits the context window of the entry's model `model` to `limit`
    /// tokens, or gives it the whole window with none; answered with a
    /// [`ModelContext`].
    Context {
        entry: String,
        model: String,
        limit: Option<u32>,
    },
    /// The named subscriptions, or all visible ones. The three account
    /// commands answer with an [`AccountList`]. Only this one reads limits.
    Accounts { entries: Option<Vec<String>> },
    /// Makes `account`, by its id or label, the one the entry infers with.
    ActivateAccount { entry: String, account: String },
    /// Puts the entry's accounts, each named by its id or label, in this order.
    OrderAccounts { entry: String, accounts: Vec<String> },
    /// The models of models.dev that `query` finds; answered as a list of
    /// [`jush_web_api_protocol::providers::ModelMatch`].
    SearchModels { query: String },
    /// Adds a model to the entry's list: the models.dev model `reference`,
    /// `<vendor>/<model id>`, with what `fields` sets over it, or `fields`
    /// alone. Answered with an [`AddedModel`].
    AddModel {
        entry: String,
        reference: Option<String>,
        kind: ModelKind,
        fields: ModelFields,
    },
    /// Sets `fields` of the model `model` of the entry's list; answered with the
    /// model as the list holds it then, a [`ConfiguredModel`].
    EditModel {
        entry: String,
        model: String,
        fields: ModelFields,
    },
    /// Removes the model `model` from the entry's list; answered with the
    /// model as the list held it.
    RemoveModel { entry: String, model: String },
}

/// The agent whose command asks, whose own model the answer marks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Caller {
    pub conversation: ConversationId,
    pub agent: NodeId,
}

/// The fields of a model of an entry's own list to set; one that is none
/// stays, and an inner none empties the field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub output: Option<Option<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<String>>,
    /// An inner none says that the files the model reads are not known.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub extensions: Option<Option<Vec<FileExtension>>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub fast_tier: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingForm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interleaved_thinking: Option<bool>,
}

/// An entry as the commands print it. Never its key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedEntry {
    pub id: String,
    /// Its name as Settings shows it.
    pub label: String,
    pub kind: CredentialKind,
    /// Whether its models can be used now, and what it lacks if not.
    pub status: Availability,
    /// Whether the user turned it off in the model menu.
    pub hidden: bool,
    /// The text models it offers now, which the model menu lists.
    pub models: Vec<ServedModel>,
}

/// An entry as `show` prints it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServedEntry {
    pub entry: ProviderDto,
    /// Whether its models can be used now, and what it lacks if not.
    pub status: Availability,
    /// Whether the user turned it off in the model menu.
    pub hidden: bool,
    /// The labels of a subscription's accounts in their order, for a user
    /// who configures the entries.
    pub accounts: Vec<String>,
    pub models_from: ModelSource,
    /// The text models it offers now, which the model menu lists.
    pub models: Vec<ServedModel>,
    /// The name of the device its requests go out from; the id itself once
    /// the device is gone.
    pub through_name: Option<String>,
}

/// Where the models an entry offers come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// The entry's own list, which the `models` leaves change.
    List,
    /// Its vendor's list on models.dev.
    Vendor,
    /// The provider's own directory: a subscription's, or the server's that
    /// shares the entry.
    Provider,
}

/// A model an entry offers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServedModel {
    pub id: String,
    pub display_name: String,
    /// In tokens; none when the catalog does not say.
    pub context_window: Option<u32>,
    /// In tokens; none when the catalog does not say.
    pub output_limit: Option<u32>,
    /// The first is the one a choice that names none takes.
    pub efforts: Vec<String>,
    pub can_turn_off: bool,
    pub tiers: Vec<String>,
    /// The types it reads natively: empty for none, none when unknown.
    pub accepted_extensions: Option<Vec<FileExtension>>,
    pub reads_images: bool,
    /// Whether the user turned it off in the model menu.
    pub hidden: bool,
    /// Whether the calling agent runs on it.
    pub current: bool,
}

/// The entry `remove` removed, as its `--json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemovedEntry {
    pub id: String,
    pub label: String,
    pub removed: bool,
}

/// The window Jush uses for a model now, as `context --json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelContext {
    pub entry: String,
    pub model: String,
    /// The model's own window, in tokens.
    pub window: u32,
    /// The user's limit on it, in tokens; null for the whole window.
    pub limit: Option<u32>,
}

/// Limits read for one listing all refer to the same moment, after the
/// last probe. A change of account doesn't probe.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountList {
    pub accounts: Vec<ListedAccount>,
    pub limits_at: Option<Timestamp>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

/// An account as the `accounts` commands list it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedAccount {
    pub id: String,
    pub label: String,
    pub entry_id: String,
    /// The entry's name in Settings.
    pub entry: String,
    /// Whether the entry infers with it now.
    pub active: bool,
    /// Whether the vendor signed it out; its limits are left out then.
    pub signed_out: bool,
    /// For an account whose CLI runs on the server's machines, what it
    /// connects through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connects_through: Option<ConnectsThrough>,
    /// Its plan, when the vendor names it.
    pub plan: Option<String>,
    /// Its limits as the vendor reports them; absent from the answers of
    /// `activate` and `order`, which read none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Vec<AccountLimit>>,
}

/// One limit of an account, with what is left of it now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountLimit {
    pub kind: QuotaKind,
    /// How long one period lasts, in seconds; null when unknown.
    pub period_seconds: Option<u64>,
    /// What the limit is for when that is not the whole account.
    pub scope: Option<QuotaScope>,
    /// The share left, from 0 to 100; null when unknown.
    pub left_percent: Option<u8>,
    /// The amount left, in `unit`; null when the vendor reports none.
    pub left: Option<f64>,
    /// The whole amount, in `unit`; null when the vendor reports none.
    pub limit: Option<f64>,
    pub unit: Option<QuotaUnit>,
    /// When it resets, or when it did if that has passed since the report;
    /// null when unknown.
    pub resets_at: Option<Timestamp>,
    /// When the vendor reported it; null when unknown.
    pub read_at: Option<Timestamp>,
}

impl AccountLimit {
    /// `window` as it stands at `now`.
    pub fn at(window: &QuotaWindow, now: Timestamp) -> Self {
        // What a vendor does not say is as unknown after a reset.
        let since_reset = |used: f64| if window.has_reset(now) { 0.0 } else { used };
        let used_percent = window.used_percent.map(since_reset);
        let used = window.used.map(since_reset);
        Self {
            kind: window.kind,
            period_seconds: window.period_seconds,
            scope: window.scope.clone(),
            // Settings rounds the share used down, once it drops what floats
            // add: 0.29 of a limit is 28.999999999999996 percent.
            left_percent: used_percent.map(|used| 100 - ((used * 1e9).round() / 1e9).clamp(0.0, 100.0).floor() as u8),
            left: window.limit.zip(used).map(|(limit, used)| ((limit - used).max(0.0) * 100.0).round() / 100.0),
            limit: window.limit,
            unit: window.limit.and(window.unit),
            resets_at: window.resets_at,
            read_at: window.requested_at,
        }
    }
}

/// What an account connects through: the server, or a proxy by its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConnectsThrough {
    Server,
    Proxy { name: String },
}

/// The model `models add` added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddedModel {
    pub model: ConfiguredModel,
    /// The list of its own that an entry which followed its vendor's started
    /// with this model; none for an entry that had one.
    pub started: Option<StartedList>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartedList {
    /// The entry's name.
    pub entry: String,
    /// How many models it holds.
    pub models: usize,
}

/// What the server answers to `message`.
pub(crate) async fn ask<T: DeserializeOwned>(port: &PluginPort, message: ToServer) -> Result<T, PortFailure> {
    let message = serde_json::to_value(message).expect("a message encodes as JSON");
    let answer = port.starter(message).await?;
    Ok(serde_json::from_value(answer).expect("the server answers what the message asks"))
}

//! The `jush providers` group: its declarations, what each command asks of the
//! server, and what it prints.
//!
//! `edit` takes the entry `show --json` prints as a JSON merge patch, so every
//! setting Settings > Providers changes has one name here, the protocol's,
//! and a new setting needs no new option (`patch.rs`).

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{CommandPlugin, Placement, PluginError, PluginPort, PortHandled, decode_args};
use jush_shared_types::output::{Cell, Fields, Table, instant, note, warning};
use jush_shared_types::{ContextChoice, FileExtension, QuotaKind, ThinkingForm, Timestamp, WireApi, context_word, quota_is_old};
use jush_web_api_protocol::ids::{ConversationId, ProviderId};
use jush_web_api_protocol::providers::{ConfiguredModel, ModelKind, ModelMatch};
use jush_web_api_protocol::text::EndpointUrl;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::patch::entry_patch;
use crate::protocol::{
    self, AddedModel, Caller, ConnectsThrough, AccountLimit, AccountList, ListedAccount, ModelContext, ModelFields, RemovedEntry, ServedEntry,
    ToServer, ask,
};
use crate::shown::{ListedEntry, ShownEntry, files_cell, kind_text, list_cell, state};

const SUMMARY: &str = "The user's provider entries and their models: list and show them; add, edit and remove entries; turn an entry or a model off and on in the model menu; list a subscription's accounts with what is left of their limits, choose and order them; and search models.dev to add models to an entry's list. A change reaches every conversation.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "The user's model providers, their models and what is left of each account's limits.";

const LIST_SUMMARY: &str = "List each provider entry: its id, its name in Settings, its kind, its count of models and its status (Ready, or what it still needs); jush providers show lists an entry's models. --all adds the entries and models the user turned off. A read.";

const SHOW_SUMMARY: &str = "Show every setting of one entry, as Settings > Providers has it (never its key): with --json the entry `edit` changes, field by field, beside its status, whether it is hidden, its accounts by label and under catalog each model it offers with every field: context window and output limit in tokens, default effort and efforts (off when thinking can be turned off), service tiers, the files it reads, and whether you run on it. A read.";

const ADD_SUMMARY: &str = "Add a provider entry: --vendor, a models.dev vendor; --family alone, the family's own vendor; or --family with --wire and --base-url, a compatible API. Without --label it is named after its vendor or family, or Compatible API, with (2), (3) when that name is taken. A vendor's entry without a key joins the list incomplete until the user adds the key in Settings > Providers; a compatible API's key is optional. `edit` sets the rest.";

const EDIT_SUMMARY: &str = "Change any setting of an entry that Settings > Providers changes, by a JSON merge patch on stdin of the entry `jush providers show --json` prints: a field given takes its value, a field left out stays, a list is replaced whole, and null removes a setting `show` can print as null, such as cacheTtl or throughDevice, or the key with apiKey. A field that holds the value shown changes nothing, and what `show` prints beside the entry (status, hidden, accounts, modelsFrom, catalog) is left as it is, so the printed entry, edited, may go back whole. --api-key-stdin reads the key alone instead.";

const CONTEXT_SUMMARY: &str = "Set the context window Jush uses for one of an entry's models, in every conversation, as the model menu's Context row does: a size up to the model's window, such as 350K, 1M or 272000, which Jush compacts the conversation to fit, or full for the model's whole window, as its own size is.";

const HIDE_SUMMARY: &str = "Turn an entry, or with --model one of its models, off in the user's model menu, as Settings > Providers' Show in Model Menu does.";

const UNHIDE_SUMMARY: &str = "Turn an entry, or with --model one of its models, back on in the user's model menu.";

const ACCOUNTS_SUMMARY: &str = "The subscription entries' accounts: list them with what is left of their limits, choose the one an entry infers with, and put them in the order In Order takes them. Signing in to an account is the user's, in Settings > Providers.";

const ACCOUNTS_ENTRIES: &str = "The subscription entries, by name or id; without it, every one not turned off.";

const ACCOUNTS_LIST_SUMMARY: &str = "List the accounts of the subscription entries named, or of every one not turned off, in their order: each one's id, entry, label, whether the entry infers with it now, for an account whose CLI runs on the server's machines what it connects through, the server or a proxy, which only Settings changes, its plan and what is left of each of its limits, such as `5h 59%` of a five-hour limit, with when it resets. A report older than five minutes is read from the vendor again first, which can take some seconds. --json adds the amounts, the rates and the caps the vendor reports. A read.";

const ACCOUNTS_ACTIVATE_SUMMARY: &str = "Make one of a subscription entry's accounts the one it infers with.";

const ACCOUNTS_ORDER_SUMMARY: &str = "Put a subscription entry's accounts in the order given, which In Order takes them in; name every account once.";

const ORDER_SUMMARY: &str = "Put the entries in an order, the one Settings > Providers shows and generated images, videos and audio try them in, subscriptions before keys: the entries named come first, in the order given, and the others keep theirs after them.";

const REMOVE_SUMMARY: &str = "Remove an entry with its accounts, as Settings does.";

const MODELS_SUMMARY: &str = "The models of an entry's own list: search models.dev, and add, edit and remove models. A subscription entry lists its own models.";

const SEARCH_SUMMARY: &str = "Search models.dev for models whose name or id holds each word, newest first: each match's <vendor>/<model id>, name, context window, output limit, efforts and the files it reads. `jush providers models add` takes the <vendor>/<model id>. A read.";

const MODEL_ADD_SUMMARY: &str = "Add a model to an entry's list, filled from a search match; the options set or override fields, and without a match they are the whole model. An entry that follows its vendor's list starts a list of its own from the vendor's models and this one, and no longer follows models.dev.";

const MODEL_EDIT_SUMMARY: &str = "Change the fields of a model of an entry's list that the options name.";

const MODEL_REMOVE_SUMMARY: &str = "Remove a model from an entry's list.";

const ALL: &str = "Also list the entries and models the user turned off in Settings > Providers.";
const VENDOR: &str = "A models.dev vendor's id, such as google, as Settings > Providers offers it.";
const FAMILY: &str = "The family whose protocol the entry speaks: openai, anthropic or google. With --base-url the entry is a compatible API; without, the family's own vendor's.";
const WIRE: &str = "The wire of an openai endpoint, responses or chat-completions; responses without it.";
const ENTRY_ARG: &str = "The entry's name or id, as `jush providers list` shows them.";
const LABEL: &str = "The entry's name, as Settings shows it.";
const BASE_URL: &str = "The API's address, an http or https URL such as https://api.example.com/v1.";
const API_KEY_STDIN: &str = "Read the entry's key from stdin, one line; pipe it in, never type it into a command.";
const API_KEY: &str = "The key, read from stdin with --api-key-stdin.";
const PATCH: &str = "The changes, a JSON object such as {\"cacheTtl\": \"1h\", \"throughDevice\": null}; with --api-key-stdin, the key.";
const ENTRIES: &str = "The entries, by name or id, in the order to put them.";
const KIND: &str = "What the model makes: text, the model menu's; audio, for a compatible API whose audio shape is chosen, making what its shape makes, speech for openai-speech. Text without it.";
const MODEL_ID: &str = "The model's id as the entry's vendor names it.";
const MODEL_NAME: &str = "The model's name in the model menu; its id without one.";
const CONTEXT: &str = "The context window in tokens.";
const OUTPUT: &str = "The output limit in tokens, at most the context window, or none.";
const EFFORTS: &str = "The thinking efforts, comma-separated, the default first, such as low,medium,high; none for a model without thinking.";
const EXTENSIONS: &str = "The file types the model reads, comma-separated, such as png,jpg,pdf; none for no file, unknown when not known.";
const FAST_TIER: &str = "The service tier that is the model's Fast, such as priority, or none.";
const THINKING: &str = "A compatible API's model on the Messages API or Gemini's: how a thinking effort is sent, effort, as the level itself (Anthropic's adaptive thinking, Gemini's thinking level), or budget, as a number of tokens. A vendor's model takes it from models.dev.";
const INTERLEAVED_THINKING: &str = "A compatible API's model on Chat Completions: whether its earlier thinking goes back with each tool call, as DeepSeek and Kimi need, on or off. A vendor's model takes it from models.dev.";

/// The input of `list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    all: Option<bool>,
}

/// The input of `show` and `remove`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EntryArgs {
    entry: String,
}

/// The input of `add`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct AddArgs {
    vendor: Option<String>,
    family: Option<String>,
    wire: Option<String>,
    base_url: Option<String>,
    label: Option<String>,
    api_key_stdin: Option<bool>,
    api_key: Option<String>,
}

/// The input of `edit`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct EditArgs {
    entry: String,
    api_key_stdin: Option<bool>,
    /// The JSON merge patch, or with `--api-key-stdin` the key, read from
    /// stdin.
    patch: Option<String>,
}

/// The input of `accounts list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AccountsArgs {
    entry: Option<Vec<String>>,
}

/// The input of `accounts activate`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AccountArgs {
    entry: String,
    /// The account's label or id, as `jush providers accounts list` shows them.
    account: String,
}

/// The input of `accounts order`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AccountOrderArgs {
    entry: String,
    /// The accounts, by label or id, in the order to put them.
    #[schemars(length(min = 1))]
    account: Vec<String>,
}

/// The input of `hide` and `unhide`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct HideArgs {
    entry: String,
    /// One of the entry's models, by id; the whole entry without it.
    model: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContextArgs {
    entry: String,
    /// One of the entry's models, by id.
    model: String,
    /// `full`, or a size up to the model's window, such as `350K`, `1M` or
    /// `272000`; the window's own size is `full`.
    size: String,
}

/// The input of `order`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OrderArgs {
    #[schemars(length(min = 1))]
    entry: Vec<String>,
}

/// The input of `models search`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    /// The words a model's name or id holds, such as gemini flash.
    #[schemars(length(min = 1))]
    query: Vec<String>,
}

/// The input of `models add`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct ModelAddArgs {
    entry: String,
    /// A search match's <vendor>/<model id>, such as google/gemini-3.8-flash.
    model: Option<String>,
    kind: Option<ModelKind>,
    #[serde(flatten)]
    fields: FieldArgs,
}

/// The input of `models edit`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct ModelEditArgs {
    entry: String,
    /// The id of the model in the entry's list.
    model: String,
    #[serde(flatten)]
    fields: FieldArgs,
}

/// The fields of a configured model the options set.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
struct FieldArgs {
    id: Option<String>,
    name: Option<String>,
    #[schemars(range(min = 1))]
    context: Option<u32>,
    output: Option<String>,
    efforts: Option<String>,
    extensions: Option<String>,
    fast_tier: Option<String>,
    thinking: Option<ThinkingForm>,
    interleaved_thinking: Option<Switch>,
}

/// An option that turns something on or off.
#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Switch {
    On,
    Off,
}

impl Switch {
    fn on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// The input of `models remove`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ModelRemoveArgs {
    entry: String,
    /// The id of the model in the entry's list.
    model: String,
}

/// The plugin's commands: the `jush providers` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![providers_group()]).expect("the providers group is a valid declaration")
}

fn providers_group() -> GroupBuilder {
    let models = GroupBuilder::new("models", MODELS_SUMMARY)
        .leaf(
            LeafBuilder::rpc("search", SEARCH_SUMMARY)
                .input::<SearchArgs>()
                .positionals(["query"])
                .json_output::<Vec<ModelMatch>>()
                .bind(PortHandled),
        )
        .leaf(model_leaf::<ModelAddArgs>("add", MODEL_ADD_SUMMARY)
            .describe("kind", KIND)
            .positionals(["entry", "model"])
            .bind(PortHandled))
        .leaf(model_leaf::<ModelEditArgs>("edit", MODEL_EDIT_SUMMARY)
            .describe("model", "The id of the model in the entry's list.")
            .positionals(["entry", "model"])
            .bind(PortHandled))
        .leaf(
            LeafBuilder::rpc("remove", MODEL_REMOVE_SUMMARY)
                .input::<ModelRemoveArgs>()
                .describe("entry", ENTRY_ARG)
                .positionals(["entry", "model"])
                .json_output::<ConfiguredModel>()
                .bind(PortHandled),
        );
    GroupBuilder::new("providers", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<ListArgs>()
                .describe("all", ALL)
                .json_output::<Vec<ListedEntry>>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("show", SHOW_SUMMARY)
                .input::<EntryArgs>()
                .describe("entry", ENTRY_ARG)
                .positionals(["entry"])
                .json_output::<ShownEntry>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("add", ADD_SUMMARY)
                .input::<AddArgs>()
                .describe("vendor", VENDOR)
                .describe("family", FAMILY)
                .describe("wire", WIRE)
                .describe("base-url", BASE_URL)
                .describe("label", LABEL)
                .describe("api-key-stdin", API_KEY_STDIN)
                .describe("api-key", API_KEY)
                .stdin_field("api-key")
                .stdin_with(["api-key-stdin"])
                .json_output::<ShownEntry>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("edit", EDIT_SUMMARY)
                .input::<EditArgs>()
                .describe("entry", ENTRY_ARG)
                .describe("api-key-stdin", API_KEY_STDIN)
                .describe("patch", PATCH)
                .positionals(["entry"])
                .stdin_field("patch")
                .json_output::<ShownEntry>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("context", CONTEXT_SUMMARY)
                .input::<ContextArgs>()
                .describe("entry", ENTRY_ARG)
                .positionals(["entry", "model", "size"])
                .json_output::<ModelContext>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("hide", HIDE_SUMMARY)
                .input::<HideArgs>()
                .describe("entry", ENTRY_ARG)
                .positionals(["entry"])
                .json_output::<ShownEntry>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("unhide", UNHIDE_SUMMARY)
                .input::<HideArgs>()
                .describe("entry", ENTRY_ARG)
                .positionals(["entry"])
                .json_output::<ShownEntry>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("remove", REMOVE_SUMMARY)
                .input::<EntryArgs>()
                .describe("entry", ENTRY_ARG)
                .positionals(["entry"])
                .json_output::<RemovedEntry>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("order", ORDER_SUMMARY)
                .input::<OrderArgs>()
                .describe("entry", ENTRIES)
                .positionals(["entry"])
                .json_output::<Vec<ListedEntry>>()
                .bind(PortHandled),
        )
        .group(models)
        .group(
            GroupBuilder::new("accounts", ACCOUNTS_SUMMARY)
                .leaf(
                    LeafBuilder::rpc("list", ACCOUNTS_LIST_SUMMARY)
                        .input::<AccountsArgs>()
                        .describe("entry", ACCOUNTS_ENTRIES)
                        .positionals(["entry"])
                        .json_output::<Vec<ListedAccount>>()
                        .bind(PortHandled),
                )
                .leaf(
                    LeafBuilder::rpc("activate", ACCOUNTS_ACTIVATE_SUMMARY)
                        .input::<AccountArgs>()
                        .describe("entry", ENTRY_ARG)
                        .positionals(["entry", "account"])
                        .json_output::<Vec<ListedAccount>>()
                        .bind(PortHandled),
                )
                .leaf(
                    LeafBuilder::rpc("order", ACCOUNTS_ORDER_SUMMARY)
                        .input::<AccountOrderArgs>()
                        .describe("entry", ENTRY_ARG)
                        .positionals(["entry", "account"])
                        .json_output::<Vec<ListedAccount>>()
                        .bind(PortHandled),
                ),
        )
}

/// A `models` leaf that sets a model's fields.
fn model_leaf<A: JsonSchema>(name: &str, summary: &str) -> LeafBuilder {
    LeafBuilder::rpc(name, summary)
        .input::<A>()
        .describe("entry", ENTRY_ARG)
        .describe("id", MODEL_ID)
        .describe("name", MODEL_NAME)
        .describe("context", CONTEXT)
        .describe("output", OUTPUT)
        .describe("efforts", EFFORTS)
        .describe("extensions", EXTENSIONS)
        .describe("fast-tier", FAST_TIER)
        .describe("thinking", THINKING)
        .describe("interleaved-thinking", INTERLEAVED_THINKING)
        .json_output::<ConfiguredModel>()
}

/// A command the plugin runs: its call and the request's port.
struct Command<'a> {
    invocation: &'a RpcInvocation,
    port: &'a PluginPort,
    /// Its path as the agent typed it, such as `jush providers edit`.
    name: String,
}

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`] passed.
pub(crate) async fn run(invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let command = Command { invocation: &invocation, port, name: format!("jush {}", invocation.path.join(" ")) };
    let path: Vec<&str> = invocation.path.iter().skip(1).map(String::as_str).collect();
    match path.as_slice() {
        ["list"] => {
            let ListArgs { all } = command.args()?;
            command.list(all == Some(true)).await
        }
        ["show"] => {
            let EntryArgs { entry } = command.args()?;
            command.show(entry).await
        }
        ["add"] => command.add().await,
        ["edit"] => command.edit().await,
        ["context"] => command.context().await,
        ["hide"] => command.show_in_menu(false).await,
        ["unhide"] => command.show_in_menu(true).await,
        ["remove"] => command.remove().await,
        ["order"] => {
            let OrderArgs { entry: entries } = command.args()?;
            let () = command.ask(ToServer::Order { entries }).await?;
            command.list(true).await
        }
        ["models", "search"] => command.search().await,
        ["models", "add"] => command.add_model().await,
        ["models", "edit"] => {
            let ModelEditArgs { entry, model, fields } = command.args()?;
            command.print_model(command.ask(ToServer::EditModel { entry, model, fields: fields.read()? }).await?).await
        }
        ["models", "remove"] => {
            let ModelRemoveArgs { entry, model } = command.args()?;
            command.print_model(command.ask(ToServer::RemoveModel { entry, model }).await?).await
        }
        ["accounts", "list"] => {
            let AccountsArgs { entry: entries } = command.args()?;
            command.accounts(ToServer::Accounts { entries }).await
        }
        ["accounts", "activate"] => {
            let AccountArgs { entry, account } = command.args()?;
            command.accounts(ToServer::ActivateAccount { entry, account }).await
        }
        ["accounts", "order"] => {
            let AccountOrderArgs { entry, account: accounts } = command.args()?;
            command.accounts(ToServer::OrderAccounts { entry, accounts }).await
        }
        _ => Err(PluginError::failed(format!("the plugin has no command \"{}\"", command.name))),
    }
}

impl Command<'_> {
    fn args<A: DeserializeOwned>(&self) -> Result<A, PluginError> {
        decode_args(self.invocation)
    }

    async fn ask<T: DeserializeOwned>(&self, message: ToServer) -> Result<T, PluginError> {
        Ok(ask(self.port, message).await?)
    }

    async fn out(&self, text: String) -> Result<u8, PluginError> {
        self.port.rpc().stdout(text).await?;
        Ok(0)
    }

    /// Prints `value` as a line of JSON, as a command's `--json` does.
    async fn json(&self, value: &impl Serialize) -> Result<u8, PluginError> {
        let text = serde_json::to_string(value).expect("a command's output serializes");
        self.out(format!("{text}\n")).await
    }

    /// The agent that runs the command; none when the user does.
    fn caller(&self) -> Option<Caller> {
        Some(Caller {
            conversation: ConversationId::try_from(self.invocation.context.conversation.as_str()).ok()?,
            agent: self.invocation.caller.as_ref()?.node.clone(),
        })
    }

    async fn entry(&self, entry: String) -> Result<ServedEntry, PluginError> {
        self.ask(ToServer::Entry { entry, caller: self.caller() }).await
    }

    async fn show(&self, entry: String) -> Result<u8, PluginError> {
        let shown = ShownEntry::from(self.entry(entry).await?);
        if self.invocation.json {
            return self.json(&shown).await;
        }
        self.out(shown.render()).await
    }

    /// Lists the entries, with `all` those the user turned off too, and the
    /// models each offers.
    async fn list(&self, all: bool) -> Result<u8, PluginError> {
        let entries: Vec<protocol::ListedEntry> = self.ask(ToServer::List { all, caller: self.caller() }).await?;
        let entries: Vec<ListedEntry> = entries.into_iter().map(ListedEntry::from).collect();
        if self.invocation.json {
            return self.json(&entries).await;
        }
        let mut table = Table::new(["id", "name", "kind", "models", "hidden", "status"]);
        for entry in &entries {
            table.row::<Cell>([
                entry.id.as_str().into(),
                entry.label.as_str().into(),
                kind_text(entry.kind).into(),
                entry.models.len().into(),
                entry.hidden.into(),
                state(&entry.status).into(),
            ]);
        }
        self.out(table.render()).await
    }

    async fn add(&self) -> Result<u8, PluginError> {
        let args: AddArgs = self.args()?;
        let api_key = key(args.api_key_stdin, args.api_key);
        let base_url = args.base_url.map(endpoint).transpose()?;
        let wire_api = args.wire.map(wire).transpose()?;
        let mut body = match (args.vendor, args.family) {
            (Some(vendor), None) => {
                if wire_api.is_some() || base_url.is_some() {
                    return Err(PluginError::failed("--wire and --base-url are the vendor's; give them only with --family"));
                }
                json!({ "source": "vendor", "vendorId": vendor })
            }
            // An endpoint of the user's makes a compatible entry; without one
            // the entry is the family's own vendor's.
            (None, Some(family)) => match base_url {
                Some(base_url) => json!({ "source": "compatible", "providerType": family, "baseUrl": base_url }),
                None => json!({ "source": "family", "providerType": family }),
            },
            _ => {
                return Err(PluginError::failed(
                    "give --vendor, a models.dev vendor, or --family, with --base-url for a compatible API",
                ));
            }
        };
        let body = body.as_object_mut().expect("each body is an object");
        body.extend(wire_api.map(|wire| ("wireApi".to_owned(), json!(wire))));
        body.extend(args.label.map(|label| ("label".to_owned(), json!(label))));
        body.extend(api_key.map(|key| ("apiKey".to_owned(), json!(key))));
        let added: ProviderId = self.ask(ToServer::Add { body: std::mem::take(body) }).await?;
        self.show(added.as_str().to_owned()).await
    }

    async fn edit(&self) -> Result<u8, PluginError> {
        let args: EditArgs = self.args()?;
        if args.api_key_stdin == Some(true) {
            let patch = Map::from_iter([("apiKey".to_owned(), json!(key(Some(true), args.patch)))]);
            return self.change(args.entry, patch).await;
        }
        let served = self.entry(args.entry).await?;
        let id = served.entry.id.as_str().to_owned();
        let (patch, left) = entry_patch(&ShownEntry::from(served), args.patch.as_deref().unwrap_or_default())?;
        if !left.is_empty() {
            let what = format!(
                "{}: not the entry's, which edit leaves as they are; `jush providers hide`, `unhide` and `accounts` change what is the user's",
                left.join(", ")
            );
            self.port.rpc().stderr(warning(&self.name, &what)).await?;
        }
        let Some(patch) = patch else {
            let what = "no change: every setting holds the value given";
            self.port.rpc().stderr(note(&self.name, what)).await?;
            return self.show(id).await;
        };
        self.change(id, patch).await
    }

    /// Changes `entry` by `patch`, and shows it.
    async fn change(&self, entry: String, patch: Map<String, Value>) -> Result<u8, PluginError> {
        let id: ProviderId = self.ask(ToServer::Edit { entry, patch }).await?;
        self.show(id.as_str().to_owned()).await
    }

    async fn context(&self) -> Result<u8, PluginError> {
        let ContextArgs { entry, model, size } = self.args()?;
        let limit = match size.parse::<ContextChoice>().map_err(PluginError::failed)? {
            ContextChoice::Full => None,
            ContextChoice::Default => {
                return Err(PluginError::failed("default names the user's limit, which this sets: give a size, or full"));
            }
            ContextChoice::Limit(tokens) => Some(tokens),
        };
        let context: ModelContext = self.ask(ToServer::Context { entry, model, limit }).await?;
        if self.invocation.json {
            return self.json(&context).await;
        }
        let mut fields = Fields::new();
        fields
            .field("Entry", context.entry.as_str())
            .field("Model", context.model.as_str())
            .field("Window", context_word(context.window))
            .field("Context", context.limit.map_or_else(|| "full".to_owned(), context_word));
        self.out(fields.render()).await
    }

    async fn show_in_menu(&self, shown: bool) -> Result<u8, PluginError> {
        let HideArgs { entry, model } = self.args()?;
        let id: ProviderId = self.ask(ToServer::ShowInMenu { entry, model, shown }).await?;
        self.show(id.as_str().to_owned()).await
    }

    async fn remove(&self) -> Result<u8, PluginError> {
        let EntryArgs { entry } = self.args()?;
        let removed: RemovedEntry = self.ask(ToServer::Remove { entry }).await?;
        if self.invocation.json {
            return self.json(&removed).await;
        }
        self.out(format!("Removed {} ({}).\n", removed.label, removed.id)).await
    }

    async fn search(&self) -> Result<u8, PluginError> {
        let SearchArgs { query } = self.args()?;
        let results: Vec<ModelMatch> = self.ask(ToServer::SearchModels { query: query.join(" ") }).await?;
        if self.invocation.json {
            return self.json(&results).await;
        }
        let mut table = Table::new([
            "model",
            "context (tokens)",
            "output (tokens)",
            "default effort",
            "efforts",
            "files",
            "name",
        ]);
        for found in &results {
            table.row::<Cell>([
                found.reference.as_str().into(),
                found.context_window.into(),
                found.output_limit.into(),
                found.thinking_efforts.first().into(),
                list_cell(&found.thinking_efforts).into(),
                files_cell(found.accepted_extensions.as_deref()),
                found.display_name.as_str().into(),
            ]);
        }
        self.out(table.render()).await
    }

    async fn add_model(&self) -> Result<u8, PluginError> {
        let ModelAddArgs { entry, model: reference, kind, fields } = self.args()?;
        let message = ToServer::AddModel { entry, reference, kind: kind.unwrap_or_default(), fields: fields.read()? };
        let added: AddedModel = self.ask(message).await?;
        if let Some(list) = added.started {
            let models = if list.models == 1 { "1 model".to_owned() } else { format!("{} models", list.models) };
            let what = format!("{} now keeps its own list of {models}; it no longer follows models.dev", list.entry);
            self.port.rpc().stderr(warning(&self.name, &what)).await?;
        }
        self.print_model(added.model).await
    }

    /// The answer of a `models` change: the model as the list holds it now,
    /// or as it held it before it was removed.
    async fn print_model(&self, model: ConfiguredModel) -> Result<u8, PluginError> {
        if self.invocation.json {
            return self.json(&model).await;
        }
        let mut fields = Fields::new();
        fields
            .field("ID", model.id.as_str())
            .field("Name", model.display_name.as_str())
            .field("Context (tokens)", model.context_window)
            .field("Output (tokens)", model.output_limit)
            .field("Default effort", model.thinking_efforts.first())
            .field("Efforts", list_cell(&model.thinking_efforts))
            .field("Files", files_cell(model.accepted_extensions.as_deref()))
            .field("Fast tier", model.fast_tier.as_deref());
        self.out(fields.render()).await
    }

    async fn accounts(&self, message: ToServer) -> Result<u8, PluginError> {
        let AccountList { accounts, limits_at: limits, notes, warnings } = self.ask(message).await?;
        for what in notes {
            self.port.rpc().stderr(note(&self.name, &what)).await?;
        }
        for what in warnings {
            self.port.rpc().stderr(warning(&self.name, &what)).await?;
        }
        if self.invocation.json {
            return self.json(&accounts).await;
        }
        let columns = ["id", "entry", "account", "active", "connects through", "plan"];
        let mut table = Table::new(columns.into_iter().chain(limits.map(|_| "left")));
        for account in &accounts {
            let through = account.connects_through.as_ref().map(|through| match through {
                ConnectsThrough::Server => "server",
                ConnectsThrough::Proxy { name } => name,
            });
            let left = limits.map(|now| match account.signed_out {
                true => "signed out".to_owned(),
                false => {
                    let limits = account.limits.iter().flatten();
                    limits.filter_map(|limit| limit.left_text(now)).collect::<Vec<_>>().join(", ")
                }
            });
            let cells: [Cell; 6] = [
                account.id.as_str().into(),
                account.entry.as_str().into(),
                account.label.as_str().into(),
                account.active.into(),
                through.into(),
                account.plan.as_deref().into(),
            ];
            table.row(cells.into_iter().chain(left.map(Cell::from)));
        }
        self.out(table.render()).await
    }
}

impl AccountLimit {
    /// What is left of it, such as `7d Fable 19% (resets 2026-03-09T08:00:00Z)`,
    /// with when an old report was made. None for a rate and for a cap, of
    /// which nothing is left over.
    fn left_text(&self, now: Timestamp) -> Option<String> {
        let credits = match self.kind {
            QuotaKind::Limit => None,
            QuotaKind::Credits => Some("credits".to_owned()),
            QuotaKind::Requests | QuotaKind::Tokens | QuotaKind::Cap => return None,
        };
        let scope = self.scope.as_ref().map(|scope| scope.label.as_ref().unwrap_or(&scope.kind).clone());
        let left = self.left_percent.map_or_else(|| "unknown".to_owned(), |percent| format!("{percent}%"));
        let words = [self.period_seconds.map(period), scope, credits, Some(left)];
        let reset = self.resets_at.filter(|reset| *reset <= now);
        let notes = [
            // A limit that reset since is whole, whatever the report said.
            self.read_at.filter(|read| reset.is_none() && quota_is_old(*read, now)).map(|read| format!("as of {}", instant(read))),
            self.resets_at.map(|at| format!("{} {}", if reset.is_some() { "reset" } else { "resets" }, instant(at))),
        ];
        let words = words.into_iter().flatten().collect::<Vec<_>>().join(" ");
        let notes = notes.into_iter().flatten().collect::<Vec<_>>().join(", ");
        Some(if notes.is_empty() { words } else { format!("{words} ({notes})") })
    }
}

/// A limit's period in the largest unit that divides it: `5h`, `7d`, `90m`.
fn period(seconds: u64) -> String {
    let (size, unit) = [(86_400, "d"), (3600, "h"), (60, "m")]
        .into_iter()
        .find(|(size, _)| seconds >= *size && seconds.is_multiple_of(*size))
        .unwrap_or((1, "s"));
    format!("{}{unit}", seconds / size)
}

/// The word that empties a field an option sets.
const NONE: &str = "none";

impl FieldArgs {
    /// The fields as the options' words mean them.
    fn read(self) -> Result<ModelFields, PluginError> {
        Ok(ModelFields {
            id: self.id,
            name: self.name,
            context: self.context,
            output: self.output.as_deref().map(output_limit).transpose()?,
            efforts: self.efforts.as_deref().map(efforts_of),
            extensions: self.extensions.as_deref().map(extensions_of).transpose()?,
            fast_tier: self.fast_tier.map(|tier| (tier != NONE).then_some(tier)),
            thinking: self.thinking,
            interleaved_thinking: self.interleaved_thinking.map(Switch::on),
        })
    }
}

fn output_limit(text: &str) -> Result<Option<u32>, PluginError> {
    if text == NONE {
        return Ok(None);
    }
    text.parse::<u32>()
        .map(Some)
        .map_err(|_| PluginError::failed(format!("outputLimit: \"{text}\" is not a whole number of tokens")))
}

fn efforts_of(text: &str) -> Vec<String> {
    if text == NONE {
        return Vec::new();
    }
    text.split(',')
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        .map(str::to_owned)
        .collect()
}

fn extensions_of(text: &str) -> Result<Option<Vec<FileExtension>>, PluginError> {
    match text {
        NONE => Ok(Some(Vec::new())),
        "unknown" => Ok(None),
        _ => text
            .split(',')
            .map(|extension| extension.trim().trim_start_matches('.'))
            .filter(|extension| !extension.is_empty())
            .map(|extension| {
                extension
                    .parse::<FileExtension>()
                    .map_err(|error| PluginError::failed(format!("acceptedExtensions: {error}")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
    }
}

/// The key `--api-key-stdin` read, without the one newline that ends its
/// line; none without the flag. The server checks what is left, with the
/// settings page's words: one line, not empty.
fn key(flag: Option<bool>, stdin: Option<String>) -> Option<String> {
    if flag != Some(true) {
        return None;
    }
    let mut text = stdin.unwrap_or_default();
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    Some(text)
}

/// `--wire` as a wire, refused in the words of a refused body.
fn wire(text: String) -> Result<WireApi, PluginError> {
    serde_json::from_value(Value::String(text)).map_err(|error| PluginError::failed(format!("wireApi: {error}")))
}

/// `--base-url` as an endpoint, refused in the words of a refused body.
fn endpoint(text: String) -> Result<EndpointUrl, PluginError> {
    EndpointUrl::try_from(text).map_err(|error| PluginError::failed(format!("baseUrl: {error}")))
}

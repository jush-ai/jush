//! The `jush pin` group: the main agent pins a text file of a device, unpins
//! one and lists them. Only the main agent pins, since the user sees the pins
//! over the composer and controls only what the user sees.

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{CommandPlugin, Placement, PluginError, PluginPort, PortHandled};
use jush_shared_types::{output::Table, text_tokens};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::context::{Document, PINNED_TOKENS_MAX, Unread, read_document};
use crate::store::{Pinned, Store};

const SUMMARY: &str = "Documents pinned to this conversation. A pinned document's text comes to you before your next request and again, as it is then, after each compaction, so what it says holds for the whole conversation. The user sees each over the composer and can unpin it. Only the main agent pins.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Pins a document whose rules hold for the whole conversation, so it comes back after each compaction.";

const ADD_SUMMARY: &str = "Pin a text file of the device the command runs on. Pinned documents hold at most 25,000 tokens together.";

const REMOVE_SUMMARY: &str = "Unpin a pinned document.";

const LIST_SUMMARY: &str = "List the pinned documents: path, device and tokens.";

/// The input of `add` and `remove`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PathArgs {
    /// The file's path, relative to the command's directory or absolute
    #[schemars(length(min = 1))]
    path: String,
}

/// The input of `list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The plugin's commands: the `jush pin` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![pin_group()]).expect("the pin group is a valid declaration")
}

fn pin_group() -> GroupBuilder {
    GroupBuilder::new("pin", SUMMARY)
        .index_entry(ENTRY)
        .leaf(LeafBuilder::rpc("add", ADD_SUMMARY).input::<PathArgs>().positionals(["path"]).bind(PortHandled))
        .leaf(LeafBuilder::rpc("remove", REMOVE_SUMMARY).input::<PathArgs>().positionals(["path"]).bind(PortHandled))
        .leaf(LeafBuilder::rpc("list", LIST_SUMMARY).input::<NoArgs>().bind(PortHandled))
}

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`] passed.
pub(crate) async fn run(store: &Store, invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| PluginError::failed("the call names no conversation"))?;
    match invocation.path.last().map(String::as_str).unwrap_or_default() {
        "add" => add(store, &invocation, &conversation, port).await,
        "remove" => remove(store, &invocation, &conversation, port).await,
        "list" => {
            let NoArgs {} = args(&invocation)?;
            list(store, &conversation, port).await
        }
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

fn args<A: DeserializeOwned>(invocation: &RpcInvocation) -> Result<A, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone()))
        .map_err(|error| PluginError::failed(format!("the arguments do not decode as declared: {error}")))
}

fn refused(message: impl Into<String>) -> PluginError {
    PluginError::Usage { message: message.into() }
}

/// The device of a call the main agent made, and the absolute path its `path`
/// names there.
async fn place(invocation: &RpcInvocation, conversation: &ConversationId, port: &PluginPort) -> Result<(DeviceId, String), PluginError> {
    let PathArgs { path } = args(invocation)?;
    // The main agent's id is its conversation's.
    if invocation.caller.as_ref().is_none_or(|caller| caller.node.as_str() != conversation.as_str()) {
        return Err(refused("only the main agent pins documents, which the user sees over the composer"));
    }
    let device = DeviceId::try_from(invocation.device.as_str())
        .map_err(|_| PluginError::failed("the call names no device"))?;
    let paths = port
        .describe_device(device.clone())
        .await?
        .paths
        .ok_or_else(|| PluginError::failed("the command's device is gone"))?;
    Ok((device, paths.resolve(&invocation.cwd, path.trim())))
}

async fn add(store: &Store, invocation: &RpcInvocation, conversation: &ConversationId, port: &PluginPort) -> Result<u8, PluginError> {
    let (device, path) = place(invocation, conversation, port).await?;
    let text = match read_document(port, &device, &path).await {
        Ok(Document { text, whole: true }) => text,
        Ok(Document { whole: false, .. }) => {
            return Err(refused(format!(
                "{path} is more than {PINNED_TOKENS_MAX} tokens, all that pinned documents hold"
            )));
        }
        Err(Unread::Refused(why)) => return Err(refused(why)),
        Err(Unread::Failed(why)) => return Err(PluginError::failed(why)),
    };
    let tokens = text_tokens(&text);
    let said = match store.pin(port, conversation, device, path.clone(), text, PINNED_TOKENS_MAX).await? {
        Pinned::Pinned => format!("Pinned {path}, {tokens} tokens.\n"),
        Pinned::Already => format!("{path} is pinned already.\n"),
        Pinned::Over { pinned } => {
            return Err(refused(format!(
                "{path} is {tokens} tokens, and {pinned} are pinned already: pinned documents hold at most {PINNED_TOKENS_MAX} together"
            )));
        }
    };
    port.rpc().stdout(said).await?;
    Ok(0)
}

async fn remove(store: &Store, invocation: &RpcInvocation, conversation: &ConversationId, port: &PluginPort) -> Result<u8, PluginError> {
    let (device, path) = place(invocation, conversation, port).await?;
    if !store.remove(port, conversation, &device, &path).await? {
        return Err(refused(format!("{path} is not pinned")));
    }
    port.rpc().stdout(format!("Unpinned {path}.\n")).await?;
    Ok(0)
}

async fn list(store: &Store, conversation: &ConversationId, port: &PluginPort) -> Result<u8, PluginError> {
    let mut table = Table::new(["path", "device", "tokens"]);
    for pin in store.pins(port, conversation).await?.pinned {
        let device = port.describe_device(pin.device.clone()).await?.name;
        table.row([pin.path.clone(), device, pin.tokens().to_string()]);
    }
    port.rpc().stdout(table.render()).await?;
    Ok(0)
}

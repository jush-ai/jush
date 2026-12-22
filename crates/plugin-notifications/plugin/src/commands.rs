//! The `jush notify` group.
//!
//! - `send` sends the user a notification from the conversation.
//! - `status` says whether one would reach the user.
//!
//! No command changes which events notify, which each browser chooses. When
//! either finds that no browser takes the agent's notifications, the
//! conversation shows the user a card that turns them on, unless the user
//! dismissed it there.

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{CommandPlugin, Placement, PluginError, PluginPort, PortHandled};
use jush_shared_types::output::{Fields, warning};
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::push::PushMessage;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cards::Cards;
use crate::{Notified, notify, reach};

/// The longest title, and the longest body, in characters.
///
/// Bounded because the push services take a message of about 4 KB at most.
const TITLE_MAX: usize = 80;
const BODY_MAX: usize = 200;

const SUMMARY: &str = "Notifications to the user: send one from this conversation, which reaches the user's browsers and phone even with Jush closed, or check whether one would reach the user.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "A notification to the user's browsers and phone.";

const SEND_SUMMARY: &str = "Send the user a notification: its title and body show in the system's notifications, and a click opens this conversation. When no browser takes it, the conversation shows the user a card that turns notifications on.";

const STATUS_SUMMARY: &str = "Say whether a notification would reach the user: how many of the user's browsers have notifications on, and how many of them take the agent's notifications, with a warning on stderr when none does; the conversation then shows the user a card that turns them on. The user chooses this in Settings › Notifications; no command changes it.";

/// What the warnings add: the user is asked already.
const CARD: &str = "the conversation shows the user a card that turns them on, unless the user dismissed it here";

/// The input of `send`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    #[schemars(length(min = 1, max = TITLE_MAX))]
    title: String,
    #[schemars(length(max = BODY_MAX))]
    body: Option<String>,
}

/// The input of `status`, which takes none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// `status --json`.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Status {
    /// Whether a notification would reach the user: some browser takes the
    /// agent's notifications.
    reachable: bool,
    /// The user's browsers with notifications on.
    browsers: usize,
    /// Those of them that take the agent's notifications.
    agent_notifies: usize,
}

/// The plugin's commands: the `jush notify` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![notify_group()]).expect("the notify group is a valid declaration")
}

fn notify_group() -> GroupBuilder {
    GroupBuilder::new("notify", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("send", SEND_SUMMARY)
                .input::<SendArgs>()
                .describe("title", format!("The notification's title, 1 to {TITLE_MAX} characters, such as \"Deploy finished\"."))
                .describe("body", format!("What it says under the title, at most {BODY_MAX} characters."))
                .positionals(["title", "body"])
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("status", STATUS_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Status>()
                .bind(PortHandled),
        )
}

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`] passed.
pub(crate) async fn run(cards: &Cards, invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let leaf = invocation.path.last().cloned().unwrap_or_default();
    match leaf.as_str() {
        "send" => send(cards, args(&invocation)?, &invocation, port).await,
        "status" => {
            let NoArgs {} = args(&invocation)?;
            status(cards, &invocation, port).await
        }
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

fn args<A: DeserializeOwned>(invocation: &RpcInvocation) -> Result<A, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone()))
        .map_err(|error| PluginError::failed(format!("the arguments do not decode as declared: {error}")))
}

fn conversation_of(invocation: &RpcInvocation) -> Result<ConversationId, PluginError> {
    ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| PluginError::failed("the call names no conversation"))
}

/// The command's path as its caller wrote it, such as `jush notify send`,
/// which a warning begins with.
fn command(invocation: &RpcInvocation) -> String {
    format!("jush {}", invocation.path.join(" "))
}

async fn send(cards: &Cards, args: SendArgs, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let SendArgs { title, body } = args;
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err(PluginError::Usage { message: "the title is blank".into() });
    }
    let message = PushMessage::Agent {
        conversation_id: conversation.clone(),
        id: uuid::Uuid::new_v4().to_string(),
        title,
        body: body.map(|body| body.trim().to_owned()).unwrap_or_default(),
    };
    // Counted now, so the agent is told at once; delivery goes on in the
    // background, and a browser its push service no longer knows is
    // dropped then.
    match notify(port, message, invocation.woken_by.clone()).await? {
        Notified::Nowhere {} => {
            ask_to_turn_on(cards, port, &conversation).await?;
            let what = format!("no browser of the user takes the agent's notifications now; {CARD}");
            port.rpc().stderr(warning(&command(invocation), &what)).await?;
        }
        // The user sees the conversation, on every browser that would
        // notify, so none does.
        Notified::Shown {} => port.rpc().stdout("Not sent: the user has this conversation open.\n").await?,
        Notified::Sending { to: 1 } => port.rpc().stdout("Sending to 1 browser.\n").await?,
        Notified::Sending { to } => port.rpc().stdout(format!("Sending to {to} browsers.\n")).await?,
    }
    Ok(0)
}

async fn status(cards: &Cards, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let reach = reach(port).await?;
    let status = Status {
        reachable: reach.agent_notifies > 0,
        browsers: reach.browsers,
        agent_notifies: reach.agent_notifies,
    };
    let advice = match (status.browsers, status.agent_notifies) {
        (0, _) => Some("notifications are off in every browser of the user"),
        (_, 0) => Some("no browser of the user takes the agent's notifications"),
        _ => None,
    };
    if let Some(advice) = advice {
        ask_to_turn_on(cards, port, &conversation).await?;
        port.rpc().stderr(warning(&command(invocation), &format!("{advice}; {CARD}"))).await?;
    }
    if invocation.json {
        let text = serde_json::to_string(&status).map_err(PluginError::failed)?;
        port.rpc().stdout(format!("{text}\n")).await?;
        return Ok(0);
    }
    let mut fields = Fields::new();
    fields
        .field("Reachable", status.reachable)
        .field("Browsers", status.browsers)
        .field("Agent notifications", status.agent_notifies);
    port.rpc().stdout(fields.render()).await?;
    Ok(0)
}

/// Shows the card that asks the user to turn notifications on in
/// `conversation`, unless it shows it, the user dismissed it there, or a
/// browser of the user takes the agent's notifications.
///
/// A browser that subscribes clears every card it finds; one that subscribes
/// while the card goes up finds none, so whether a browser takes them is read
/// again once it is up, and the card comes down then.
async fn ask_to_turn_on(cards: &Cards, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
    if reach(port).await?.agent_notifies > 0 || !cards.raise(port, conversation).await? {
        return Ok(());
    }
    if reach(port).await?.agent_notifies > 0 {
        cards.clear(port).await?;
    }
    Ok(())
}

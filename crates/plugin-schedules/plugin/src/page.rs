//! The web app's data and calls: the sidebar and each conversation's
//! Schedules menu read the user state, and the menu's switch and Delete call
//! `update` and `delete`. The agent does the rest, with `jush schedule`.

use jush_plugin_interface::{Method, Page, PluginError, PluginPort, Scope, State as PageState};
use jush_web_api_protocol::ids::ConversationId;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::State;
use crate::protocol::{DeleteSchedule, SchedulePatch, SchedulesReason, SchedulesState, UpdateSchedule};
use crate::scheduler::ScheduleError;

pub(crate) fn page() -> Page {
    Page::new("@jush-agent/plugin-schedules")
        .user_state(PageState::new::<SchedulesState>())
        .method(Method::new::<UpdateSchedule, ()>("update", Scope::Conversation))
        .method(Method::new::<DeleteSchedule, ()>("delete", Scope::Conversation))
        .reasons::<SchedulesReason>()
}

/// Every conversation's schedules.
pub(crate) async fn user_state(state: &State, port: &PluginPort) -> Result<SchedulesState, PluginError> {
    state.user_state(port).await
}

fn plain<P: DeserializeOwned>(params: Map<String, Value>) -> Result<P, PluginError> {
    serde_json::from_value(Value::Object(params)).map_err(|error| PluginError::Usage {
        message: error.to_string(),
    })
}

/// A refusal in words for the user; a schedule the conversation no longer
/// has is one the page words by its reason.
fn refused(error: ScheduleError) -> PluginError {
    match error {
        ScheduleError::NotFound => PluginError::refused(SchedulesReason::NotFound.word(), "This schedule no longer exists."),
        error => error.into(),
    }
}

pub(crate) async fn call(
    state: &State,
    method: &str,
    params: Map<String, Value>,
    conversation: Option<&ConversationId>,
    port: &PluginPort,
) -> Result<Value, PluginError> {
    match (method, conversation) {
        ("update", Some(conversation)) => {
            let UpdateSchedule { id, paused } = plain(params)?;
            let patch = SchedulePatch { paused: Some(paused), ..SchedulePatch::default() };
            state.edit(port, conversation, &id, false, None, |_| Ok(patch.clone())).await.map_err(refused)?;
            Ok(Value::Null)
        }
        ("delete", Some(conversation)) => {
            let DeleteSchedule { id } = plain(params)?;
            state.delete(port, conversation, &id).await.map_err(refused)?;
            Ok(Value::Null)
        }
        (method, _) => Err(PluginError::failed(format!("the plugin has no method \"{method}\" here"))),
    }
}

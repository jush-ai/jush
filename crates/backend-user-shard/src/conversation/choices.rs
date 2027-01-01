//! What tells the main agent to put choices after its questions, while the
//! user has To-Dos on. Which questions are unanswered is the conversation
//! database's to say (`jush_backend_database::choices`), and an answer is a
//! comment of the message that sends it.

use std::rc::Weak;

use futures_util::future::LocalBoxFuture;
use jush_agent_server::RootCapabilities;
use jush_agent_tools::CapabilityEntry;
use jush_web_api_protocol::settings::QuickReplies;

use crate::shard::Shard;

const CAPABILITY_ID: &str = "choices";
const CAPABILITY_LABEL: &str = "<choices> (questions with choices)";
const CAPABILITY_TEXT: &str = "- Questions with choices: Ask the user about each thing you leave for them to decide; do not only mention it. When they can answer by choosing, put the options right after the question, each a few words they would say back to you:\n<choices>\n<option>Yes, go ahead</option>\n<option>Not yet</option>\n</choices>\n  `<choices multiple>` takes several picks. The page adds a field for any other answer. The user can answer once your turn ends.";

/// The main agent's questions with choices, while the user has them on.
pub(crate) struct QuestionsWithChoices {
    /// Weak: the shard owns the agent server that holds this.
    pub(crate) shard: Weak<Shard>,
}

impl RootCapabilities for QuestionsWithChoices {
    fn current(&self) -> LocalBoxFuture<'_, Result<Vec<CapabilityEntry>, String>> {
        Box::pin(async move {
            let shard = self.shard.upgrade().ok_or_else(|| "the backend is shutting down".to_owned())?;
            let preferences = shard
                .services()
                .control
                .preferences(shard.user().clone())
                .await
                .map_err(|error| error.to_string())?;
            Ok(if preferences.quick_replies() == QuickReplies::Todos {
                vec![CapabilityEntry {
                    id: CAPABILITY_ID.to_owned(),
                    label: CAPABILITY_LABEL.to_owned(),
                    text: CAPABILITY_TEXT.to_owned(),
                }]
            } else {
                Vec::new()
            })
        })
    }
}

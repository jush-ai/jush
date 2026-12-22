//! A conversation's creation.
//!
//! One request makes the conversation with what it starts with, its target and
//! its settings. Each is checked as its own change would check it before
//! anything is created, so a refused one creates nothing.
//!
//! A first message the request carries is admitted once the record exists
//! (`create_conversation_sending`), as the conversation lane admits a
//! `send` (`lane.rs`, `admit_first_message`): the creation does not wait
//! for the page's lane, and the conversation exists whether or not the
//! session takes the message.
//!
//! Each plugin that keeps something of a conversation hears of the new one,
//! with what the request says to it, once the record exists and before the
//! first message is admitted. One that fails takes the creation back.
//!
//! Its directory is selected as a move's is, in the transaction that creates
//! it, which makes the directory's project when there is none, by the
//! directory's name on its device (`crates/core-store/src/selection.rs`).
//!
//! A creation may bring the history the conversation's agent had before,
//! which is stored before the record publishes the conversation
//! (`earlier_history.rs`).

use std::collections::BTreeMap;

use jush_core_store::conversation_index::{ConversationStart, Creation};
use jush_core_store::projects::ProjectRecord;
use jush_core_device_access::transition::ChangeRefusal;
use jush_core_sync::Part;
use jush_plugin_interface::PluginError;
use jush_web_api_protocol::conversations::{
    ConversationTarget, CreateConversation, FirstMessageAnswer, ModelSettings,
};
use jush_web_api_protocol::ids::ConversationId;
use serde_json::Value;

use super::earlier_history::HistoryBatches;
use crate::Core;

/// What the plugins hear of a new conversation.
#[derive(Debug, Clone, Default)]
pub(crate) struct ToldPlugins {
    /// What the creation says to each plugin, by its id.
    pub(crate) options: BTreeMap<String, Value>,
    /// The conversation whose agent created it.
    pub(crate) started_by: Option<ConversationId>,
}

impl Core {
    /// Creates the conversation as the request says, with the history
    /// `history` brings when one does, then admits the first message it
    /// carries, if any, in the session the creation opens
    /// (`admit_first_message`), after that history. The conversation exists
    /// whatever the message's answer is, and one that already existed takes
    /// the message as a repeated request would: once.
    pub async fn create_conversation_sending(
        &self,
        mut request: CreateConversation,
        history: Option<HistoryBatches>,
    ) -> Result<(Creation, Option<FirstMessageAnswer>), ChangeRefusal> {
        let first_message = request.first_message.take();
        let creation = match history {
            Some(history) => self.create_with_history(request, history).await?,
            None => self.create_conversation(request).await?,
        };
        let answer = match (&creation, first_message) {
            (Creation::Created(record) | Creation::Existing(record), Some(message)) => {
                Some(self.this().admit_first_message(&record.id, message).await)
            }
            _ => None,
        };
        Ok((creation, answer))
    }

    /// Creates the user's conversation `request.id` as the request says,
    /// without its first message, which the caller admits. The
    /// user's conversation of that id answers as it is, and nothing of the
    /// request applies to it.
    ///
    /// One creation of an id at a time: a repeated request finds the
    /// conversation once its plugins took it, and a creation that is taken
    /// back takes back none made after it.
    pub async fn create_conversation(
        &self,
        request: CreateConversation,
    ) -> Result<Creation, ChangeRefusal> {
        let _turn = self
            .creations()
            .acquire(request.id.as_str().to_ascii_lowercase())
            .await;
        let store = self.store();
        if let Some(record) = store.conversation(request.id.clone()).await? {
            return Ok(Creation::Existing(record));
        }
        let id = request.id.clone();
        let (start, told) = self.conversation_start(request).await?;
        self.create_started(id, start, told).await
    }

    /// Creates the user's conversation `id` with what `start` says, checked:
    /// the page's request, or an agent's `jush conversation new`
    /// (`organize.rs`).
    pub(crate) async fn create_started(
        &self,
        id: ConversationId,
        mut start: ConversationStart,
        told: ToldPlugins,
    ) -> Result<Creation, ChangeRefusal> {
        // Its directory is the one its device names (§ Resolve a target).
        start.target = self.device_core().resolved_destination(start.target).await?;
        let created = self.store().create_conversation_selecting(id, start).await?;
        self.announce_creation(created, told).await
    }

    /// What the request `request` starts a conversation with, checked, its
    /// target resolved, and what the plugins hear of it.
    pub(super) async fn resolved_start(
        &self,
        request: CreateConversation,
    ) -> Result<(ConversationStart, ToldPlugins), ChangeRefusal> {
        let (mut start, told) = self.conversation_start(request).await?;
        start.target = self.device_core().resolved_destination(start.target).await?;
        Ok((start, told))
    }

    /// Answers a creation as the store made it: tells the plugins of a
    /// conversation it created and shows it on the user's pages, with the
    /// project its directory made, if it made one. A plugin that fails takes
    /// the conversation back.
    pub(super) async fn announce_creation(
        &self,
        (created, made): (Creation, Option<ProjectRecord>),
        told: ToldPlugins,
    ) -> Result<Creation, ChangeRefusal> {
        if made.is_some() {
            self.mark(Part::Projects);
        }
        match created {
            Creation::Created(record) => {
                let id = &record.id;
                if let Err(error) = self.plugins().conversation_created(id, told.options, told.started_by.as_ref()).await {
                    tracing::error!(event = "conversation.plugins_failed", conversation = %id, %error, "a plugin did not take a new conversation, which is removed");
                    if let Err(error) = self.delete_conversation(id).await {
                        tracing::error!(event = "conversation.take_back_failed", conversation = %id, %error, "a conversation a plugin did not take was not removed");
                    }
                    return Err(match error {
                        PluginError::Usage { .. } | PluginError::Refused { .. } => ChangeRefusal::PluginOptions(error.to_string()),
                        error => ChangeRefusal::PluginFailed(error.to_string()),
                    });
                }
                self.mark(Part::Conversation(record.id.clone()));
                self.mark(Part::ConversationOrder);
                Ok(Creation::Created(record))
            }
            Creation::Unselectable(reason) => Err(reason.into()),
            created => Ok(created),
        }
    }

    /// What the conversation starts with, each part checked as a patch
    /// checks it.
    async fn conversation_start(
        &self,
        request: CreateConversation,
    ) -> Result<(ConversationStart, ToldPlugins), ChangeRefusal> {
        self.plugins()
            .check_versions(&request.plugin_versions)
            .map_err(|error| ChangeRefusal::PluginVersions(error.to_string()))?;
        self.plugins().check_options(&request.plugin_options).map_err(|plugin| {
            ChangeRefusal::PluginOptions(format!("No plugin \"{plugin}\" keeps something of a conversation, so it takes no options"))
        })?;
        let told = ToldPlugins { options: request.plugin_options, started_by: None };
        let target = request
            .target
            .unwrap_or(ConversationTarget::Cloud { path: None });
        let model = match request.model {
            Some(choice) => Some(
                self.chosen_selection(&ModelSettings {
                    provider_id: choice.provider_id,
                    model_id: choice.model_id,
                    thinking_effort: request.thinking_effort,
                    service_tier_id: request.service_tier_id.flatten(),
                })
                .await?,
            ),
            None if request.thinking_effort.is_some() || request.service_tier_id.is_some() => {
                return Err(ChangeRefusal::ModelNotSelected);
            }
            None => None,
        };
        let start = ConversationStart {
            workspace: request.workspace_id,
            title: request.title.map(|title| title.into_string()),
            pinned: request.pinned.unwrap_or(false),
            target,
            model,
            browser_profile: request.browser_profile,
            system_prompt: request.system_prompt,
            commands: request.commands,
            plugin_versions: request.plugin_versions,
            context_limit: request.context_limit,
        };
        Ok((start, told))
    }
}

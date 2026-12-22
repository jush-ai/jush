//! The card that asks the user to turn notifications on, in each
//! conversation whose agent found that nothing takes them.
//!
//! A conversation's card is the plugin's value `card.<conversation>`: absent,
//! `shown` or `dismissed`. The agent's check raises it from absent to
//! `shown`, a browser that takes the agent's notifications removes every
//! `shown`, and Dismiss sets `dismissed`, which stays, so the conversation
//! never shows it again.

use jush_plugin_interface::{PluginError, PluginPort, Scope, StoredValue};
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// The prefix of a card's value key.
const PREFIX: &str = "card.";

/// What a conversation's card is, once its agent's check raised it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Card {
    Shown,
    Dismissed,
}

fn key(conversation: &ConversationId) -> String {
    format!("{PREFIX}{conversation}")
}

fn card(stored: &StoredValue) -> Result<Card, PluginError> {
    serde_json::from_value(stored.value.clone()).map_err(|error| PluginError::failed(format!("a card does not read: {error}")))
}

fn encode(card: Card) -> serde_json::Value {
    serde_json::to_value(card).expect("a card encodes as JSON")
}

/// The user's cards.
#[derive(Default)]
pub(crate) struct Cards {
    /// Held by each change, so two never interleave.
    changing: Mutex<()>,
}

impl Cards {
    /// The conversations that show their card.
    pub async fn shown(&self, port: &PluginPort) -> Result<Vec<ConversationId>, PluginError> {
        Ok(self.stored(port).await?.into_iter().map(|(conversation, _)| conversation).collect())
    }

    /// The conversations that show their card, each with its value's
    /// revision.
    async fn stored(&self, port: &PluginPort) -> Result<Vec<(ConversationId, u64)>, PluginError> {
        let mut shown = Vec::new();
        for (key, stored) in port.values().await? {
            let Some(conversation) = key.strip_prefix(PREFIX) else {
                continue;
            };
            if card(&stored)? == Card::Shown {
                let conversation = ConversationId::try_from(conversation)
                    .map_err(|_| PluginError::failed(format!("the value \"{key}\" names no conversation")))?;
                shown.push((conversation, stored.revision));
            }
        }
        Ok(shown)
    }

    /// Shows the card in `conversation`, unless it shows it or the user
    /// dismissed it there. Answers whether it now shows it newly.
    pub async fn raise(&self, port: &PluginPort, conversation: &ConversationId) -> Result<bool, PluginError> {
        let _changing = self.changing.lock().await;
        let key = key(conversation);
        if port.value(key.clone()).await?.is_some() {
            return Ok(false);
        }
        port.write_value(key, encode(Card::Shown), None).await?;
        port.changed(Scope::User).await?;
        Ok(true)
    }

    /// Takes the card from every conversation that shows it.
    pub async fn clear(&self, port: &PluginPort) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        let shown = self.stored(port).await?;
        if shown.is_empty() {
            return Ok(());
        }
        for (conversation, revision) in shown {
            port.remove_value(key(&conversation), revision).await?;
        }
        port.changed(Scope::User).await?;
        Ok(())
    }

    /// Dismisses the card in `conversation` for good.
    pub async fn dismiss(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        let key = key(conversation);
        let revision = port.value(key.clone()).await?.map(|stored| stored.revision);
        port.write_value(key, encode(Card::Dismissed), revision).await?;
        port.changed(Scope::User).await?;
        Ok(())
    }

    /// Forgets the card of `conversation`, which was deleted.
    pub async fn forget(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        let key = key(conversation);
        if let Some(stored) = port.value(key.clone()).await? {
            port.remove_value(key, stored.revision).await?;
            port.changed(Scope::User).await?;
        }
        Ok(())
    }
}

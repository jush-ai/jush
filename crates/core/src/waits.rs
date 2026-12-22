//! What the calls of a conversation's plugins wait for the user for
//! (`crates/core-store/src/waits.rs`): the conversation's summary says since
//! when each waits, and whoever follows the conversation hears of it.

use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_web_api_protocol::ids::ConversationId;

use super::Core;

impl Core {
    /// The call `call` of the plugin `plugin` waits for the user of
    /// `conversation` for `title`, or with none no longer does.
    pub(crate) async fn wait_for_user(
        &self,
        plugin: &str,
        conversation: &ConversationId,
        call: &str,
        title: Option<String>,
    ) -> Result<(), StorageError> {
        let store = self.store();
        let changed = match title {
            Some(title) => store
                .wait_for_user(plugin.to_owned(), call.to_owned(), conversation.clone(), title)
                .await?
                .then(|| conversation.clone()),
            None => store.end_wait_for_user(plugin.to_owned(), call.to_owned()).await?,
        };
        if let Some(conversation) = changed {
            self.mark(Part::Conversation(conversation));
        }
        Ok(())
    }
}

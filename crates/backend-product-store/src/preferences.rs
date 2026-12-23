//! The web app's preferences: one row, none until the first is saved.

use jush_core_store::StorageError;
use jush_core_store::columns::{json, to_json};
use jush_web_api_protocol::web_preferences::WebPreferences;
use rusqlite::{Connection, OptionalExtension};

use crate::store::ProductStore;

impl ProductStore {
    /// The saved preferences; with none saved there are no overrides.
    pub async fn preferences(&self) -> Result<WebPreferences, StorageError> {
        self.call(|connection, _| saved(connection)).await
    }

    /// Merges a patch into the preferences with `merge`, which takes the
    /// saved preferences and answers them patched. The read, the merge and the
    /// write are one transaction, so patches of different fields that arrive
    /// together all stay.
    pub async fn patch_preferences(
        &self,
        merge: impl FnOnce(WebPreferences) -> WebPreferences + Send + 'static,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let preferences = merge(saved(&transaction)?);
            transaction.execute(
                "INSERT INTO web_preferences (id, preferences) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE SET preferences = excluded.preferences",
                [to_json(&preferences)],
            )?;
            transaction.commit()?;
            Ok(())
        })
        .await
    }
}

fn saved(connection: &Connection) -> Result<WebPreferences, StorageError> {
    let saved: Option<String> = connection
        .query_row("SELECT preferences FROM web_preferences", [], |row| row.get(0))
        .optional()?;
    match saved {
        Some(text) => json("web_preferences", "preferences", &text),
        None => Ok(WebPreferences::default()),
    }
}

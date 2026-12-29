//! The schedules plugin decides what fires. The server can commit its
//! values together, read saved input and output, and resume a pending
//! session only where the product still allows work.

use jush_core::Core;
use jush_core_device_access::root_of;
use jush_core_store::{StorageError, plugin_secrets, seal::Row, tree};
use jush_plugin_host::store::{SecretRow, Written};
use jush_plugin_interface::{EndedTurn, TurnStanding};
use jush_plugin_schedules::{Change, PLUGIN, Receipt, SecretChange, Target};
use jush_plugin_subagents::index::Sharing;
use jush_shared_types::{BlockId, SentBy, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde_json::{Map, Value};

use super::{mail, pools::pools, schedule_index};

pub(crate) async fn commit(core: &Core, changes: Vec<Change>, secret: Option<SecretChange>) -> Result<bool, StorageError> {
    let secret = secret.map(|change| {
        let (name, value, revision) = match change {
            SecretChange::Rotate { name, revision } => {
                let row = Row::PluginSecret { plugin: PLUGIN, user: core.user(), name: name.as_str() };
                let sealed = core.store().key().seal(row, jush_plugin_schedules::new_secret().as_bytes());
                (name, Some(sealed), revision)
            }
            SecretChange::Forget { name, revision } => (name, None, Some(revision)),
        };
        (SecretRow { plugin: PLUGIN.to_owned(), name: name.into() }, value, revision)
    });
    let pools = pools(core);
    core.store().call(move |db, _| {
        pools.ready(db)?;
        let tx = db.transaction()?;
        if !schedule_index::apply(&tx, changes)? { return Ok(false) }
        if let Some((row, sealed, revision)) = secret
            && matches!(plugin_secrets::change_in(&tx, row, sealed, revision)?, Written::Conflict)
        { return Ok(false) }
        tx.commit()?;
        Ok(true)
    }).await
}

pub(crate) async fn target(core: &Core, id: ConversationId) -> Result<Target, StorageError> {
    let pools = pools(core);
    core.store().call(move |db, _| {
        pools.ready(db)?;
        schedule_index::target(db, &*pools, &id)
    }).await
}

pub(crate) async fn receipt(
    core: &Core, to: ConversationId, id: TurnId, unread: bool, facts: Map<String, Value>,
) -> Result<Receipt, StorageError> {
    let sender = SentBy { plugin: PLUGIN.to_owned(), unread, facts };
    let root = root_of(&to);
    let saved = core.store().databases().read(&to, move |db| tree::received_from(db, &root, &id, &sender)).await?;
    Ok(match saved {
        None | Some(tree::SavedInput::Missing) => Receipt::Missing,
        Some(tree::SavedInput::Conflict) => Receipt::Conflict,
        Some(tree::SavedInput::Queued | tree::SavedInput::Written | tree::SavedInput::Withdrawn) => Receipt::Saved,
    })
}

pub(crate) async fn result(core: &Core, to: ConversationId, id: TurnId) -> Result<Option<TurnStanding>, String> {
    let result = core.saved_input_result(&to, id.clone()).await.map_err(|e| e.to_string())?;
    if matches!(result, Some(TurnStanding::Queued)) && core.agent().tree(&root_of(&to)).is_none() {
        match target(core, to.clone()).await.map_err(|e| e.to_string())? {
            Target::Stopped | Target::Gone => return Ok(None),
            Target::Archived => return Ok(result),
            Target::Active => {
                core.open_for_plugin(&to).await.map_err(|e| e.to_string())?;
                return core.saved_input_result(&to, id).await.map_err(|e| e.to_string());
            }
        }
    }
    Ok(result)
}

pub(crate) async fn finish(
    core: &Core, source: ConversationId, id: BlockId, to: ConversationId,
) -> Result<Option<EndedTurn>, StorageError> {
    let Some(mut end) = core.saved_end(&source, id).await? else { return Ok(None) };
    if let Some(answer) = end.answer.take() {
        end.answer = Some(mail::prepare(core, source, to, answer).await.0);
    }
    Ok(Some(end))
}

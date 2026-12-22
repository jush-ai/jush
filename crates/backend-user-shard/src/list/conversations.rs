//! What the pages, the editors and an agent change of a conversation in the
//! list: its making and its forks, its fields one by one, its archive.

use jush_backend_conversation_list::conversations::{NewRow, RowMade, RowOutcome};
use jush_core::Core;
use jush_core::conversation::{ForkPoint, ForkRefusal};
use jush_core_device_access::transition::ChangeRefusal;
use jush_core_store::StorageError;
use jush_core_store::conversation_index::{Creation, RecordChange};
use jush_core_sync::Part;
use jush_conversation_lane_protocol::Refusal;
use jush_web_api_protocol::conversations::{
    ConversationMetadata, ConversationPatch, ConversationTarget, CreateConversation, FirstMessageAnswer,
};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, WorkspaceId};
use jush_web_api_protocol::listed::{
    CreateListedConversation, CreatedListedConversation, ListedConversation, ListedField, ListedFieldResult, ListedFork,
    ListedPatch, ListedTarget, ListedUpdate,
};

use super::lane::ARCHIVED;
use super::{ConversationList, ListRefusal, listed_conversation, projects_marked};

/// What a request to make a conversation came to.
pub enum Made<T> {
    /// The request made it.
    New(T),
    /// The user has it already, and nothing of the request applied to it.
    There(T),
    /// The id is not free: a Fork holds it.
    Unavailable,
}

/// Makes the conversation `request` describes, its row first, and admits the
/// first message the request carries once it exists. The user's conversation
/// of that id answers as it is.
pub async fn create(core: &Core, request: CreateListedConversation) -> Result<Made<CreatedListedConversation>, ListRefusal> {
    let CreateListedConversation {
        id,
        workspace_id,
        title,
        pinned,
        model,
        thinking_effort,
        service_tier_id,
        target,
        plugin_options,
        first_message,
    } = request;
    let list = ConversationList::of(core);
    let _turn = list.creations.acquire(id.as_str().to_ascii_lowercase()).await;
    // A repeated request applies nothing, so what it names may be gone.
    let target = match target {
        Some(target) if core.store().conversation(id.clone()).await?.is_none() => {
            Some(core_target(core, &workspace_id, target).await?)
        }
        _ => None,
    };
    // One archived since the request made it starts no work.
    let archived = first_message.is_some() && list.store.archived(id.clone()).await? == Some(true);
    let row = NewRow {
        workspace: workspace_id,
        title: title.map(|title| title.into_string()),
        pinned: pinned.unwrap_or_default(),
    };
    let request = CreateConversation {
        id: id.clone(),
        model,
        thinking_effort,
        service_tier_id,
        target,
        plugin_options,
        started_by: None,
        browser_profile: None,
        system_prompt: None,
        commands: None,
        plugin_versions: Default::default(),
        context_limit: None,
        first_message: first_message.filter(|_| !archived),
    };
    let (creation, first_message) =
        with_row(core, &id, row, core.create_conversation_sending(request, None)).await??;
    let made = match creation {
        Creation::Created(_) => Made::New,
        Creation::Existing(_) => Made::There,
        Creation::Unavailable => return Ok(Made::Unavailable),
        Creation::Unselectable(reason) => return Err(ChangeRefusal::from(reason).into()),
    };
    let (conversation, metadata) = shown(core, &id).await?.ok_or(ChangeRefusal::NotFound)?;
    let refused = archived.then(|| FirstMessageAnswer::Refused {
        refusal: Refusal::new(ErrorCode::ConversationArchived, ARCHIVED),
    });
    Ok(made(CreatedListedConversation {
        conversation,
        metadata,
        first_message: refused.or(first_message),
    }))
}

/// Runs `make`, the core's part of making the conversation `id`, once the
/// list holds `row` for it. The row goes when the core has no such
/// conversation afterwards. Its caller holds the turn of `id`'s creations.
pub(super) async fn with_row<T>(
    core: &Core,
    id: &ConversationId,
    row: NewRow,
    make: impl Future<Output = T>,
) -> Result<T, ListRefusal> {
    match ConversationList::of(core).store.add_conversation(id.clone(), row).await? {
        RowMade::Made | RowMade::Exists => {}
        RowMade::WorkspaceNotFound => return Err(ListRefusal::WorkspaceNotFound),
    }
    let made = make.await;
    remove_unmade(core, id).await?;
    Ok(made)
}

/// Removes the row of `id` when the core has no conversation of it. Its
/// caller holds the turn of `id`'s creations.
pub(super) async fn remove_unmade(core: &Core, id: &ConversationId) -> Result<(), StorageError> {
    if core.store().conversation(id.clone()).await?.is_none() {
        ConversationList::of(core).store.remove_conversation(id.clone()).await?;
    }
    Ok(())
}

/// Where the core runs a conversation of `workspace` whose list names
/// `target`: a project is its directory, on its device or the Cloud.
pub(crate) async fn core_target(
    core: &Core,
    workspace: &WorkspaceId,
    target: ListedTarget,
) -> Result<ConversationTarget, ListRefusal> {
    let project_id = match target {
        ListedTarget::Cloud { path } => return Ok(ConversationTarget::Cloud { path }),
        ListedTarget::Device { device_id, path } => return Ok(ConversationTarget::Device { device_id, path }),
        ListedTarget::Project { project_id } => project_id,
    };
    let project = ConversationList::of(core)
        .store
        .project(project_id)
        .await?
        .filter(|project| project.workspace == *workspace && !project.deleted)
        .ok_or(ListRefusal::ProjectNotFound)?;
    let device = core.store().device(project.device.clone()).await?.ok_or(ListRefusal::ProjectNotFound)?;
    Ok(match device.kind {
        DeviceKind::Managed => ConversationTarget::Cloud { path: Some(project.path) },
        DeviceKind::User => ConversationTarget::Device { device_id: project.device, path: project.path },
    })
}

/// The user's conversation `id` as the list shows it, with its metadata.
async fn shown(core: &Core, id: &ConversationId) -> Result<Option<(ListedConversation, ConversationMetadata)>, StorageError> {
    let Some(conversation) = listed_conversation(core, id).await? else {
        return Ok(None);
    };
    let Some(record) = core.store().conversation(id.clone()).await? else {
        return Ok(None);
    };
    Ok(Some((conversation, core.conversation_metadata(record).await?)))
}

/// Forks the user's conversation `source` into `id`, its history ending where
/// `point` says, in the source's workspace, first in the sidebar; answers
/// whether this request made it.
pub async fn fork(
    core: &Core,
    source: ConversationId,
    id: ConversationId,
    point: ForkPoint,
) -> Result<(ListedFork, bool), ForkRefusal> {
    let list = ConversationList::of(core);
    let _turn = list.creations.acquire(id.as_str().to_ascii_lowercase()).await;
    list.store.add_fork(id.clone(), source.clone()).await?;
    let forked = core.fork(source, id.clone(), point).await;
    remove_unmade(core, &id).await?;
    let created = forked?.created;
    // A repeated request finds the fork as it is by now, which the user may
    // have archived with its project.
    if created && list.store.conversation_made(id.clone()).await? {
        projects_marked(core);
    }
    core.mark(Part::Conversation(id.clone()));
    core.mark(Part::ConversationOrder);
    let (conversation, metadata) = shown(core, &id).await?.ok_or(ForkRefusal::SourceNotFound)?;
    Ok((ListedFork { conversation, metadata }, created))
}

/// Applies each field of `patch` to the user's conversation `id` on its own,
/// the archive first, so archiving and renaming together archives and refuses
/// the rename; a field applied stays applied whatever the others do. None
/// when the user has no such conversation.
pub async fn apply_patch(core: &Core, id: &ConversationId, patch: ListedPatch) -> Result<Option<ListedUpdate>, StorageError> {
    let list = ConversationList::of(core);
    let Some(row) = list.store.conversation(id.clone()).await? else {
        return Ok(None);
    };
    let mut results = Vec::new();
    let settings = patch.settings();
    if let Some(archived) = patch.archived {
        let changed = if archived { archive(core, id).await } else { restore(core, id).await };
        results.push(result(ListedField::Archived, changed));
    }
    if let Some(title) = patch.title {
        results.push(result(ListedField::Title, rename(core, id, title.into_string()).await));
    }
    if let Some(pinned) = patch.pinned {
        let outcome = list.store.pin_conversation(id.clone(), pinned).await;
        let changed = outcome.map_err(ListRefusal::from).and_then(applied);
        if changed.is_ok() {
            core.mark(Part::Conversation(id.clone()));
            core.mark(Part::ConversationOrder);
        }
        results.push(result(ListedField::Pinned, changed));
    }
    results.extend(change_in_core(core, id, &row.workspace, settings, patch.target).await?);
    Ok(shown(core, id).await?.map(|(conversation, metadata)| ListedUpdate {
        conversation,
        metadata,
        results,
    }))
}

/// Applies `settings` and a move to `target`, which are the core's, to the
/// conversation `id` of `workspace`.
async fn change_in_core(
    core: &Core,
    id: &ConversationId,
    workspace: &WorkspaceId,
    mut settings: ConversationPatch,
    target: Option<ListedTarget>,
) -> Result<Vec<ListedFieldResult>, StorageError> {
    let named: Vec<ListedField> = [
        (settings.model.is_some(), ListedField::Model),
        (settings.thinking_effort.is_some(), ListedField::ThinkingEffort),
        (settings.service_tier_id.is_some(), ListedField::ServiceTierId),
        (target.is_some(), ListedField::Target),
    ]
    .into_iter()
    .filter_map(|(named, field)| named.then_some(field))
    .collect();
    if named.is_empty() {
        return Ok(Vec::new());
    }
    if ConversationList::of(core).store.archived(id.clone()).await? == Some(true) {
        return Ok(named.into_iter().map(|field| result(field, Err(ListRefusal::Archived))).collect());
    }
    let mut refused = None;
    if let Some(target) = target {
        match core_target(core, workspace, target).await {
            Ok(target) => settings.target = Some(target),
            Err(refusal) => refused = Some(result(ListedField::Target, Err(refusal))),
        }
    }
    let mut results = Vec::new();
    if settings != ConversationPatch::default() {
        let update = core.apply_patch(id, settings).await?;
        results.extend(update.into_iter().flat_map(|update| update.results).filter_map(ListedFieldResult::of));
    }
    results.extend(refused);
    Ok(results)
}

/// How the change of `field` went.
fn result(field: ListedField, changed: Result<(), ListRefusal>) -> ListedFieldResult {
    match changed {
        Ok(()) => ListedFieldResult::Applied { field },
        Err(refusal) => {
            let (code, http_status): (ErrorCode, u16) = refusal.code();
            ListedFieldResult::Failed {
                field,
                code,
                message: refusal.to_string(),
                http_status,
            }
        }
    }
}

fn applied(outcome: RowOutcome) -> Result<(), ListRefusal> {
    match outcome {
        RowOutcome::Applied => Ok(()),
        RowOutcome::Archived => Err(ListRefusal::Archived),
        RowOutcome::Missing => Err(ChangeRefusal::NotFound.into()),
    }
}

/// Titles the conversation `id` `title`, as the user or an agent does.
pub(crate) async fn rename(core: &Core, id: &ConversationId, title: String) -> Result<(), ListRefusal> {
    applied(ConversationList::of(core).store.rename_conversation(id.clone(), title).await?)?;
    core.mark(Part::Conversation(id.clone()));
    Ok(())
}

/// Archives the conversation `id` in the list while the core holds it for its
/// devices to let go of it, so no work starts there in between. One whose
/// work runs refuses it.
async fn archive(core: &Core, id: &ConversationId) -> Result<(), ListRefusal> {
    let list = ConversationList::of(core);
    let _turn = list.archives.acquire().await;
    match list.store.archived(id.clone()).await? {
        None => return Err(ChangeRefusal::NotFound.into()),
        Some(true) => return Ok(()),
        Some(false) => {}
    }
    let ids = vec![id.clone()];
    let listed = async { Ok::<_, ListRefusal>(list.store.archive_conversations(ids.clone()).await?) };
    core.release_with(&ids, listed).await?;
    archived(core, id);
    core.mark(Part::ConversationOrder);
    Ok(())
}

/// What follows the archive of `id`.
pub(super) fn archived(core: &Core, id: &ConversationId) {
    ConversationList::of(core).stop(id);
    tell_archived(core, id, true);
}

/// Restores the conversation `id`, with the project of the directory it works
/// in, which its devices hold again.
async fn restore(core: &Core, id: &ConversationId) -> Result<(), ListRefusal> {
    let list = ConversationList::of(core);
    let _turn = list.archives.acquire().await;
    match list.store.archived(id.clone()).await? {
        None => return Err(ChangeRefusal::NotFound.into()),
        Some(false) => return Ok(()),
        Some(true) => {}
    }
    if list.store.restore_conversation(id.clone()).await? == Some(true) {
        projects_marked(core);
    }
    core.mark(Part::Conversation(id.clone()));
    core.mark(Part::ConversationOrder);
    tell_archived(core, id, false);
    if let Err(error) = core.transition(id, RecordChange::Released(false).into()).await {
        // Restored all the same: its devices hold it again with its next work.
        tracing::warn!(event = "conversation_restore.not_held", conversation = %id, %error, "a restored conversation's devices do not hold it until its next work");
    }
    Ok(())
}

/// Tells the schedules plugin, in the background, that the conversation `id`
/// was archived, or restored for `archived` false.
fn tell_archived(core: &Core, id: &ConversationId, archived: bool) {
    use jush_conversation_list_protocol::{FromList, encode};
    use jush_plugin_schedules::{FromServer, PLUGIN};

    let told = FromServer::List(FromList::Archived { conversation: id.clone(), archived });
    let held = core.this();
    core.tasks().spawn_local(async move {
        if let Err(error) = held.plugins().starter_message(PLUGIN, encode(&told)).await {
            tracing::warn!(event = "conversation_archive.not_told", user = %held.user(), %error, "the schedules plugin did not hear of an archive");
        }
    });
}

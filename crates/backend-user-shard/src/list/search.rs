//! Finding a conversation by its title or by what was said in it.
//!
//! The titles are the list's, which are matched here; the messages are the
//! core's, whose search index finds them. No conversation's database is
//! opened and no device woken.

use std::cmp::Reverse;
use std::collections::HashMap;

use jush_backend_product_store::conversations::ListedRecord;
use jush_core::Core;
use jush_core_store::StorageError;
use jush_core_store::search::{FoundMessage, title_ranges};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, ProjectId, WorkspaceId};
use jush_web_api_protocol::search::{RESULTS_MAX, SearchMatch, SearchResult, SearchText};

use super::ConversationList;

/// An unscoped list includes archived conversations. A project list
/// covers either the active roots or the archived ones, never both.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ListScope<'a> {
    pub archived: bool,
    pub project: Option<&'a ProjectId>,
}

impl ListScope<'_> {
    fn sort(self, entries: &mut [Entry]) {
        if self.archived {
            entries.sort_by_cached_key(|entry| (Reverse(entry.row.archived_at), entry.row.id.clone()));
        } else {
            entries.sort_by_cached_key(|entry| (Reverse(entry.updated_at), entry.row.id.clone()));
        }
    }
}

/// A conversation of a scope: its row, and when it was last active.
pub(crate) struct Entry {
    pub(crate) row: ListedRecord,
    pub(crate) updated_at: Timestamp,
}

/// The user's conversations in `scope`, in its order.
pub(crate) async fn entries(core: &Core, scope: ListScope<'_>) -> Result<Vec<Entry>, StorageError> {
    let archived = (scope.archived || scope.project.is_some()).then_some(scope.archived);
    let rows = ConversationList::of(core).store().conversations(archived).await?;
    let active: HashMap<ConversationId, Timestamp> =
        core.store().conversations().await?.into_iter().map(|record| (record.id, record.updated_at)).collect();
    let mut entries: Vec<Entry> = rows
        .into_iter()
        .filter(|row| scope.project.is_none_or(|id| row.project.as_ref().is_some_and(|p| &p.id == id)))
        .filter_map(|row| {
            let updated_at = *active.get(&row.id)?;
            Some(Entry { row, updated_at })
        })
        .collect();
    scope.sort(&mut entries);
    Ok(entries)
}

/// A conversation a query found.
struct Found {
    entry: Entry,
    /// Where the query's words are in the title; empty when the title does
    /// not hold every one.
    title: Vec<[u32; 2]>,
    /// The newest message that holds every word.
    message: Option<FoundMessage>,
}

/// Finds `query` in the user's conversations of `scope`, and of `workspace`
/// if given, at most [`RESULTS_MAX`]: those whose title holds every word
/// first, then the rest, each in the scope's order.
async fn find(
    core: &Core,
    query: &SearchText,
    workspace: Option<&WorkspaceId>,
    scope: ListScope<'_>,
) -> Result<Vec<Found>, StorageError> {
    let words = query.words();
    let mut titled = Vec::new();
    let mut others = Vec::new();
    for entry in entries(core, scope).await? {
        if workspace.is_some_and(|workspace| entry.row.workspace != *workspace) {
            continue;
        }
        let title = entry.row.title.as_deref().unwrap_or_default();
        let holds = words.iter().all(|word| !title_ranges(title, std::slice::from_ref(word)).is_empty());
        let title = if holds { title_ranges(title, &words) } else { Vec::new() };
        let found = Found { entry, title, message: None };
        if holds { titled.push(found) } else { others.push(found) }
    }
    let titles = titled.len();
    titled.extend(others);
    let ranked = titled.iter().map(|found| found.entry.row.id.clone()).collect();
    let mut messages: HashMap<ConversationId, FoundMessage> = core
        .store()
        .search()
        .find(words, ranked, RESULTS_MAX)
        .await?
        .into_iter()
        .map(|found| (found.conversation, found.message))
        .collect();
    Ok(titled
        .into_iter()
        .enumerate()
        .filter_map(|(at, mut found)| {
            found.message = messages.remove(&found.entry.row.id);
            (at < titles || found.message.is_some()).then_some(found)
        })
        .take(RESULTS_MAX)
        .collect())
}

/// The app's search results, at most [`RESULTS_MAX`], in list order.
pub(crate) async fn found_entries(core: &Core, query: &SearchText, scope: ListScope<'_>) -> Result<Vec<Entry>, StorageError> {
    let mut entries: Vec<_> = find(core, query, None, scope).await?.into_iter().map(|found| found.entry).collect();
    // The CLI keeps last-change order, not the app's title matches first.
    scope.sort(&mut entries);
    Ok(entries)
}

/// What the app's Search answers to `query`, in the user's workspace
/// `workspace` if given.
pub async fn search(core: &Core, query: &SearchText, workspace: Option<&WorkspaceId>) -> Result<Vec<SearchResult>, StorageError> {
    let found = find(core, query, workspace, ListScope::default()).await?;
    Ok(found
        .into_iter()
        .map(|Found { entry: Entry { row, updated_at }, title, message }| SearchResult {
            title_ranges: title,
            archived: row.archived(),
            conversation_id: row.id,
            title: row.title,
            last_active_at: updated_at,
            r#match: message.map(|message| SearchMatch {
                block_id: message.block,
                text: message.line,
                ranges: message.ranges,
            }),
        })
        .collect())
}

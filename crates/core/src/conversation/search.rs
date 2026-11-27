//! Finding a conversation (`crates/core-store/src/search.rs`).
//!
//! The module holds the user's indexer, which keeps the user's search index in
//! step with the conversations, and the search the edge answers from that index
//! alone.
//!
//! # Saves
//!
//! The indexer follows each save of a root's checkpoint by what it changed. The
//! save hands over:
//!
//! - the version it follows and the one it makes;
//! - the searchable text of the blocks it wrote and where it cut the rest.
//!
//! The indexer applies the saves of each conversation in turn, without reading
//! the conversation, each only on top of the version it follows.
//!
//! # Marks
//!
//! Everything else that changes a conversation's summary, among them a title
//! change and a deletion, marks the conversation on the indexer's watch. A
//! marked conversation is looked at once, and a mark within the interval after
//! that waits for its end.
//!
//! A mark reads the conversation's record and what the index holds of it, and
//! replaces the title's row when the title differs.
//!
//! # Whole reads
//!
//! A conversation is read whole only when the index does not hold it:
//!
//! - a mark finds it missing;
//! - a save finds it at another version than the one the save follows;
//! - the start finds it at another version;
//! - the index is reset.
//!
//! A whole read that fails leaves the index behind, so the next save or start
//! reads the conversation whole again.

use jush_core_store::store::CoreStore;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use jush_core_store::StorageError;
use jush_core_store::conversation_index::ConversationRecord;
use jush_core_store::search::{AllPlace, AllQuery, Found, HistoryQuery, IndexedConversation, SearchKind, TranscriptChange, match_line, title_ranges};
use jush_core_store::tree;
use jush_core_device_access::root_of;
use jush_web_api_protocol::ids::WorkspaceId;
use jush_core_sync::{Part, Registration};
use jush_shared_gates::KeyedSerialGate;
use jush_shared_types::{NodeId, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use jush_web_api_protocol::search::{
    HistoryHit, HistoryHits, MessageAuthor, MessageResult, MessageResults, RESULTS_MAX, SearchMatch,
    SearchResult, SearchText,
};
use tokio::sync::broadcast::error::RecvError;

use crate::services::CoreServices;
use crate::Core;

/// The user's indexer: the watch of the user's changes, one indexing at a
/// time per conversation, the conversations marked since their last look
/// began, the saves waiting to be applied, and where the catching up of
/// every conversation stands.
pub(crate) struct SearchIndexer {
    watch: Registration,
    turns: KeyedSerialGate<ConversationId>,
    /// Each conversation being looked at or waiting out its interval, with
    /// whether it was marked again meanwhile.
    marked: RefCell<HashMap<ConversationId, Rc<Cell<bool>>>>,
    /// Each conversation whose saves are being applied, with those not yet
    /// applied, oldest first.
    saves: RefCell<HashMap<ConversationId, VecDeque<TranscriptChange>>>,
    catching_up: Cell<CatchUp>,
}

/// Where the catching up of every conversation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatchUp {
    Idle,
    Running,
    /// Running, and asked for again, as a reset during it does.
    Again,
}

impl SearchIndexer {
    pub(crate) fn new(services: &CoreServices, user: &UserId) -> Self {
        Self {
            watch: services.sync.watch(user),
            turns: KeyedSerialGate::new(),
            marked: RefCell::default(),
            saves: RefCell::default(),
            catching_up: Cell::new(CatchUp::Idle),
        }
    }
}

impl Core {
    /// Looks at each conversation the user's changes mark, until the core
    /// closes.
    pub(crate) async fn follow_for_search(self: Rc<Self>) {
        loop {
            tokio::select! {
                () = self.search_indexer().watch.marked() => {}
                () = self.closed() => return,
            }
            for part in self.search_indexer().watch.take().parts {
                if let Part::Conversation(id) = part {
                    self.mark_for_search(id);
                }
            }
        }
    }

    /// Applies what a save of one of the conversation's agents changed, after the
    /// saves before it, or reads the conversation whole when the index does
    /// not hold the version the change follows.
    pub(crate) fn follow_save(&self, id: ConversationId, change: TranscriptChange) {
        let indexer = self.search_indexer();
        if let Some(waiting) = indexer.saves.borrow_mut().get_mut(&id) {
            waiting.push_back(change);
            return;
        }
        indexer.saves.borrow_mut().insert(id.clone(), VecDeque::from([change]));
        let core = self.this();
        self.tasks().spawn_local(async move {
            loop {
                let _turn = core.search_indexer().turns.acquire(id.clone()).await;
                let next = {
                    let mut saves = core.search_indexer().saves.borrow_mut();
                    let next = saves.get_mut(&id).and_then(VecDeque::pop_front);
                    if next.is_none() {
                        saves.remove(&id);
                    }
                    next
                };
                let Some(change) = next else {
                    return;
                };
                let applied = core.store().search().apply(&id, change).await;
                match applied {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => tracing::warn!(
                        event = "search_index.save_failed",
                        conversation = %id,
                        fallback = "read_whole",
                        error = &error as &dyn std::error::Error,
                        "a save was not indexed for search"
                    ),
                }
                // The index lacks the conversation, or a change before this one:
                // it is read whole, unless it is at the conversation's version
                // already, which holds the saves waiting so far.
                //
                // A failed read leaves the index behind the conversation, so the
                // next save, or the next start, reads it whole again.
                let caught_up = match core.store().conversation(id.clone()).await {
                    Ok(record) => core.catch_up(&id, record, true).await,
                    Err(error) => Err(error),
                };
                report_catch_up(&id, caught_up);
            }
        });
    }

    /// Looks at the conversation now, unless a look at it began within the
    /// interval: then once the interval has passed.
    fn mark_for_search(&self, id: ConversationId) {
        let indexer = self.search_indexer();
        if let Some(again) = indexer.marked.borrow().get(&id) {
            again.set(true);
            return;
        }
        let again = Rc::new(Cell::new(false));
        indexer.marked.borrow_mut().insert(id.clone(), again.clone());
        let core = self.this();
        let interval = self.services().conversation_tuning.search_interval;
        self.tasks().spawn_local(async move {
            loop {
                let record = core.store().conversation(id.clone()).await;
                let indexed = match record {
                    Ok(record) => {
                        let _turn = core.search_indexer().turns.acquire(id.clone()).await;
                        core.catch_up(&id, record, false).await
                    }
                    Err(error) => Err(error),
                };
                report_catch_up(&id, indexed);
                tokio::select! {
                    () = tokio::time::sleep(interval) => {}
                    () = core.closed() => break,
                }
                if !again.replace(false) {
                    break;
                }
            }
            core.search_indexer().marked.borrow_mut().remove(&id);
        });
    }

    /// Brings the index's rows of the conversation `id` in step with `record`, its
    /// record now, in the conversation's indexing turn, which the caller holds.
    ///
    /// - The rows are removed when the conversation is gone or not the user's.
    /// - The conversation is read whole when the index does not hold it, or, with
    ///   `versions`, holds any agent's transcript at another saved version than it
    ///   has.
    /// - Otherwise its title's row is replaced when the title differs.
    async fn catch_up(
        &self,
        id: &ConversationId,
        record: Option<ConversationRecord>,
        versions: bool,
    ) -> Result<(), StorageError> {
        let Some(record) = record else {
            return self.store().search().remove_conversation(id).await;
        };
        // The placeholder holds no words, which no query finds.
        let title = record.title.unwrap_or_default();
        let indexed = self.store().search().indexed(&record.id).await?;
        let whole = match &indexed {
            None => true,
            Some(_) if !versions => false,
            Some(indexed) => {
                let versions = self.store().databases()
                    .read(&record.id, tree::search_versions)
                    .await?
                    .unwrap_or_default();
                indexed.versions != versions
            }
        };
        if !whole {
            if indexed.is_some_and(|indexed| indexed.title != title) {
                self.store().search().retitle(&record.id, title).await?;
            }
            return Ok(());
        }
        // The saves waiting so far committed before the read below, which
        // holds them; one that commits later is applied after it.
        if let Some(waiting) = self.search_indexer().saves.borrow_mut().get_mut(&record.id) {
            waiting.clear();
        }
        let agents = self.store().databases()
            .read(&record.id, tree::search_texts)
            .await?
            .unwrap_or_default();
        let conversation = IndexedConversation { title, agents };
        self.store().search().index(&record.id, conversation).await
    }

    /// Brings every conversation of the user's in step, in the background, at
    /// start and after the index is reset.
    ///
    /// It covers each of the user's conversations, the most recently active first,
    /// and then the rows of any conversation that is gone. An index built again is
    /// empty, so this fills it. Asked for while it runs, it runs once more after.
    pub async fn catch_up_everything(self: Rc<Self>) {
        let indexer = self.search_indexer();
        if indexer.catching_up.get() != CatchUp::Idle {
            indexer.catching_up.set(CatchUp::Again);
            return;
        }
        loop {
            indexer.catching_up.set(CatchUp::Running);
            if let Err(error) = self.index_everything().await {
                // The conversations not reached are indexed by their next
                // change, or at the next start.
                tracing::warn!(
                    event = "search_index.catch_up_failed",
                    user = %self.user(),
                    error = &error as &dyn std::error::Error,
                    "the search index was not brought in step"
                );
            }
            if indexer.catching_up.get() != CatchUp::Again || self.is_closing() {
                break;
            }
        }
        indexer.catching_up.set(CatchUp::Idle);
    }

    async fn index_everything(&self) -> Result<(), StorageError> {
        let mut records = self.store().conversations(None).await?;
        records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        // The index holds each conversation under its record's spelling.
        let present: HashSet<ConversationId> =
            records.iter().map(|record| record.id.clone()).collect();
        for record in records {
            if self.is_closing() {
                return Ok(());
            }
            let id = record.id.clone();
            let _turn = self.search_indexer().turns.acquire(id.clone()).await;
            let caught_up = self.catch_up(&id, Some(record), true).await;
            report_catch_up(&id, caught_up);
        }
        for id in self.store().search().conversations().await? {
            if !present.contains(&id) {
                let _turn = self.search_indexer().turns.acquire(id.clone()).await;
                let caught_up = self.catch_up(&id, None, true).await;
                report_catch_up(&id, caught_up);
            }
        }
        Ok(())
    }
}

/// Logs a conversation the catching up of every conversation could not
/// bring in step, which goes on with the others: the index stays behind it,
/// so its next save, or the next start, reads it whole again.
fn report_catch_up(id: &ConversationId, caught_up: Result<(), StorageError>) {
    if let Err(error) = caught_up {
        tracing::warn!(
            event = "search_index.conversation_failed",
            conversation = %id,
            error = &error as &dyn std::error::Error,
            "a conversation was not indexed for search"
        );
    }
}


impl Core {
    /// Indexes every conversation again as at start each time the user's
    /// search index is reset, until the core closes. A follower that fell
    /// behind and missed some resets does it once.
    pub(crate) async fn follow_search_resets(self: Rc<Self>) {
        let mut resets = self.store().search().resets();
        loop {
            tokio::select! {
                () = self.closed() => return,
                reset = resets.recv() => match reset {
                    Ok(()) | Err(RecvError::Lagged(_)) => self.clone().catch_up_everything().await,
                    Err(RecvError::Closed) => return,
                },
            }
        }
    }
}

/// Which conversations a listing or search covers, and how they order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListScope {
    /// Active and archived conversations, newest change first.
    All,
    /// Archived conversations alone, last archived first.
    Archived,
}

impl ListScope {
    pub(crate) async fn load(self, store: &CoreStore) -> Result<Vec<ConversationRecord>, StorageError> {
        let archived = match self {
            Self::All => None,
            Self::Archived => Some(true),
        };
        store.conversations(archived).await
    }

    pub(crate) fn sort(self, records: &mut [ConversationRecord]) {
        match self {
            Self::All => records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id))),
            Self::Archived => records.sort_by(|a, b| b.archived_at.cmp(&a.archived_at).then_with(|| a.id.cmp(&b.id))),
        }
    }
}

/// Runs `query` over the user's conversations in `scope` (and `workspace`, if
/// given) from the search index alone, keeping at most `RESULTS_MAX` matches:
/// title matches first, then the rest, each ordered by `scope`.
async fn find_records(
    store: &CoreStore,
    query: &SearchText,
    workspace: Option<&WorkspaceId>,
    scope: ListScope,
) -> Result<Vec<(ConversationRecord, Found)>, StorageError> {
    let words = query.words();
    // The index holds each conversation under its record's spelling.
    let mut records = scope.load(store).await?;
    records.retain(|record| workspace.is_none_or(|workspace| record.workspace == *workspace));
    scope.sort(&mut records);
    let ranked = records.iter().map(|record| record.id.clone()).collect();
    let mut by_id: HashMap<ConversationId, ConversationRecord> =
        records.into_iter().map(|record| (record.id.clone(), record)).collect();
    let found = store.search().find(words, ranked, RESULTS_MAX).await?;
    Ok(found
        .into_iter()
        .filter_map(|found| by_id.remove(&found.conversation).map(|record| (record, found)))
        .collect())
}

/// Answers `query` for `user` from the user's index alone: no conversation's
/// database is opened and no device woken.
///
/// The conversations' records give their current titles, archive state and
/// activity, and their order: title matches first, then the rest, each kind most
/// recently active first. A conversation whose record is gone is left out.
pub async fn search(
    store: &CoreStore,
    query: &SearchText,
    workspace: Option<&WorkspaceId>,
) -> Result<Vec<SearchResult>, StorageError> {
    let words = query.words();
    let found = find_records(store, query, workspace, ListScope::All).await?;
    Ok(found
        .into_iter()
        .map(|(record, found)| {
            let r#match = found.message.map(|message| SearchMatch {
                block_id: message.block,
                text: message.line,
                ranges: message.ranges,
            });
            let title_ranges = if found.title {
                title_ranges(record.title.as_deref().unwrap_or_default(), &words)
            } else {
                Vec::new()
            };
            let archived = record.archived();
            SearchResult {
                conversation_id: record.id,
                title_ranges,
                title: record.title,
                archived,
                last_active_at: record.updated_at,
                r#match,
            }
        })
        .collect())
}

/// The records of the user's conversations in `scope` that match `query`, at most
/// `RESULTS_MAX`, from the search index alone.
pub(crate) async fn search_records(
    store: &CoreStore,
    query: &SearchText,
    scope: ListScope,
) -> Result<Vec<ConversationRecord>, StorageError> {
    let found = find_records(store, query, None, scope).await?;
    Ok(found.into_iter().map(|(record, _)| record).collect())
}

/// A page of the texts of every conversation's agents that `query` finds,
/// its subagents' and its archived conversations' included, newest first,
/// each cut to its line around the first match as [`search`] cuts it.
///
/// It reads the index, the records of the page's conversations, and the
/// databases of those whose subagents it names, once each, for their nodes:
/// a main agent's node is its conversation's id. A text whose conversation
/// has no record, as one being deleted, is left out, and so is a subagent's
/// whose node is gone or whose database cannot be read, which is logged;
/// the page's `next` still stands after them.
pub async fn search_history(store: &CoreStore, query: AllQuery) -> Result<HistoryHits, StorageError> {
    let limit = query.limit;
    let words = query.words.clone();
    let given = query.after.as_ref().map(cursor_of).unwrap_or_default();
    // One past the page tells that more wait after it.
    let mut found = store.search().find_all(AllQuery { limit: limit + 1, ..query }).await?;
    let more = found.len() > limit;
    found.truncate(limit);
    let next = found.last().map_or(given, |last| cursor_of(&last.place));
    // Each conversation of the page, with the numbers of its subagents.
    let mut conversations: HashMap<ConversationId, BTreeSet<u64>> = HashMap::new();
    for each in &found {
        conversations.entry(each.place.conversation.clone()).or_default().extend((each.place.agent > 0).then_some(each.place.agent));
    }
    let mut nodes: HashMap<(ConversationId, u64), NodeId> = HashMap::new();
    for (conversation, numbers) in conversations {
        if store.conversation(conversation.clone()).await?.is_none() {
            continue;
        }
        nodes.insert((conversation.clone(), 0), root_of(&conversation));
        if numbers.is_empty() {
            continue;
        }
        let named = store
            .databases()
            .read(&conversation, move |connection| {
                numbers
                    .into_iter()
                    .map(|number| Ok(tree::node_numbered(connection, number)?.map(|node| (number, node))))
                    .collect::<Result<Vec<_>, StorageError>>()
            })
            .await;
        match named {
            Ok(named) => nodes.extend(
                named.unwrap_or_default().into_iter().flatten().map(|(number, node)| ((conversation.clone(), number), node)),
            ),
            Err(error) => {
                tracing::warn!(event = "history_search.nodes_unread", %conversation, %error, "the hits of a conversation's subagents were left out");
            }
        }
    }
    let hits = found
        .into_iter()
        .filter_map(|found| {
            let node = nodes.get(&(found.place.conversation.clone(), found.place.agent))?.clone();
            let (text, ranges) = match_line(&found.text, &words);
            Some(HistoryHit {
                conversation: found.place.conversation,
                agent: found.place.agent,
                node,
                block_id: found.block,
                kind: found.kind,
                time: found.place.time,
                text,
                ranges,
            })
        })
        .collect();
    Ok(HistoryHits { hits, next, more })
}

/// A history search's cursor at `place`: its time in milliseconds, its
/// agent's number, its block's index and its conversation, a dot between
/// two, which no conversation's id holds.
fn cursor_of(place: &AllPlace) -> String {
    format!("{}.{}.{}.{}", place.time.as_millisecond(), place.agent, place.position, place.conversation)
}

/// The place a history search's cursor stands at; none for a text no page
/// gave.
pub fn place_of(cursor: &str) -> Option<AllPlace> {
    let mut parts = cursor.splitn(4, '.');
    let time = Timestamp::from_millisecond(parts.next()?.parse().ok()?).ok()?;
    // The index keeps both as SQLite's integers.
    let agent: i64 = parts.next()?.parse().ok()?;
    let position: i64 = parts.next()?.parse().ok()?;
    let agent = u64::try_from(agent).ok()?;
    let position = usize::try_from(position).ok()?;
    let conversation = ConversationId::try_from(parts.next()?.to_owned()).ok()?;
    Some(AllPlace { time, conversation, agent, position })
}

/// The messages of `conversation`'s main agent, the user's and the agent's
/// answers, that hold every word of `query`, newest first, each cut to its
/// line around the first match as [`search`] cuts it.
pub async fn search_in(
    store: &CoreStore,
    conversation: &ConversationId,
    query: &SearchText,
) -> Result<MessageResults, StorageError> {
    let words = query.words();
    let mut found = store
        .search()
        .find_in(
            conversation,
            0,
            HistoryQuery {
                words: words.clone(),
                any: false,
                kinds: vec![SearchKind::Message, SearchKind::Answer],
                after: None,
                before: None,
                oldest: false,
                // One past the bound tells that there are more.
                limit: Some(RESULTS_MAX + 1),
            },
        )
        .await?;
    let limited = found.len() > RESULTS_MAX;
    found.truncate(RESULTS_MAX);
    let messages = found
        .into_iter()
        .map(|found| {
            let (text, ranges) = match_line(&found.text, &words);
            MessageResult {
                block_id: found.block,
                author: if found.kind == SearchKind::Message { MessageAuthor::User } else { MessageAuthor::Agent },
                time: found.time,
                text,
                ranges,
            }
        })
        .collect();
    Ok(MessageResults { messages, limited })
}

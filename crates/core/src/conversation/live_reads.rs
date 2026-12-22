//! A page of an agent's transcript, as the program's calls, the pages and the
//! plugins read it, and what else they read of a conversation's live tree.
//!
//! - A live node's latest page is read from its session's window, whole in
//!   memory, so it holds what no checkpoint has stored yet and is at the
//!   version of the patches that follow it. The store adds what the window
//!   does not keep: what each context source's newest block told the pages
//!   and the summary size of each compaction marker.
//! - Any other page is read from the store, at the version the store holds,
//!   and no read restores a tree or wakes a device.

use jush_agent_session::LiveTurn;
use jush_core_store::StorageError;
use jush_core_store::{tree::{self, Entry, PageQuery, PageRead, Terminal, Transcript}};
use jush_conversation_lane_protocol::{CacheChart, PAGE_BLOCKS, STORED_EPOCH, ShellStatus, Version, index_u32, light};
use jush_shared_types::{ContextFacts, NodeId, SessionPhase, TurnId};
use jush_web_api_protocol::conversations::{TranscriptPage, TranscriptQuery, TurnState};
use jush_web_api_protocol::ids::ConversationId;

use super::summary::outcome;
use super::{attachment_facts, failure_facts, named_blocks, replies, reply_block_facts};

use crate::Core;
use jush_core_device_access::root_of;

/// Why a page of a transcript was not read.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptRefusal {
    #[error("No such agent in this conversation")]
    NoNode,
    #[error("The transcript holds no such block")]
    NoBlock,
    #[error("an index outside the transcript")]
    Outside,
    #[error("The transcript changed since the page read it")]
    Changed,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("the cache chart: {0}")]
    CacheChart(#[from] jush_agent_store::StoreError),
}

impl Core {
    /// The page `query` asks of the transcript of the agent `node` of the
    /// conversation `id`, which the user has: the latest page of a node a live session runs from
    /// its window, any other from the store, in light form, with the failure
    /// facts of its error blocks and the attachments and reply blocks its
    /// replies name.
    pub async fn transcript(
        &self,
        id: &ConversationId,
        node: &NodeId,
        query: TranscriptQuery,
    ) -> Result<TranscriptPage, TranscriptRefusal> {
        let latest = query.latest.0;
        let count = match query.blocks.map(usize::try_from) {
            None => PAGE_BLOCKS,
            Some(Ok(count)) if (1..=PAGE_BLOCKS).contains(&count) => count,
            Some(_) => return Err(TranscriptRefusal::Invalid(format!("`blocks` takes 1 to {PAGE_BLOCKS}"))),
        };
        let live = if latest { self.live_transcript(id, node, count).await? } else { None };
        let source = if live.is_some() { "live" } else { "store" };
        let mut page = match live {
            Some(page) => page,
            None => {
                let mut page = self.stored_transcript(id, node, query).await?;
                // A closed child's shells that still stop are in no stored page.
                if latest {
                    page.commands = self.stopping_commands(id, node);
                    page.cache_chart = self.cache_chart(id, node).await?;
                }
                page
            }
        };
        let services = self.services();
        // Error blocks come whole, so their facts read as the stream's.
        page.failures = failure_facts(&services.vault, &services.provider_registry, &page.blocks).await;
        page.attachments = attachment_facts(self.store().databases(), id, replies(&page.blocks)).await?;
        let named = named_blocks(replies(&page.blocks));
        if !named.is_empty() {
            page.reply_blocks = reply_block_facts(self.plugins(), named).await;
        }
        tracing::info!(
            event = "transcript.read",
            conversation = %id,
            %node,
            latest,
            source,
            blocks = page.blocks.len(),
            revision = page.version.as_ref().map(|version| version.revision),
            "a page of a transcript was read"
        );
        Ok(page)
    }

    /// The page `query` asks of the agent `node`, as the store holds it, at an
    /// epoch no live session has, so a patch of a node that runs is never
    /// taken as its next.
    async fn stored_transcript(
        &self,
        id: &ConversationId,
        node: &NodeId,
        query: TranscriptQuery,
    ) -> Result<TranscriptPage, TranscriptRefusal> {
        let root = *node == root_of(id);
        let node = node.clone();
        let read = self
            .store()
            .databases()
            .read(id, move |connection| {
                let read = tree::read_page(connection, &Transcript::Agent(node.clone()), PageQuery::from(&query))?;
                let saved = tree::saved_versions(connection)?.nodes.get(&node).copied().unwrap_or(0);
                Ok(match read {
                    // The root is the conversation's from its start: before its
                    // first turn stored it, its transcript is empty.
                    PageRead::NoNode if root => Ok(None),
                    PageRead::NoNode => Err(TranscriptRefusal::NoNode),
                    PageRead::NoBlock => Err(TranscriptRefusal::NoBlock),
                    PageRead::Outside => Err(TranscriptRefusal::Outside),
                    PageRead::Changed => Err(TranscriptRefusal::Changed),
                    PageRead::Invalid(message) => Err(TranscriptRefusal::Invalid(message.to_owned())),
                    PageRead::Page { start, length, blocks, context_facts, summaries, versions } => {
                        let whole = blocks
                            .into_iter()
                            .map(|entry| match entry {
                                Entry::Block(block) => Ok(block),
                                Entry::StepsNotShared(_) => Err(StorageError::Corrupt {
                                    table: "blocks",
                                    column: "block",
                                    reason: "an agent's transcript holds a run of steps not shared".to_owned(),
                                }),
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        let mut blocks = light(&whole);
                        // The latest page's last block comes whole, as a live
                        // window's does, since the page holds the end of the
                        // transcript.
                        if query.latest.0
                            && let (Some(last), Some(slot)) = (whole.last(), blocks.last_mut())
                        {
                            *slot = last.clone();
                        }
                        Ok(Some(TranscriptPage {
                            start: index_u32(start),
                            length: index_u32(length),
                            blocks,
                            context_facts,
                            summaries,
                            versions,
                            ..empty_page(saved)
                        }))
                    }
                })
            })
            .await?;
        // A conversation without a database yet has an empty transcript.
        Ok(read.transpose()?.flatten().unwrap_or_else(|| empty_page(0)))
    }

    /// Where the turn `turn` of the conversation `id`'s agent `node`, the
    /// main agent for none, stands, by the id of the message that started
    /// or joined it: queued or running as the agent's session tells while it is live,
    /// and otherwise as the store holds it, the turn's end and answer
    /// included; none when the agent holds no turn of it.
    pub(crate) async fn agent_turn(
        &self,
        id: &ConversationId,
        node: Option<&NodeId>,
        turn: &TurnId,
    ) -> Result<Option<tree::TurnState>, StorageError> {
        let root = root_of(id);
        let node = node.cloned().unwrap_or(root.clone());
        let live = self.agent().tree(&root).and_then(|tree| tree.node(&node));
        match live.as_ref().and_then(|live| live.session().live_turn(turn)) {
            Some(LiveTurn::Queued) => return Ok(Some(tree::TurnState::Queued)),
            Some(LiveTurn::Running) => return Ok(Some(tree::TurnState::Running)),
            None => {}
        }
        let held = live.is_some();
        let running = live.as_ref().and_then(|live| live.session().unfinished_turn());
        let turn = turn.clone();
        let stored = self.store().databases()
            .read(id, move |connection| tree::turn(connection, &node, &turn, held, running.as_ref()))
            .await?
            .flatten();
        // A checkpoint may be older than the session's phase.
        Ok(match (stored, live) {
            (Some(tree::TurnState::Queued | tree::TurnState::Running), Some(live)) => Some(match live.session().phase() {
                SessionPhase::Idle => tree::TurnState::Queued,
                _ => tree::TurnState::Running,
            }),
            (stored, _) => stored,
        })
    }

    /// [`Core::agent_turn`] of the main agent as
    /// `GET /conversations/{id}/turns/{turnId}` answers it.
    pub async fn turn_state(&self, id: &ConversationId, turn: &TurnId) -> Result<Option<TurnState>, StorageError> {
        Ok(self.agent_turn(id, None, turn).await?.map(|found| match found {
            tree::TurnState::Queued => TurnState::Queued,
            tree::TurnState::Running => TurnState::Running,
            tree::TurnState::Ended { end, .. } => TurnState::Ended {
                outcome: outcome(Terminal::of(&end)),
                end: end.id().clone(),
            },
        }))
    }

    /// The latest `count` blocks, a page at most, of the live node `node` of
    /// the conversation `id`, read from its window now, with the transcript's version and the view of each
    /// live command of the node and its cache chart, without the failure facts
    /// and attachments; none when the node is not live.
    async fn live_transcript(
        &self,
        id: &ConversationId,
        node: &NodeId,
        count: usize,
    ) -> Result<Option<TranscriptPage>, StorageError> {
        let Some(tree) = self.agent().tree(&root_of(id)) else {
            return Ok(None);
        };
        // Read at once, nothing awaited, so the patches that follow begin at
        // the version it names.
        let Some((page, commands, request_output)) = tree.latest_page(node, count) else {
            return Ok(None);
        };
        let cache_chart = tree.cache_chart(node);
        let transcript = Transcript::Agent(node.clone());
        let blocks = page.blocks.clone();
        let (context_facts, summaries) = self.store().databases()
            .read(id, move |connection| tree::read_context(connection, &transcript, &blocks))
            .await?
            .unwrap_or_default();
        Ok(Some(TranscriptPage {
            start: index_u32(page.start),
            length: index_u32(page.length),
            blocks: page.blocks,
            failures: None,
            context_facts,
            summaries,
            versions: page.versions,
            attachments: Vec::new(),
            reply_blocks: Vec::new(),
            version: Some(page.version),
            commands,
            request_output,
            cache_chart,
        }))
    }

    /// The view of each command a closed subagent's shells hold while they
    /// stop, for the page of a node that is not live.
    fn stopping_commands(&self, id: &ConversationId, node: &NodeId) -> Vec<ShellStatus> {
        self.agent()
            .tree(&root_of(id))
            .map(|tree| tree.stopping_commands(node))
            .unwrap_or_default()
    }

    /// The cache chart of the node `node` of the conversation `id`; none for a
    /// node that has none.
    async fn cache_chart(&self, id: &ConversationId, node: &NodeId) -> Result<Option<CacheChart>, jush_agent_store::StoreError> {
        self.agent().cache_chart(&root_of(id), node).await
    }
}

/// A page of the store without blocks, at the version `saved`.
///
/// What the store holds changes with every save of the node, and its version
/// with it, so a page follows what it read only while the store still holds
/// it.
fn empty_page(saved: u64) -> TranscriptPage {
    TranscriptPage {
        start: 0,
        length: 0,
        blocks: Vec::new(),
        failures: None,
        context_facts: ContextFacts::new(),
        summaries: Vec::new(),
        versions: Vec::new(),
        attachments: Vec::new(),
        reply_blocks: Vec::new(),
        version: Some(Version { epoch: STORED_EPOCH.to_owned(), revision: saved }),
        commands: Vec::new(),
        request_output: None,
        cache_chart: None,
    }
}

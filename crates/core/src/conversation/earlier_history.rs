//! A conversation created with the history its agent had before, such as
//! in another system: the main agent's blocks, in Jush's own transcript
//! form, oldest first. The conversation is an ordinary one once created.
//!
//! # Steps
//!
//! 1. One creation at a time per id in the process, a Fork's included
//!    ([`Core::creations`]). An id with a record answers as it is,
//!    its history untouched.
//! 2. The request is checked as a creation checks it, and its target is
//!    resolved.
//! 3. The id is reserved in the control store
//!    (`crates/core-store/src/history_creations.rs`): no other creation
//!    takes it meanwhile, a plain one, a Fork or another process's alike,
//!    and a collection of the owner's blobs keeps what the history names.
//!    A database an earlier attempt left is removed.
//! 4. The blocks arrive in batches. Each block is checked ([`Taken`]) and
//!    placed in its request and its run, each blob a batch names is found in
//!    the owner's namespace, and the batch is saved: the first as the root's
//!    first checkpoint, idle, as a Fork's seed is, each after it appended
//!    to that checkpoint. A batch is held only until it is saved, so a
//!    history takes the memory of its largest batch and a few dozen bytes
//!    a block.
//! 5. The files its messages carry become the conversation's attachments
//!    under their numbers, and its sequences go on past the largest number
//!    the history names, as a Fork's go on from its source's.
//! 6. The record publishes the conversation, in the transaction that ends
//!    the reservation.
//!
//! Nothing shows the conversation before step 6: a refusal or a failure
//! removes the database and the reservation, and a start removes those a
//! crash left ([`discard_history_creations`]).
//!
//! # What the history is not
//!
//! The history ran elsewhere: it adds nothing to the usage ledger, the
//! command history or the conversation's running commands, and no subagent
//! is made of it. The model reads it from its last compaction boundary or
//! clear on, as it reads its own, and a call of a tool the conversation does
//! not give it, as text (`crates/agent-transcript/src/replay.rs`).

use std::collections::{BTreeMap, HashSet};

use jush_agent_session::ForkSeed;
use jush_agent_store::changes::Placing;
use jush_agent_store::media::block_blobs;
use jush_agent_store::{Checkpoint, CheckpointState};
use jush_core_device_access::root_of;
use jush_core_device_access::transition::ChangeRefusal;
use jush_core_store::conversation_attachments::{AttachmentNumber, AttachmentRow, StoredAttachment};
use jush_core_store::conversation_index::{ConversationStart, Creation};
use jush_core_store::history_creations::Reservation;
use jush_core_store::shares::block_attachments;
use jush_core_store::store::CoreStore;
use jush_core_store::{StorageError, conversation_attachments, sequences};
use jush_shared_types::{
    Attachment, BlobRef, Block, MAX_SAFE_INTEGER, ModelSelection, OpaqueStatus, PictureCopy, Sequence,
    ShellViewStatus, ToolCallStatus, ToolView, UserContentBlock,
};
use jush_web_api_protocol::conversations::CreateConversation;
use jush_web_api_protocol::ids::{ConversationId, UserId};

use super::creation::ToldPlugins;
use crate::Core;

/// The blocks of a history as they arrive, oldest first, in batches, then
/// its end: or why one of its blocks is no block, by its place in the
/// history from 1. A history whose sender went away before its end was
/// not all given, and creates nothing.
pub type HistoryBatches = tokio::sync::mpsc::Receiver<Result<HistoryPart, String>>;

/// A part of a history as it arrives.
pub enum HistoryPart {
    /// The next blocks, oldest first.
    Blocks(Vec<Block>),
    /// The history ended: every block came.
    Ended,
}

impl Core {
    /// Creates the user's conversation `request.id` as the request says,
    /// with the history `batches` brings, without its first message, which
    /// the caller admits.
    pub(super) async fn create_with_history(
        &self,
        request: CreateConversation,
        mut batches: HistoryBatches,
    ) -> Result<Creation, ChangeRefusal> {
        let id = request.id.clone();
        let _turn = self
            .creations()
            .acquire(id.as_str().to_ascii_lowercase())
            .await;
        let store = self.store();
        if let Some(record) = store.conversation(id.clone()).await? {
            return Ok(Creation::Existing(record));
        }
        let (start, told) = self.resolved_start(request).await?;
        match store.reserve_history_creation(id.clone(), start.workspace.clone()).await? {
            Reservation::Reserved => {}
            Reservation::Existing(record) => return Ok(Creation::Existing(record)),
            Reservation::Unavailable => return Ok(Creation::Unavailable),
            Reservation::WorkspaceNotFound => return Err(ChangeRefusal::WorkspaceNotFound),
        }
        let created = match store.databases().remove(&id).await {
            Ok(()) => match self.write_history(&id, start.model.clone(), &mut batches).await {
                Ok(()) => self.publish_history(id.clone(), start, told).await,
                Err(refusal) => Err(refusal),
            },
            Err(error) => Err(error.into()),
        };
        if !matches!(created, Ok(Creation::Created(_))) {
            self.discard_history_creation(&id).await;
        }
        created
    }

    /// Publishes the conversation `id` with `start`, step 6.
    async fn publish_history(
        &self,
        id: ConversationId,
        start: ConversationStart,
        told: ToldPlugins,
    ) -> Result<Creation, ChangeRefusal> {
        let published = self.store().publish_history_creation(id, start).await?;
        self.announce_creation(published, told).await
    }

    /// Removes what the creation of `id` with a history stored, its database
    /// and its reservation, once it stopped; a failure is logged, so the
    /// creation answers why it stopped, and the next start removes them.
    async fn discard_history_creation(&self, id: &ConversationId) {
        let store = self.store();
        let removed = match store.databases().remove(id).await {
            Ok(()) => store.release_history_creation(id.clone()).await,
            Err(error) => Err(error),
        };
        if let Err(error) = removed {
            tracing::warn!(event = "conversation_history.discard_failed", conversation = %id, %error, "a creation with a history that stopped left its database or its reservation, which the next start removes");
        }
    }

    /// Writes the history `batches` brings into the conversation `id`'s
    /// database, steps 4 and 5; the root starts with `model`, or with
    /// none, with its last block's.
    async fn write_history(
        &self,
        id: &ConversationId,
        model: Option<ModelSelection>,
        batches: &mut HistoryBatches,
    ) -> Result<(), ChangeRefusal> {
        let root = root_of(id);
        let blobs = self.services().blobs.for_user(self.user());
        let mut taken = Taken::default();
        let mut count = 0;
        loop {
            let part = batches.recv().await.ok_or_else(|| {
                ChangeRefusal::History("The history broke off before its end".into())
            })?;
            let mut batch = match part.map_err(ChangeRefusal::History)? {
                HistoryPart::Blocks(batch) => batch,
                HistoryPart::Ended => break,
            };
            let mut found = Vec::new();
            for block in &mut batch {
                found.extend(taken.take(block)?);
            }
            for (position, blob) in found {
                let held = blobs.opening(&blob).await.map_err(|error| {
                    StorageError::Io(std::io::Error::other(error.to_string()))
                })?;
                if held.is_none() {
                    return Err(ChangeRefusal::History(format!(
                        "Block {position} of the history: it names the blob {}, whose bytes the core does not hold: upload them first",
                        blob.as_str()
                    )));
                }
            }
            let Some(newest) = batch.last() else {
                continue;
            };
            let state = CheckpointState::idle(model.clone().unwrap_or_else(|| newest.model().clone()));
            let size = batch.len();
            let saved = if count == 0 {
                let seed = ForkSeed {
                    prefix: None,
                    checkpoint: Checkpoint {
                        state,
                        start: 0,
                        transcript: batch,
                        versions: BTreeMap::new(),
                    },
                };
                self.agent().initialize_root(&root, seed).await
            } else {
                self.agent().extend_root(&root, count, batch, state).await
            };
            saved.map_err(|error| StorageError::Io(std::io::Error::other(error.to_string())))?;
            count += size;
        }
        if count == 0 {
            return Ok(());
        }
        let Taken { attachments, numbers, .. } = taken;
        let rows: Vec<StoredAttachment> = attachments
            .into_iter()
            .map(|(number, attachment)| StoredAttachment {
                row: AttachmentRow {
                    number,
                    name: attachment.name,
                    media_type: attachment.media_type,
                    size: attachment.size_bytes,
                    pixels: None,
                    blob: attachment.sha256,
                    source: None,
                },
                node: None,
            })
            .collect();
        let next: Vec<(Sequence, u64)> = numbers
            .into_iter()
            .map(|(sequence, largest)| (sequence, largest + 1))
            .collect();
        self.store()
            .databases()
            .db(id)
            .call(move |connection| {
                let transaction = connection.transaction()?;
                conversation_attachments::insert(&transaction, &rows)?;
                sequences::continue_from(&transaction, &next)?;
                transaction.commit()?;
                Ok(())
            })
            .await?;
        Ok(())
    }
}

/// Discards the creations with a history a crash cut short, their
/// databases and their reservations: none is under way before the cores
/// serve (`crates/core/src/start_passes.rs`).
pub async fn discard_history_creations(cores: &[(UserId, CoreStore)]) -> Result<(), StorageError> {
    for (_, store) in cores {
        for id in store.history_creations().await? {
            store.databases().remove(&id).await?;
            store.release_history_creation(id).await?;
        }
    }
    Ok(())
}

/// What the blocks of a history taken so far hold: each block is checked,
/// and placed, as it comes.
#[derive(Default)]
struct Taken {
    /// How many blocks came.
    count: usize,
    ids: HashSet<jush_shared_types::BlockId>,
    placing: Placing,
    /// The blobs found in the owner's namespace or waiting to be.
    blobs: HashSet<BlobRef>,
    /// The files its messages carry, by number.
    attachments: BTreeMap<AttachmentNumber, Attachment>,
    /// The largest number it names of each sequence.
    numbers: BTreeMap<Sequence, u64>,
}

impl Taken {
    /// Checks `block`, the next one, and places it; answers the blobs it
    /// names that no block before it named, which the caller finds, with
    /// its place in the history.
    fn take(&mut self, block: &mut Block) -> Result<Vec<(usize, BlobRef)>, ChangeRefusal> {
        self.count += 1;
        let position = self.count;
        let refused = |why: String| ChangeRefusal::History(format!("Block {position} of the history: {why}"));
        if let Err(report) = garde::Validate::validate(&*block) {
            return Err(refused(report.to_string()));
        }
        if !block.entries().is_empty() {
            return Err(refused("it holds entries, Jush's own record of a vendor's session, which no client gives".into()));
        }
        if !self.ids.insert(block.id().clone()) {
            return Err(refused(format!("another block has the id {}", block.id())));
        }
        match &*block {
            Block::Thinking(thinking) if thinking.text_length.is_some() => {
                return Err(refused(
                    "its text was withheld, as a page's light form withholds it: read the block whole".into(),
                ));
            }
            Block::ToolCall(call)
                if call.status == ToolCallStatus::Executing
                    || matches!(&call.view, Some(ToolView::Shell(view)) if view.status == ShellViewStatus::Running) =>
            {
                return Err(refused(
                    "the call is still running, and its result would never come: end it, as an error".into(),
                ));
            }
            Block::Opaque(step) if step.status == OpaqueStatus::Running => {
                return Err(refused("the step is still running: end it, as failed".into()));
            }
            Block::Text(text)
                if text
                    .pictures
                    .iter()
                    .flatten()
                    .any(|picture| picture.copy == PictureCopy::Copying) =>
            {
                return Err(refused(
                    "a picture's copy is still being made, which the core would make again from the device: settle it, as failed".into(),
                ));
            }
            _ => {}
        }
        let content: Vec<&UserContentBlock> = match &*block {
            Block::User(user) => user
                .content
                .iter()
                .chain(user.comments.iter().flat_map(|comment| &comment.content))
                .collect(),
            Block::Steer(steer) => steer
                .content
                .iter()
                .chain(steer.comments.iter().flat_map(|comment| &comment.content))
                .collect(),
            _ => Vec::new(),
        };
        let mut named: Vec<BlobRef> = block_blobs(block).cloned().collect();
        for part in content {
            let UserContentBlock::Attachment(attachment) = part else {
                continue;
            };
            let number = attachment
                .id
                .parse::<AttachmentNumber>()
                .map_err(|error| refused(error.to_string()))?;
            match self.attachments.get(&number) {
                Some(earlier) if earlier != attachment => {
                    return Err(refused(format!("{number} names another file than an earlier block's {number}")));
                }
                Some(_) => {}
                None => {
                    self.attachments.insert(number, attachment.clone());
                    self.name(Sequence::Attachment, number.0).map_err(refused)?;
                }
            }
            named.push(attachment.sha256.clone());
        }
        let mut sender_below = true;
        match &*block {
            Block::ToolCall(call) => {
                if let Some(ToolView::Shell(view)) = &call.view {
                    self.name_command(view.command_id.as_str()).map_err(refused)?;
                }
            }
            Block::Wakeup(wakeup) => {
                for report in &wakeup.reports {
                    self.name_command(report.command_id.as_str()).map_err(refused)?;
                }
            }
            Block::AgentMessage(message) => {
                if let Some(sender) = &message.message.sender {
                    self.name(Sequence::Agent, sender.number).map_err(refused)?;
                }
                // The root's sender below it is its own subagent, which no
                // other conversation's agent is.
                sender_below = message
                    .message
                    .sender
                    .as_ref()
                    .is_some_and(|sender| sender.conversation.is_none());
            }
            Block::Text(text) => {
                for number in block_attachments(text) {
                    self.name(Sequence::Attachment, number.0).map_err(refused)?;
                }
            }
            _ => {}
        }
        self.placing.place(block, sender_below);
        Ok(named
            .into_iter()
            .filter(|blob| self.blobs.insert(blob.clone()))
            .map(|blob| (position, blob))
            .collect())
    }

    /// Notes that the history names the command `id`, a number when Jush
    /// gave it.
    fn name_command(&mut self, id: &str) -> Result<(), String> {
        match id.parse::<u64>() {
            Ok(number) => self.name(Sequence::Command, number),
            Err(_) => Ok(()),
        }
    }

    /// Notes that the history names `number` of `sequence`, which a page
    /// reads as a JavaScript number, so one past its safe integers is
    /// refused.
    fn name(&mut self, sequence: Sequence, number: u64) -> Result<(), String> {
        if number > MAX_SAFE_INTEGER {
            return Err(format!("it names {sequence} {number}, past {MAX_SAFE_INTEGER}"));
        }
        let largest = self.numbers.entry(sequence).or_default();
        *largest = (*largest).max(number);
        Ok(())
    }
}

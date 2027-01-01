//! Conversations as the web app lists and shows them: the sidebar entry of
//! each, and the metadata of one a page shows.
//!
//! An entry comes with its status, from the live tree or else from its last
//! checkpoint, and its output revision. Metadata comes with the directory its
//! work runs in, its root's latest ended turn, from that same checkpoint, the
//! cost of its rows of no agent, and each list its view shows whole under its
//! revision: its messages saved for later as the composer lists them, the
//! states plugins hold for its work's tabs, its attached devices, its
//! directory's workflows, its credential requests and the commands its
//! calls left running that ended. Each is read with an indexed query that
//! touches no transcript row. The work's tabs are the
//! entry's, so the page draws the work as soon as the conversation is listed.
//!
//! The store shares just the saved facts a list needs. A live tree, its
//! children, and a pending resume can all change without a checkpoint.

use jush_backend_database::{StorageError, choices};
use jush_backend_database::columns::decode;
use jush_backend_database::conversation_index::ConversationRecord;
use jush_backend_database::tree::{self, EndedTurn, ListFacts, SummaryFacts, Terminal};
use jush_shared_types::{ModelSelection, SessionPhase};
use jush_web_api_protocol::conversations::{
    ConversationMetadata, ConversationShares, ConversationStatus, ConversationSummary, EndedCommand, LastTurn, ModelSettings,
    TurnOutcome, UnreadEnd,
};
use jush_web_api_protocol::attached_devices::{AttachedDevice, ConversationDevices};
use jush_web_api_protocol::ids::{ConversationId, ProviderId};
use jush_web_api_protocol::conversations::UnansweredChoices;
use jush_web_api_protocol::work::Work;
use jush_web_api_protocol::shares::ConversationShare;
use futures_util::future::try_join_all;
use tokio_util::sync::CancellationToken;

use super::agents::EffectiveWorkflow;
use crate::shard::Shard;
use jush_backend_device_access::root_of;

impl Shard {
    /// The entries of the user's conversations that are archived, the last
    /// archived first, or that are not, in sidebar order.
    pub async fn conversation_summaries(
        &self,
        archived: bool,
    ) -> Result<Vec<ConversationSummary>, StorageError> {
        let control = &self.services().control;
        let (records, mut works) = futures_util::future::try_join(
            control.conversations(self.user().clone(), Some(archived)),
            control.works(self.user().clone(), archived),
        )
        .await?;
        try_join_all(records.into_iter().map(|record| {
            let work = readable(&record.id, works.remove(&record.id).unwrap_or_else(|| Ok(Work::empty())));
            self.summarize(record, work)
        }))
        .await
    }

    /// `record` as the sidebar lists it.
    ///
    /// The live tree is asked before the database is read: a tree does nothing by
    /// itself only once the save that ends its action has committed, so the
    /// facts read afterwards are at least that save's, and a status is never an idle
    /// tree's view of an older checkpoint.
    pub async fn conversation_summary(
        &self,
        record: ConversationRecord,
    ) -> Result<ConversationSummary, StorageError> {
        let work = readable(&record.id, self.services().control.work(record.id.clone()).await);
        self.summarize(record, work).await
    }

    /// Where the conversation `id` stands, as its sidebar row shows it, and
    /// what its summary reads of its database.
    async fn standing(&self, id: &ConversationId) -> (ConversationStatus, ListFacts) {
        let has_live_children = self.has_live_children(id).await;
        let live = match self.agent().tree(&root_of(id)) {
            Some(tree) => Some((
                LiveRun::of(
                    tree.is_running() || has_live_children,
                    tree.agents_work() || has_live_children,
                ),
                tree.root().session().phase(),
            )),
            None if has_live_children => Some((LiveRun::of(true, true), SessionPhase::Idle)),
            None => None,
        };
        let facts = readable_facts(id, self.services().conversations.list_facts(id).await);
        let resuming = self.restart_resumes().contains(id);
        (status(live, resuming, facts), facts)
    }

    /// Where the conversation `id` stands, as its sidebar row shows it.
    pub(crate) async fn conversation_status(&self, id: &ConversationId) -> ConversationStatus {
        self.standing(id).await.0
    }

    async fn summarize(&self, record: ConversationRecord, work: Work) -> Result<ConversationSummary, StorageError> {
        let (status, facts) = self.standing(&record.id).await;
        let resolved = self.device_shard().resolve_target(&record).await?;
        let archived = record.archived();
        let unread = if record.pool.is_some() {
            None
        } else {
            record
                .unread_now()
                .map(|unread| if unread.failed { UnreadEnd::Failed } else { UnreadEnd::Answered })
        };
        let revision = record.revision(facts.revision);
        Ok(ConversationSummary {
            lifetime: record.role.lifetime,
            role_revision: record.role.revision,
            unread,
            status,
            target: record.target.shown(&resolved),
            worktree: record.target.worktree().map(|worktree| worktree.name.clone()),
            id: record.id,
            workspace_id: record.workspace,
            title: record.title,
            archived,
            archived_at: record.archived_at,
            pinned: record.pinned,
            read_revision: record.read_revision,
            created_at: record.created_at,
            updated_at: record.updated_at,
            revision,
            credential_requests: record.credential_requests,
            unread_credential_requests: record.unread_credential_requests,
            scheduled: record.scheduled,
            work,
            pool: record.pool,
        })
    }

    /// The conversation `id`'s shares, its own and its answers', as the share
    /// dialog lists them.
    pub async fn conversation_shares(&self, id: &ConversationId) -> Result<ConversationShares, StorageError> {
        let shares = self
            .services()
            .control
            .shares_of(id.clone())
            .await?
            .into_iter()
            .map(|share| ConversationShare::new(share.token, share.target))
            .collect();
        Ok(ConversationShares { shares })
    }

    /// What a page shows of `record` while it shows the conversation.
    pub async fn conversation_metadata(&self, record: ConversationRecord) -> Result<ConversationMetadata, StorageError> {
        let facts = self.summary_facts(&record.id).await;
        self.metadata_from(record, facts).await
    }

    /// A lane also uses the attachment cursors from this same read.
    pub(super) async fn metadata_from(
        &self, record: ConversationRecord, facts: SummaryFacts,
    ) -> Result<ConversationMetadata, StorageError> {
        let resolved = self.device_shard().resolve_target(&record).await?;
        let services = self.services();
        let devices = services
            .control
            .attached_device_listing(record.id.clone())
            .await?
            .into_iter()
            .map(|(attached, attached_at)| AttachedDevice {
                device_id: attached.device,
                name: attached.name,
                cwd: attached.cwd,
                attached_at,
            })
            .collect();
        let tab_states = self
            .plugins()
            .tab_states(record.id.clone(), CancellationToken::new())
            .await
            .map_err(StorageError::from)?;
        let credential_requests = jush_backend_credential_requests::read(self.credential_request_shard(), &record.id).await?;
        let other_cost = services
            .control
            .conversation_costs(record.id.clone())
            .await?
            .into_iter()
            .find(|kept| kept.agent.is_none())
            .map(|kept| kept.cost)
            .unwrap_or_default();
        let effective = self.effective_workflow_of(&record).await?;
        let pool_mode = matches!(effective, EffectiveWorkflow::ProjectPool { .. });
        let subagents = self.subagent_summaries(&record, &resolved, &effective).await?;
        let (subagent_costs, first_call_at) = services.control.home_costs(record.id.clone()).await?;
        let (role, assignment) = self.conversation_role(&record);
        let schedules = self.conversation_schedules(&record.id).await?;
        let ended_commands = self.ended_commands(&record.id).await;
        let notifications_card = services.control.notifications_card(record.id.clone()).await?;
        let pins = self.conversation_pins(&record.id).await?;
        let (board_owner, board_effective) = self.board_source(&record, &effective).await?;
        let board = self.conversation_board(&board_owner, &board_effective).await?;
        let pool_agents = self.pool_agents(&effective, board.as_ref(), &subagents).await?;
        Ok(ConversationMetadata {
            lifetime: record.role.lifetime,
            model: record.model.as_ref().map(settings).transpose()?,
            compaction_method: record.compaction_method,
            workflow: effective.choice(),
            cwd: resolved.path().to_owned(),
            last_turn: facts.last_turn.as_ref().map(last_turn),
            turn_speed: facts.turn_speed,
            suggested_replies: services.control.suggested_replies(record.id.clone()).await?,
            unanswered_choices: self.unanswered_choices(&record.id).await,
            notifications_card,
            other_cost,
            first_call_at,
            tab_states,
            devices: ConversationDevices {
                revision: record.devices_revision,
                devices,
            },
            pins,
            last_attachment: facts.last_attachment.number,
            plugin_revisions: self.plugins().plugin_revisions(&record.id),
            credential_requests,
            schedules,
            board,
            ended_commands,
            subagents,
            role,
            assignment,
            pool_mode,
            pool_agents,
            subagent_costs,
            id: record.id,
        })
    }

    /// The questions no message answers yet
    /// (`jush_backend_database::choices`); none, as for its facts, when its
    /// database cannot be read, so the rest of its metadata shows.
    async fn unanswered_choices(&self, id: &ConversationId) -> Vec<UnansweredChoices> {
        let running = self.agent().tree(&root_of(id)).and_then(|tree| tree.root().session().running_turn());
        let read = self
            .services()
            .conversations
            .read(id, move |connection| choices::unanswered_choices(connection, running.as_ref()))
            .await;
        match read {
            Ok(unanswered) => unanswered.unwrap_or_default(),
            Err(error) => {
                tracing::error!(
                    event = "conversation_choices.read_failed",
                    conversation = %id,
                    error = &error as &dyn std::error::Error,
                    "a conversation's database could not be read for its unanswered choices"
                );
                Vec::new()
            }
        }
    }

    /// The commands the conversation's calls left running that ended
    /// (`tree::ended_commands`); none, as for its facts, when its database
    /// cannot be read, so the rest of its metadata shows.
    async fn ended_commands(&self, id: &ConversationId) -> Vec<EndedCommand> {
        match self.services().conversations.read(id, tree::ended_commands).await {
            Ok(ended) => ended.unwrap_or_default(),
            Err(error) => {
                tracing::error!(
                    event = "conversation_commands.read_failed",
                    conversation = %id,
                    error = &error as &dyn std::error::Error,
                    "a conversation's database could not be read for its ended commands"
                );
                Vec::new()
            }
        }
    }

    /// Reads the full checkpoint facts for the metadata and attachment cursors.
    pub(crate) async fn summary_facts(&self, id: &ConversationId) -> SummaryFacts {
        readable_facts(id, self.services().conversations.read(id, tree::summary).await)
    }
}

/// A database this build cannot read leaves only its conversation without
/// facts. The fallback belongs to this response, not to the store.
fn readable_facts<T: From<SummaryFacts>>(id: &ConversationId, read: Result<Option<T>, impl std::error::Error + 'static>) -> T {
    read.unwrap_or_else(|error| {
        tracing::error!(
            event = "conversation_summary.read_failed",
            conversation = %id,
            error = &error as &dyn std::error::Error,
            "a conversation's database could not be read for its summary"
        );
        None
    }).unwrap_or_else(|| SummaryFacts::EMPTY.into())
}

/// The work `read` gives, or an empty one when the conversation's stored
/// work cannot be read: that conversation then shows no tabs, and the
/// user's other conversations are listed as they are.
fn readable(id: &ConversationId, read: Result<Work, StorageError>) -> Work {
    read.unwrap_or_else(|error| {
        tracing::error!(
            event = "conversation_summary.read_failed",
            conversation = %id,
            what = "work",
            error = &error as &dyn std::error::Error,
            "a conversation's work could not be read for its entry"
        );
        Work::empty()
    })
}

/// The model settings a conversation's selection shows (`crates/shared-types/src/catalog.rs`).
fn settings(selection: &ModelSelection) -> Result<ModelSettings, StorageError> {
    Ok(ModelSettings {
        provider_id: decode(
            "conversations",
            "model",
            ProviderId::try_from(selection.provider_id.as_str()),
        )?,
        model_id: selection.model.id.clone(),
        thinking_effort: selection.thinking_effort().map(str::to_owned),
        service_tier_id: selection.service_tier_id.clone(),
    })
}

/// The root's latest ended turn as the metadata carries it.
fn last_turn(turn: &EndedTurn) -> LastTurn {
    LastTurn {
        id: turn.id.clone(),
        outcome: match turn.outcome {
            Terminal::Response => TurnOutcome::Finished,
            Terminal::Error => TurnOutcome::Failed,
            Terminal::Abort => TurnOutcome::Stopped,
        },
    }
}

/// Whether a live tree runs, and whether a model works in it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LiveRun {
    Working,
    AwaitingCommands,
    Resting,
}

impl LiveRun {
    fn of(running: bool, agents_work: bool) -> Self {
        match (running, agents_work) {
            (false, _) => Self::Resting,
            (true, true) => Self::Working,
            (true, false) => Self::AwaitingCommands,
        }
    }
}

/// A conversation's status: running or compacting while a model of its live
/// tree works, awaiting commands while the tree runs only for a command
/// that is not a service; resuming while the shard resumes its turn a
/// restart interrupted; interrupted when its checkpoint was saved in a turn
/// and no tree is live; else what its latest terminal block says. `live` is
/// how the live tree runs, and its root's phase.
fn status(live: Option<(LiveRun, SessionPhase)>, resuming: bool, facts: ListFacts) -> ConversationStatus {
    match live {
        Some((LiveRun::Working, SessionPhase::Compacting)) => return ConversationStatus::Compacting,
        Some((LiveRun::Working, _)) => return ConversationStatus::Running,
        Some((LiveRun::AwaitingCommands, _)) => return ConversationStatus::AwaitingCommands,
        _ if resuming => return ConversationStatus::Resuming,
        None if facts.phase != SessionPhase::Idle => return ConversationStatus::Interrupted,
        Some((LiveRun::Resting, _)) | None => {}
    }
    match facts.last {
        Some(Terminal::Response) => ConversationStatus::Completed,
        Some(Terminal::Error) => ConversationStatus::Error,
        Some(Terminal::Abort) => ConversationStatus::Stopped,
        None => ConversationStatus::Idle,
    }
}

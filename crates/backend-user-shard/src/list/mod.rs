//! The user's list of conversations beside the user's core: what Jush's
//! server does with the list it keeps (`crates/backend-product-store`)
//! and the core, which knows no list.
//!
//! ```text
//!   pages, editors                    the `conversations` plugin
//!        |                                      |
//!        v                                      v
//!   conversations, projects,              plugin: what the core tells
//!   workspaces, search, lane              of a conversation, and what
//!        |            |                   an agent asks of the list
//!        v            v                         |
//!  product.sqlite   the core  <-----------------+
//! ```
//!
//! - A conversation is on the pages while both have it: the list its row,
//!   the core its record (`rows`).
//! - The list is written before the core for what the core must find there, a
//!   new conversation's row, which goes again when the core refuses. It is
//!   written after the core for what follows from it: the project of the
//!   directory a conversation works in, and the end of a turn the user has
//!   yet to see. An archive and a project's deletion write it while the core
//!   holds each conversation (`Core::release_with`), so a refusal of either
//!   changes nothing. What a crash leaves between the two is put right as the
//!   list opens (`ProductStore::settle`).
//! - An archived conversation starts no work and changes in nothing but its
//!   restore and its deletion. The core knows no archive: the lane, the
//!   routes, and the plugin, which the core asks before it starts work,
//!   refuse for it.

pub mod cloud_project;
pub mod conversations;
mod lane;
mod mail;
pub(crate) mod schedule_index;
pub(crate) mod schedules;
pub(crate) mod plugin;
pub mod pools;
pub mod projects;
pub(crate) mod rows;
pub mod search;
pub mod starting;
mod suggested_replies;
mod suggestion_request;
pub(crate) mod targets;
mod titles;
pub mod workspaces;

use std::cell::RefCell;
use std::collections::HashSet;

use jush_backend_product_store::ProductStore;
use jush_backend_product_store::projects::ProjectsChanged;
use jush_core::Core;
use jush_core_device_access::transition::ChangeRefusal;
use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_shared_gates::{KeyedSerialGate, SerialGate};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::ConversationId;

pub use lane::ListLane;
pub use rows::{listed_conversation, listed_conversations};

use crate::server_starter::ServerSide;
use suggested_replies::SuggestedReplies;
use titles::Titles;

/// The list beside one user's core, with the work on it that lives as long
/// as the core.
pub struct ConversationList {
    store: ProductStore,
    titles: Titles,
    suggested_replies: SuggestedReplies,
    /// One creation or fork of an id at a time: a repeated one finds the row
    /// the first one made or took back.
    creations: KeyedSerialGate<String>,
    /// One send at a time from each list of messages saved for later, by the
    /// list's key.
    sends: KeyedSerialGate<String>,
    /// One deletion of a workspace or move into one at a time: the last
    /// workspace stays, and a deletion deletes no conversation that moved.
    workspace_changes: SerialGate,
    /// One archive, restore or deletion of a project at a time, so the list
    /// and the core agree on the last of them.
    archives: SerialGate,
    /// Only another switch of this project waits while the server checks
    /// a workflow on its device. Admission stays on the index writer.
    pool_switches: KeyedSerialGate<jush_web_api_protocol::ids::ProjectId>,
    /// The conversations whose first message was let start, whose model is
    /// remembered once they run (`plugin.rs`).
    first_messages: RefCell<HashSet<ConversationId>>,
}

impl ConversationList {
    pub(crate) fn new(store: ProductStore) -> Self {
        Self {
            store,
            titles: Titles::default(),
            suggested_replies: SuggestedReplies::default(),
            creations: KeyedSerialGate::new(),
            sends: KeyedSerialGate::new(),
            workspace_changes: SerialGate::new(),
            archives: SerialGate::new(),
            pool_switches: KeyedSerialGate::new(),
            first_messages: RefCell::default(),
        }
    }

    /// The recipient's gate is already held. Never wait for a second gate
    /// while holding it. An archive holds the same group in the other order.
    pub(crate) async fn hold_for_delivery(
        &self, core: &Core, id: &ConversationId,
    ) -> Result<Option<jush_shared_gates::GateLease>, String> {
        let scope = || async {
            let row = self.store.conversation(id.clone()).await.map_err(|e| e.to_string())?
                .ok_or_else(|| ChangeRefusal::NotFound.to_string())?;
            if row.archived() { return Err(lane::ARCHIVED.to_owned()) }
            Ok(row.private_root)
        };
        let Some(root) = scope().await? else { return Ok(None) };
        let hold = core.conversations().slot(&root).file_gate().try_enter(jush_shared_gates::Purpose::Demand)
            .ok_or_else(|| ChangeRefusal::TurnInFlight.to_string())?;
        if scope().await?.as_ref() != Some(&root) || core.store().conversation(root).await.map_err(|e| e.to_string())?.is_none() {
            return Err(ChangeRefusal::NotFound.to_string());
        }
        Ok(Some(hold))
    }

    /// The list beside `core`, one of the server's.
    pub fn of(core: &Core) -> &Self {
        &ServerSide::of(core).list
    }

    pub fn store(&self) -> &ProductStore {
        &self.store
    }

    /// Stops what runs for the conversation `id` beside its work, as an
    /// archive and its deletion do.
    pub(crate) fn stop(&self, id: &ConversationId) {
        self.titles.abort(id);
        self.suggested_replies.stop(id);
    }

    /// Stops what runs beside every conversation, as the core's close does.
    pub(crate) fn close(&self) {
        self.titles.abort_all();
        self.suggested_replies.abort_all();
    }
}

/// Why a change of the list was refused.
#[derive(Debug, thiserror::Error)]
pub enum ListRefusal {
    #[error("Restore the conversation before changing it")]
    Archived,
    /// Work of a conversation is running, or another change of its devices
    /// holds it.
    #[error("A conversation with running work cannot be archived or restored")]
    Running,
    #[error("No such project")]
    ProjectNotFound,
    #[error("No such workspace")]
    WorkspaceNotFound,
    /// The core refused its part.
    #[error(transparent)]
    Core(ChangeRefusal),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl ListRefusal {
    /// The code and HTTP status the refusal answers with.
    pub fn code(&self) -> (ErrorCode, u16) {
        match self {
            Self::Archived => (ErrorCode::ConversationArchived, 409),
            Self::Running => (ErrorCode::TurnInFlight, 409),
            Self::ProjectNotFound => (ErrorCode::ProjectNotFound, 404),
            Self::WorkspaceNotFound => (ErrorCode::WorkspaceNotFound, 404),
            Self::Core(refusal) => refusal.code(),
            Self::Storage(_) => (ErrorCode::OperationFailed, 500),
        }
    }
}

impl From<ChangeRefusal> for ListRefusal {
    fn from(refusal: ChangeRefusal) -> Self {
        match refusal {
            ChangeRefusal::Storage(error) => Self::Storage(error),
            ChangeRefusal::TurnInFlight => Self::Running,
            refusal => Self::Core(refusal),
        }
    }
}

/// Tells the pages, and the runners that report the projects' worktrees,
/// what `changed` of the projects.
pub(crate) fn projects_changed(core: &Core, changed: ProjectsChanged) {
    if changed.projects {
        projects_marked(core);
    }
    for conversation in changed.conversations {
        core.mark(Part::Conversation(conversation));
    }
}

/// The projects changed: the pages read them again, and each runner hears
/// the directories whose worktrees it reports.
pub fn projects_marked(core: &Core) {
    core.mark(Part::Projects);
    let told = core.this();
    core.tasks().spawn_local(async move { told.followed_directories_changed().await });
}

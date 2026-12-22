//! The small requests of a user's conversations
//! (`crates/provider-registry/src/small_model.rs`).
//!
//! Each runs on the user's small model, resolved for the conversation from the
//! catalogs of the user's entries and the user's preferences when it starts. It
//! goes through the same metered runtime a turn uses, so it counts in the usage
//! ledger under its purpose and obeys the same limits.
//!
//! The core asks for the titles of its side questions' cards. A program, a
//! plugin and Jush's server ask for what they need beside a conversation, such
//! as its title ([`Core::ask_model`]).

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;

use jush_agent_server::ProviderResolver as _;
use jush_agent_server::small_request::{SmallRequest, SmallRequestError, run_small_request};
use jush_core_store::StorageError;
use jush_core_device_access::root_of;
use jush_provider_registry::small_model::small_model;
use jush_shared_types::ModelSelection;
use jush_web_api_protocol::ids::{ConversationId, UserId};
use jush_web_api_protocol::small_requests::SmallAsk;
use tokio_util::sync::CancellationToken;

use super::providers::ConversationProviders;
use crate::Core;
use crate::services::CoreServices;

/// The most an asked request's answer holds: room for a paragraph or a short
/// list with the thinking before it, and a bound on what one small request
/// costs.
const ASKED_OUTPUT_CAP: NonZeroU32 = NonZeroU32::new(4_096).expect("the cap is not zero");

/// Where a core's small jobs send their requests.
pub(crate) struct SmallRequests {
    providers: Rc<ConversationProviders>,
    user: UserId,
    services: Arc<CoreServices>,
}

/// Why a small request answered nothing.
#[derive(Debug, thiserror::Error)]
pub enum SmallRequestFailure {
    #[error("No such conversation")]
    ConversationNotFound,
    /// The small model is picked beside the conversation's own.
    #[error("Choose a model for the conversation first")]
    ModelNotSelected,
    #[error("The request was stopped")]
    Stopped,
    #[error(transparent)]
    Provider(#[from] jush_agent_server::ResolveError),
    #[error(transparent)]
    Request(#[from] SmallRequestError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl SmallRequests {
    pub(super) fn new(providers: Rc<ConversationProviders>, user: UserId, services: Arc<CoreServices>) -> Self {
        Self {
            providers,
            user,
            services,
        }
    }

    /// The user's small model for a request of a conversation that infers
    /// with `conversation`, from the entries' catalogs as they are now.
    pub(crate) async fn resolve(&self, conversation: &ModelSelection) -> Result<ModelSelection, StorageError> {
        let services = &self.services;
        let entries = services.vault.entries_for(&self.user).await?;
        let preferences = services.vault.stores().store_of(&self.user).await?.preferences().await?;
        let catalog = services.provider_registry.model_catalog(&entries, false).await;
        Ok(small_model(&catalog, &preferences, conversation))
    }

    /// Runs `request` for the conversation `id` on the small model `selection`
    /// that `resolve` answered, and answers the text of its response; none
    /// when `cancel` stopped it.
    pub(crate) async fn run_on(
        &self,
        id: &ConversationId,
        selection: &ModelSelection,
        request: SmallRequest,
        cancel: CancellationToken,
    ) -> Result<Option<String>, SmallRequestFailure> {
        let mut runtime = self.providers.runtime(&root_of(id), selection).await?;
        let request_id = uuid::Uuid::new_v4().to_string();
        let answer = run_small_request(
            &mut *runtime,
            id.as_str(),
            request_id,
            selection,
            request,
            cancel,
        )
        .await;
        runtime.close().await;
        Ok(answer?)
    }
}

impl Core {
    /// Runs `request` beside the conversation `id` on the user's small model,
    /// which `answering` names from when it is resolved, and answers the text
    /// of its response; none when `cancel` stopped it.
    pub async fn small_request(
        &self,
        id: &ConversationId,
        request: SmallRequest,
        answering: &mut Option<ModelSelection>,
        cancel: CancellationToken,
    ) -> Result<Option<String>, SmallRequestFailure> {
        let record = self
            .store()
            .conversation(id.clone())
            .await?
            .ok_or(SmallRequestFailure::ConversationNotFound)?;
        let selection = record.model.ok_or(SmallRequestFailure::ModelNotSelected)?;
        let requests = self.small_requests();
        let small = answering.insert(requests.resolve(&selection).await?);
        requests.run_on(&record.id, small, request, cancel).await
    }

    /// What the user's small model writes to `ask`, beside the conversation
    /// `id`.
    pub async fn ask_model(
        &self,
        id: &ConversationId,
        ask: SmallAsk,
        cancel: CancellationToken,
    ) -> Result<String, SmallRequestFailure> {
        let request = SmallRequest {
            instruction: ask.instructions,
            message: ask.input,
            output_cap: ASKED_OUTPUT_CAP,
            purpose: ask.purpose,
        };
        self.small_request(id, request, &mut None, cancel).await?.ok_or(SmallRequestFailure::Stopped)
    }
}

//! What an agent's credential requests need of the core
//! (`CredentialRequestCore`).

use std::rc::Rc;
use std::sync::Arc;

use jush_core_credential_requests::{CredentialRequestCore, Waits};
use jush_core_store::credentials::CredentialSeal;
use jush_core_store::store::CoreStore;
use jush_core_sync::Revisions;
use jush_core_sync::UserMarks;
use jush_web_api_protocol::credential_requests::CredentialRequestId;
use jush_web_api_protocol::ids::ConversationId;
use futures_util::future::LocalBoxFuture;

use super::Core;

impl CredentialRequestCore for Core {
    fn store(&self) -> &CoreStore {
        Core::store(self)
    }

    fn marks(&self) -> UserMarks {
        self.services().sync.of(self.user())
    }

    fn revisions(&self) -> &Revisions {
        &self.credential_request_revisions
    }

    fn spawn(&self, task: LocalBoxFuture<'static, ()>) {
        self.tasks().spawn_local(task);
    }

    fn this(&self) -> Rc<dyn CredentialRequestCore> {
        Core::this(self)
    }

    fn waits(&self) -> &Waits {
        &self.credential_waits
    }

    fn credential_seal(&self) -> Arc<dyn CredentialSeal> {
        self.vault_seal()
    }

    fn credentials_changed(&self) {
        self.mark_credentials();
    }

    fn asked(&self, conversation: &ConversationId, request: CredentialRequestId, name: String) {
        self.notify_asked(conversation, request, name);
    }
}

impl Core {
    /// The core as the credential requests see it, whose operations it is.
    pub fn credential_request_core(&self) -> &(dyn CredentialRequestCore + 'static) {
        self
    }
}

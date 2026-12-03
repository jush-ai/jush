//! What an agent's credential requests need of the shard
//! (`CredentialRequestShard`).

use std::rc::Rc;
use std::sync::Arc;

use jush_backend_credential_requests::{CredentialRequestShard, Waits};
use jush_backend_database::control::ControlService;
use jush_backend_database::credentials::CredentialSeal;
use jush_backend_page_sync::Revisions;
use jush_backend_page_sync::UserMarks;
use jush_web_api_protocol::credential_requests::CredentialRequestId;
use jush_web_api_protocol::ids::ConversationId;
use futures_util::future::LocalBoxFuture;

use super::Shard;

impl CredentialRequestShard for Shard {
    fn control(&self) -> &ControlService {
        &self.services().control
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

    fn this(&self) -> Rc<dyn CredentialRequestShard> {
        Shard::this(self)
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

impl Shard {
    /// The shard as the credential requests see it, whose operations it is.
    pub fn credential_request_shard(&self) -> &(dyn CredentialRequestShard + 'static) {
        self
    }
}

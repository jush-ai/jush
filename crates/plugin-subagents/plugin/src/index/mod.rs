//! The parts of the conversation index owned by this plugin. The command,
//! its assignment and a replay receipt use the index writer's transaction.
//! A program without the plugin can discover existing work without creating
//! tables, granting a job or changing a wait.

mod delegation;
mod legacy;
mod members;
mod preferences;
mod reports;
mod settings;
mod sharing;

use std::sync::Arc;
use jush_shared_types::Timestamp;
use rusqlite::Connection;

pub use delegation::{
    access as access_in, AppendTo, Caller, Closed, Closing, Dispatch, End, Invocation, Opening, Operation, Receipt, RoundId, ScopeChange, Stop, deleting, displace_in,
};
pub use members::{private_in, subagent_by_id_in as member_in, Member, NewMember, Outcome, Reopen, SetupUpdate, Spawn};
pub use reports::{Handoff, PendingReport, ReportAction, ReportInbox, ReportInput};
pub use sharing::{Access, Membership, ReplyAddress, ReplyScope, Sharing};

use jush_core_store::StorageError;
use jush_core_store::schema::{Migration, Schema, Shipped};
use jush_core_store::store::{CORE_DATABASE, CoreStore};

pub use preferences::{ProfileRefusal, SubagentChange};

use crate::PLUGIN;

pub const SCHEMA: Schema<()> = Schema {
    sql: concat!(include_str!("profiles.sql"), include_str!("assignments.sql")),
    initial: "",
    history: &[Shipped {
        sql: include_str!("profiles.sql"),
        migration: Migration::Sql(concat!(
            include_str!("assignments.sql"),
            "INSERT INTO subagent_imports (conversation_id) SELECT id FROM conversations;",
        )),
    }],
    alternatives: &[],
};

#[derive(Clone)]
pub struct Index(CoreStore, Arc<dyn Sharing>);

impl Index {
    /// Without registration, open only an existing index. The host can
    /// still hold owned conversations while the plugin is disabled.
    pub async fn open(store: &CoreStore, registered: bool) -> Result<Option<Self>, StorageError> {
        Self::with_sharing(store, registered, Arc::new(())).await
    }

    pub async fn with_sharing(
        store: &CoreStore, registered: bool, sharing: Arc<dyn Sharing>,
    ) -> Result<Option<Self>, StorageError> {
        let index = Self::new(store.clone(), sharing);
        Ok(index.install(registered).await?.then_some(index))
    }

    pub(crate) fn new(store: CoreStore, sharing: Arc<dyn Sharing>) -> Self {
        Self(store, sharing)
    }

    pub(crate) async fn install(&self, registered: bool) -> Result<bool, StorageError> {
        let store = &self.0;
        let path = store.directory().join(CORE_DATABASE);
        let index = store.clone();
        let settings = settings::PrivateSettings(self.1.clone());
        store.call(move |db, _| {
            let transaction = db.transaction()?;
            if !registered && !transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_schemas WHERE plugin = ?1)", [PLUGIN], |row| row.get::<_, bool>(0),
            )? {
                return Ok(false);
            }
            SCHEMA.install(&transaction, &path, PLUGIN, &())?;
            // The index has just one writer. A connection-local trigger
            // joins registration without adding a plugin to the core or
            // giving a previous job a new address when we open the index.
            transaction.execute_batch("
                CREATE TEMP TRIGGER IF NOT EXISTS address_new_jobs
                AFTER INSERT ON main.running_jobs BEGIN
                  INSERT INTO subagent_jobs (job_id, round, delegation, reply_generation)
                  SELECT NEW.job_id, sc.round, CASE WHEN sc.ended_at IS NULL THEN 'current' ELSE 'expired' END,
                         sc.reply_generation
                    FROM (SELECT 1) LEFT JOIN subagent_conversations sc ON sc.conversation_id = NEW.conversation_id;
                END;
            ")?;
            transaction.commit()?;
            index.install_settings_scope(settings);
            Ok(true)
        }).await
    }

    /// Order the transition with the last check of authority in a spawn or
    /// reopening. A caller that read the old settings can't commit later.
    pub(crate) async fn pause(&self, gate: Arc<crate::program::Gate>) -> Result<bool, StorageError> {
        self.0.call(move |db, _| {
            let busy = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM subagent_conversations WHERE ended_at IS NULL)
                     OR EXISTS(SELECT 1 FROM subagent_reports WHERE report IN ('prepare', 'ready'))
                     OR EXISTS(SELECT 1 FROM subagent_imports)
                     OR EXISTS(SELECT 1 FROM delegation_receipts WHERE operation = 'appending')",
                [], |row| row.get::<_, bool>(0),
            )?;
            if !busy { gate.pause() }
            Ok(!busy)
        }).await
    }

    /// A product can take more than one file to change who may share work.
    /// Check its restart barrier on the index writer, not before queuing
    /// this operation. No other index write can pass us before commit.
    async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection, Timestamp, &dyn Sharing) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let sharing = self.1.clone();
        self.0.call(move |db, now| {
            sharing.ready(db)?;
            work(db, now, &*sharing)
        }).await
    }

    pub fn now(&self) -> Timestamp {
        self.0.now()
    }
}

/// The commands a change of sharing rules might need to retire. A
/// command registered after the change belongs to the new scope.
pub fn jobs_in(db: &Connection) -> Result<Vec<(String, jush_web_api_protocol::ids::ConversationId)>, StorageError> {
    use jush_core_store::columns::decode;
    use jush_web_api_protocol::ids::ConversationId;
    db.prepare_cached("SELECT job_id, conversation_id FROM running_jobs JOIN subagent_jobs USING (job_id)
                         WHERE delegation = 'current'")?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .map(|row| {
            let (job, id) = row?;
            Ok((job, decode("running_jobs", "conversation_id", ConversationId::try_from(id))?))
        }).collect()
}

/// Checks the job and its caller together, also for a host command that
/// acts on the same work as the subagent commands.
pub fn current_in(
    db: &Connection, sharing: &dyn Sharing, id: &jush_web_api_protocol::ids::ConversationId, job: &str,
) -> Result<bool, StorageError> {
    let round = member_in(db, id)?.map(|m| m.round);
    let caller = Caller { conversation: id.clone(), round, origin: None };
    Ok(delegation::current_job(db, sharing, &caller, job)?.is_some())
}

//! The database, opened beside the user's core store, and what puts the two
//! right as they open.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use jush_core_store::store::CoreStore;
use jush_core_store::{StorageError, sqlite};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use rusqlite::Connection;

use crate::places::{self, session_of};
use crate::conversations::ListedRecord;
use crate::projects::ProjectRecord;
use crate::schema::PRODUCT;

/// The name of the database in the data directory of its user's core.
pub const PRODUCT_DATABASE: &str = "product.sqlite";

/// What the server keeps of a user for the web app. Cloning it is cheap.
///
/// Both databases run on the index writer. No suspension splits a fresh
/// membership check from the write it authorizes, even if its caller goes
/// away. The databases still commit independently.
#[derive(Clone)]
pub struct ProductStore {
    pub(crate) locations: Locations,
    changes: Arc<OnceLock<Arc<dyn MembershipChanges>>>,
    core: CoreStore,
}

/// Reads of the list available inside an index transaction. This handle
/// cannot enqueue work on the writer or keep the core open.
#[derive(Clone, Default)]
pub struct Locations {
    db: Arc<Mutex<Option<Connection>>>,
    /// The user's Cloud, set once: its row stays for as long as the user.
    pub(crate) cloud: Arc<OnceLock<DeviceId>>,
}

/// A program whose permissions follow the list prepares a restart record
/// before a membership change. The product transaction either commits or
/// leaves the old list. In both cases, finish against the actual list.
pub trait MembershipChanges: Send + Sync {
    fn members(&self, index: &Connection, of: Option<&ConversationId>) -> Result<Vec<places::MemberPlace>, StorageError>;
    fn begin(&self, index: &mut Connection, now: Timestamp) -> Result<(), StorageError>;
    fn finish(&self, index: &mut Connection, now: Timestamp) -> Result<(), StorageError>;
}

impl Locations {
    fn with<T>(&self, read: impl FnOnce(&mut Connection) -> Result<T, StorageError>) -> Result<T, StorageError> {
        let mut db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        read(db.as_mut().ok_or(StorageError::Closed)?)
    }

    fn placed<T>(
        &self, index: &Connection, of: Option<&ConversationId>, source: Option<&dyn MembershipChanges>,
        read: impl FnOnce(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let members = match source {
            Some(source) => source.members(index, of)?,
            None => Vec::new(),
        };
        self.located(index, of.map(std::slice::from_ref), &members, read)
    }

    fn located<T>(
        &self, index: &Connection, of: Option<&[ConversationId]>, members: &[places::MemberPlace],
        read: impl FnOnce(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut places = jush_core_store::directories_in(index, of)?;
        places.retain(|_, place| self.cloud.get() != Some(&place.device) || session_of(&place.path).is_none());
        for member in members { places.remove(&member.id); }
        self.with(|db| {
            places::enter(db, &places, members)?;
            read(db)
        })
    }

    pub fn cloud(&self) -> Option<DeviceId> { self.cloud.get().cloned() }

    /// In commit order: a destination can in turn be the source of a
    /// later merge in the same product transaction.
    pub fn merges(&self) -> Result<Vec<(ProjectId, ProjectId)>, StorageError> {
        use jush_core_store::columns::decode;
        self.with(|db| db.prepare_cached("SELECT source, destination FROM project_merges ORDER BY rowid")?
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .map(|row| {
                let (source, destination) = row?;
                Ok((decode("project_merges", "source", ProjectId::try_from(source))?,
                    decode("project_merges", "destination", ProjectId::try_from(destination))?))
            }).collect())
    }

    pub fn member_moves(&self) -> Result<Vec<(ConversationId, Option<ProjectId>)>, StorageError> {
        use jush_core_store::columns::decode;
        self.with(|db| db.prepare_cached("SELECT member, destination FROM member_moves")?
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)))?
            .map(|row| {
                let (member, destination) = row?;
                Ok((decode("member_moves", "member", ConversationId::try_from(member))?,
                    destination.map(|id| decode("member_moves", "destination", ProjectId::try_from(id))).transpose()?))
            }).collect())
    }

    pub fn acknowledge_moves(&self) -> Result<(), StorageError> {
        self.with(|db| {
            db.execute_batch("DELETE FROM project_merges; DELETE FROM member_moves;")?;
            Ok(())
        })
    }

    /// Read titles without resolving directories or changing the list's
    /// temporary membership tables. A new member may not have a row yet.
    pub fn titles(&self, ids: &[&ConversationId]) -> Result<HashMap<ConversationId, String>, StorageError> {
        use jush_core_store::columns::{decode, to_json};
        self.with(|db| db.prepare_cached(
            "SELECT id, title FROM conversations WHERE id IN (SELECT value FROM json_each(?1)) AND title_origin <> 'placeholder'",
        )?.query_map([to_json(&ids)], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .map(|row| {
                let (id, title) = row?;
                Ok((decode("conversations", "id", ConversationId::try_from(id))?, title))
            }).collect())
    }

    pub fn project(&self, id: &ProjectId) -> Result<Option<ProjectRecord>, StorageError> {
        self.with(|db| crate::projects::project_by_id(db, id))
    }

    pub fn root(&self, index: &Connection, id: &ConversationId) -> Result<Option<ListedRecord>, StorageError> {
        self.placed(index, Some(id), None, |db| crate::conversations::conversation_by_id(db, id))
    }

    /// Which of the given roots are visible in the project, including
    /// those in linked worktrees. No member metadata is needed.
    pub fn roots(&self, index: &Connection, id: &ProjectId, roots: &[ConversationId]) -> Result<Vec<ConversationId>, StorageError> {
        self.located(index, Some(roots), &[], |db| crate::projects::shown_in(db, id))
    }
}

/// What [`ProductStore::settle`] put right.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settled {
    /// The rows whose conversation the core does not have, which went.
    pub gone: usize,
    /// The core's conversations that had no row and have one now.
    pub added: usize,
    /// The conversations whose messages saved for later joined their
    /// project's.
    pub joined: usize,
    /// The archived conversations whose devices still held something of them
    /// for the core.
    pub released: usize,
}

impl ProductStore {
    /// Opens the store beside `core`, making its database when there is none,
    /// with the workspace an account starts with.
    pub async fn open(core: CoreStore) -> Result<Self, StorageError> {
        let path = core.directory().join(PRODUCT_DATABASE);
        let locations = Locations::default();
        let opened = locations.clone();
        core.call(move |_, now| {
            let mut db = Connection::open(&path)?;
            PRODUCT.prepare_new(&mut db)?;
            sqlite::configure_index(&db)?;
            PRODUCT.apply(&mut db, &path, &())?;
            places::prepare(&db)?;
            crate::workspaces::ensure_first(&db, now)?;
            if let Some(cloud) = crate::devices::cloud(&db)? {
                opened.cloud.get_or_init(|| cloud);
            }
            *opened.db.lock().unwrap_or_else(PoisonError::into_inner) = Some(db);
            Ok(())
        }).await?;
        let store = Self { locations, core, changes: Arc::default() };
        Ok(store)
    }

    /// The store of the core whose conversations it lists.
    pub fn core(&self) -> &CoreStore {
        &self.core
    }

    /// Closes the database; operations after it fail with `Closed`.
    pub async fn close(&self) -> Result<(), StorageError> {
        let locations = self.locations.clone();
        self.core.call(move |_, _| {
            let db = locations.db.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(db) = db { db.close().map_err(|(_, error)| error)?; }
            Ok(())
        }).await
    }

    /// Puts right what a crash left between the list and the core, before the
    /// core opens:
    ///
    /// - A row whose conversation the core does not have goes.
    /// - A top-level conversation without a row gets one, without a title.
    /// - Each conversation the sidebar shows is in the project of its
    ///   directory again, and what it saved for later in the project's list
    ///   where the project keeps one.
    /// - An archived conversation is released.
    /// - A device the core does not have goes, with its projects.
    /// - A device whose removal took its row goes from the core.
    pub async fn settle(&self) -> Result<Settled, StorageError> {
        let rows: BTreeSet<DeviceId> = self.devices().await?.into_iter().map(|row| row.id).collect();
        for device in self.core.devices().await? {
            if !rows.contains(&device.id) {
                self.core.delete_device(device.id).await?;
            }
        }
        let conversations = self.core.conversation_ids().await?;
        // A Fork or a creation with a history that is under way has its row
        // before its conversation.
        let mut coming: BTreeSet<ConversationId> = self.core.history_creations().await?.into_iter().collect();
        coming.extend(self.core.pending_forks().await?.into_iter().map(|fork| fork.id));
        let devices = self.core.device_ids().await?;
        let (mut settled, archived) = self
            .changing(move |connection, now| {
                let transaction = connection.transaction()?;
                let mut settled = crate::conversations::settle(&transaction, &conversations, &coming, now)?;
                crate::devices::settle(&transaction, &devices)?;
                crate::projects::settle(&transaction, &devices, now)?;
                settled.joined = crate::saved::settle(&transaction, now)?;
                let archived = crate::conversations::archived_ones(&transaction)?;
                transaction.commit()?;
                Ok((settled, archived))
            })
            .await?;
        settled.released = self.core.settle_released(archived).await?;
        Ok(settled)
    }

    pub fn locations(&self) -> Locations { self.locations.clone() }

    pub fn watch_membership(&self, changes: Arc<dyn MembershipChanges>) {
        assert!(self.changes.set(changes).is_ok(), "a list has one membership observer");
    }

    pub(crate) async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection, Timestamp) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let locations = self.locations.clone();
        self.core.call(move |_, now| locations.with(|db| work(db, now))).await
    }

    /// A read that asks which project a conversation is in: `of` alone,
    /// or any without it.
    pub(crate) async fn placed<T: Send + 'static>(
        &self,
        of: Option<&ConversationId>,
        work: impl FnOnce(&mut Connection, Timestamp) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let locations = self.locations.clone();
        let of = of.cloned();
        let changes = self.changes.get().cloned();
        self.core.call(move |index, now| locations.placed(index, of.as_ref(), changes.as_deref(), |db| {
            places::supply(db)?;
            work(db, now)
        })).await
    }

    /// A change that can move a listed conversation, hide one or take
    /// away a project. No lock extends to a session or a device call.
    pub(crate) async fn changing<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection, Timestamp) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let locations = self.locations.clone();
        let changes = self.changes.get().cloned();
        self.core.call(move |index, now| {
            if let Some(changes) = &changes { changes.begin(index, now)?; }
            let result = locations.placed(index, None, changes.as_deref(), |db| {
                places::supply(db)?;
                work(db, now)
            });
            if let Some(changes) = changes { changes.finish(index, now)?; }
            result
        }).await
    }
}

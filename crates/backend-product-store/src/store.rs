//! The database, opened beside the user's core store, and what puts the two
//! right as they open.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use jush_core_store::store::CoreStore;
use jush_core_store::{StorageError, sqlite};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use rusqlite::Connection;

use crate::places::{self, Places, session_of};
use crate::schema::PRODUCT;

/// The name of the database in the data directory of its user's core.
pub const PRODUCT_DATABASE: &str = "product.sqlite";

/// What the server keeps of a user for the web app. Cloning it is cheap.
///
/// Each operation is one closure and one transaction on the database's own
/// thread. One that asks which project a conversation is in reads the core's
/// store for where it works first (`places.rs`).
#[derive(Clone)]
pub struct ProductStore {
    db: tokio_rusqlite::Connection,
    core: CoreStore,
    /// The user's Cloud, set once: its row stays for as long as the user.
    pub(crate) cloud: Arc<OnceLock<DeviceId>>,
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
        let db = tokio_rusqlite::Connection::open(&path).await?;
        let store = Self {
            db,
            core,
            cloud: Arc::default(),
        };
        let cloud = store
            .call(move |connection, now| {
                PRODUCT.prepare_new(connection)?;
                sqlite::configure(connection)?;
                PRODUCT.apply(connection, &path, &())?;
                places::prepare(connection)?;
                crate::workspaces::ensure_first(connection, now)?;
                crate::devices::cloud(connection)
            })
            .await?;
        if let Some(cloud) = cloud {
            store.cloud.get_or_init(|| cloud);
        }
        Ok(store)
    }

    /// The store of the core whose conversations it lists.
    pub fn core(&self) -> &CoreStore {
        &self.core
    }

    /// Closes the database; operations after it fail with `Closed`.
    pub async fn close(&self) -> Result<(), StorageError> {
        sqlite::close(self.db.clone()).await
    }

    /// Puts right what a crash left between the list and the core, before the
    /// core opens:
    ///
    /// - A row whose conversation the core does not have goes.
    /// - A conversation without a row gets one, without a title.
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
            .placed(None, move |connection, now| {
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

    /// Runs `work` on the database's thread with the time of the operation, in
    /// the whole milliseconds storage keeps.
    pub(crate) async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection, Timestamp) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let core = self.core.clone();
        self.db.call(move |connection| work(connection, core.now())).await.map_err(sqlite::flatten)
    }

    /// [`ProductStore::call`] for work that asks which project a conversation is
    /// in: `of` alone, or any without it.
    pub(crate) async fn placed<T: Send + 'static>(
        &self,
        of: Option<&ConversationId>,
        work: impl FnOnce(&mut Connection, Timestamp) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let mut places: Places = self.core.conversation_directories(of.cloned()).await?;
        let cloud = self.cloud();
        places.retain(|_, place| cloud.as_ref() != Some(&place.device) || session_of(&place.path).is_none());
        self.call(move |connection, now| {
            places::enter(connection, &places)?;
            work(connection, now)
        })
        .await
    }
}

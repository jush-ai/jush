//! Each user's core store, under `users/<id>/` in the server's data directory.
//!
//! A user's store opens at its first use and stays open: its database is one
//! connection on one thread, and its conversation databases open and close on
//! their own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use jush_core_store::StorageError;
use jush_core_store::conversations::ConversationBlobs;
use jush_core_store::seal::VaultKey;
use jush_core_store::store::CoreStore;
use jush_shared_types::Clock;
use jush_web_api_protocol::ids::UserId;
use tokio::sync::OnceCell;

use super::control::ControlService;

/// The name of the directory of the users' data in the server's.
pub const USER_DATA: &str = "users";

/// The directory of `user`'s core in the data directory `data`.
pub fn user_directory(data: &Path, user: &UserId) -> PathBuf {
    data.join(USER_DATA).join(user.as_str())
}

/// Each user's core store. Cloning it is cheap.
#[derive(Clone)]
pub struct CoreStores(Arc<Stores>);

struct Stores {
    data: PathBuf,
    /// The key every user's core seals under, the instance secret's.
    key: VaultKey,
    clock: Arc<dyn Clock>,
    /// Where the migrations of a user's conversation databases read the
    /// blobs they name.
    blobs: Arc<dyn Fn(&UserId) -> Arc<ConversationBlobs> + Send + Sync>,
    open: Mutex<HashMap<UserId, Arc<OnceCell<CoreStore>>>>,
}

impl CoreStores {
    /// The stores in the data directory `data`, sealed under `key`, whose
    /// migrations read a user's blobs from `blobs`.
    pub fn new(
        data: PathBuf,
        key: VaultKey,
        clock: Arc<dyn Clock>,
        blobs: Arc<dyn Fn(&UserId) -> Arc<ConversationBlobs> + Send + Sync>,
    ) -> Self {
        Self(Arc::new(Stores {
            data,
            key,
            clock,
            blobs,
            open: Mutex::new(HashMap::new()),
        }))
    }

    /// The key every user's core seals under, the instance secret's.
    pub fn key(&self) -> &VaultKey {
        &self.0.key
    }

    /// `user`'s store, opened at its first use.
    pub async fn of(&self, user: &UserId) -> Result<CoreStore, StorageError> {
        let cell = self
            .0
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(user.clone())
            .or_default()
            .clone();
        cell.get_or_try_init(|| async {
            let directory = user_directory(&self.0.data, user);
            CoreStore::open(
                &directory,
                user.clone(),
                self.0.key.clone(),
                self.0.clock.clone(),
                (self.0.blobs)(user),
            )
            .await
        })
        .await
        .cloned()
    }

    /// Every account's store, each with its user.
    pub async fn all(&self, control: &ControlService) -> Result<Vec<(UserId, CoreStore)>, StorageError> {
        let mut all = Vec::new();
        for user in control.user_ids().await? {
            let store = self.of(&user).await?;
            all.push((user, store));
        }
        Ok(all)
    }

    /// Closes every open store, and answers what failed.
    pub async fn close(&self) -> Vec<StorageError> {
        let open: Vec<_> = self
            .0
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(|cell| cell.get().cloned())
            .collect();
        let mut failures = Vec::new();
        for store in open {
            failures.extend(store.close().await);
        }
        failures
    }
}

//! Each user's list of conversations, opened beside the user's core store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use jush_backend_conversation_list::{ListStore, Settled};
use jush_backend_database::core_stores::CoreStores;
use jush_core_store::StorageError;
use jush_web_api_protocol::ids::UserId;
use tokio::sync::OnceCell;

/// Each user's list. Cloning it is cheap.
///
/// A list opens at its first use and stays open, as its user's core store
/// does, and is put right with that store as it opens
/// ([`ListStore::settle`]), before the user's core.
#[derive(Clone)]
pub struct ListStores(Arc<Lists>);

struct Lists {
    cores: CoreStores,
    open: Mutex<HashMap<UserId, Arc<OnceCell<ListStore>>>>,
}

impl ListStores {
    pub fn new(cores: CoreStores) -> Self {
        Self(Arc::new(Lists {
            cores,
            open: Mutex::default(),
        }))
    }

    /// `user`'s list, opened at its first use.
    pub async fn of(&self, user: &UserId) -> Result<ListStore, StorageError> {
        let cell = self
            .0
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(user.clone())
            .or_default()
            .clone();
        cell.get_or_try_init(|| async {
            let list = ListStore::open(self.0.cores.of(user).await?).await?;
            let settled = list.settle().await?;
            if settled != Settled::default() {
                tracing::warn!(
                    event = "conversation_list.settled",
                    %user,
                    gone = settled.gone,
                    added = settled.added,
                    joined = settled.joined,
                    released = settled.released,
                    "a user's list and core differed and were put right"
                );
            }
            Ok(list)
        })
        .await
        .cloned()
    }

    /// `user`'s list, when it is open.
    pub fn opened(&self, user: &UserId) -> Option<ListStore> {
        let open = self.0.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.get(user).and_then(|cell| cell.get().cloned())
    }

    /// Closes every open list, and answers what failed. The core stores,
    /// which the lists read, close after it.
    pub async fn close(&self) -> Vec<StorageError> {
        let open: Vec<ListStore> = {
            let open = self.0.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.values().filter_map(|cell| cell.get().cloned()).collect()
        };
        let mut failures = Vec::new();
        for list in open {
            if let Err(error) = list.close().await {
                failures.push(error);
            }
        }
        failures
    }
}

//! Each user's product store, opened beside the user's core store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use jush_backend_product_store::{ProductStore, Settled};
use jush_backend_database::core_stores::CoreStores;
use jush_core_store::StorageError;
use jush_web_api_protocol::ids::UserId;
use tokio::sync::OnceCell;

/// Each user's product store. Cloning it is cheap.
///
/// A store opens at its first use and stays open, as its user's core store
/// does, and is put right with that store as it opens
/// ([`ProductStore::settle`]), before the user's core.
#[derive(Clone)]
pub struct ProductStores(Arc<Open>);

struct Open {
    cores: CoreStores,
    open: Mutex<HashMap<UserId, Arc<OnceCell<ProductStore>>>>,
}

impl ProductStores {
    pub fn new(cores: CoreStores) -> Self {
        Self(Arc::new(Open {
            cores,
            open: Mutex::default(),
        }))
    }

    /// `user`'s store, opened at its first use.
    pub async fn of(&self, user: &UserId) -> Result<ProductStore, StorageError> {
        let cell = self
            .0
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(user.clone())
            .or_default()
            .clone();
        cell.get_or_try_init(|| async {
            let store = ProductStore::open(self.0.cores.of(user).await?).await?;
            let settled = store.settle().await?;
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
            Ok(store)
        })
        .await
        .cloned()
    }

    /// `user`'s store, when it is open.
    pub fn opened(&self, user: &UserId) -> Option<ProductStore> {
        let open = self.0.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.get(user).and_then(|cell| cell.get().cloned())
    }

    /// Closes every open store, and answers what failed. The core stores,
    /// which these read, close after it.
    pub async fn close(&self) -> Vec<StorageError> {
        let open: Vec<ProductStore> = {
            let open = self.0.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.values().filter_map(|cell| cell.get().cloned()).collect()
        };
        let mut failures = Vec::new();
        for store in open {
            if let Err(error) = store.close().await {
                failures.push(error);
            }
        }
        failures
    }
}

//! The sessions a machine's CLI processes left when they closed between
//! turns, each for the next runtime of the same session.
//!
//! A runtime keeps what its last process left only while it lives, and a
//! subagent's runtime goes when its turn ends: the next turn, in a runtime of
//! its own, would otherwise start the session anew. So a provider whose next
//! process goes on from what the last one left puts it here, by its entry, its
//! account and its session's node, and the next runtime of that session takes
//! it. A value is kept as long as the provider says it is worth keeping, and
//! never past the backend's run.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// The sessions the processes of one machine left, of every runtime and
/// user whose processes start there.
#[derive(Default)]
pub struct LeftSessions {
    state: Mutex<HashMap<LeftKey, Left>>,
}

/// Whose session a value was left for: the provider entry, the account whose
/// directory its process ran in, and the session's node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LeftKey {
    pub entry: String,
    pub account: Option<String>,
    pub node: String,
}

struct Left {
    value: Arc<dyn Any + Send + Sync>,
    until: Instant,
}

impl LeftSessions {
    fn state(&self) -> MutexGuard<'_, HashMap<LeftKey, Left>> {
        // The map stays whole whatever panicked while it was held.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        state.retain(|_, left| left.until > now);
        state
    }

    /// Keeps `value` for the next runtime of `key`'s session for `keep`, in
    /// place of what that session left before.
    pub fn put<T: Any + Send + Sync>(&self, key: LeftKey, value: T, keep: Duration) {
        let left = Left {
            value: Arc::new(value),
            until: Instant::now() + keep,
        };
        self.state().insert(key, left);
    }

    /// What `key`'s session left, while it is kept and is a `T`.
    pub fn get<T: Any + Send + Sync>(&self, key: &LeftKey) -> Option<Arc<T>> {
        self.state()
            .get(key)
            .and_then(|left| left.value.clone().downcast::<T>().ok())
    }

    /// Lets what `key`'s session left go.
    pub fn remove(&self, key: &LeftKey) {
        self.state().remove(key);
    }
}

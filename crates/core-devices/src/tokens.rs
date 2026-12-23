//! The tokens of the runners that dial a core
//! (`crates/core-api/src/runner_socket.rs`): each 256 random bits in
//! hexadecimal, which only its runner receives. Storage keeps its SHA-256,
//! which finds the device as the runner dials: a server's control database,
//! among the devices of every user, or a device's record in a process's core.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use jush_core_store::StorageError;
use jush_core_store::store::CoreStore;
use jush_core_store::tokens::TokenHash;
use jush_runner_protocol::values::DeviceToken;
use jush_web_api_protocol::ids::DeviceId;

/// A new token.
pub fn new_device_token() -> DeviceToken {
    let bits: [u8; 32] = rand::random();
    DeviceToken::try_from(hex::encode(bits)).expect("64 hexadecimal digits are a device token")
}

/// Where the tokens of the runners that dial are kept.
pub trait DeviceTokens: Send + Sync {
    /// Whether the token whose hash is `token` finds the device `id` of
    /// `store`'s core now.
    fn finds<'a>(&'a self, store: &'a CoreStore, id: &'a DeviceId, token: TokenHash) -> BoxFuture<'a, Result<bool, StorageError>>;
}

/// The token a runner presented, and where it is kept: the core looks it up
/// again once it holds the device's gate.
pub struct PresentedToken {
    pub tokens: Arc<dyn DeviceTokens>,
    pub token: TokenHash,
}

/// The tokens a program's process keeps, each in its device's record.
pub struct RecordedTokens;

impl DeviceTokens for RecordedTokens {
    fn finds<'a>(&'a self, store: &'a CoreStore, id: &'a DeviceId, token: TokenHash) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async move { Ok(store.device_by_token(token).await?.is_some_and(|device| device.id == *id)) })
    }
}

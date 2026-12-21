//! Runners waiting to be paired (`crates/core-api/src/runner_socket.rs`), as
//! a server and a program's process pair them.
//!
//! An unpaired runner has no user yet, so it waits at the edge, under the code
//! it printed, until a signed-in user or a program claims that code for a
//! core. The claim hands the waiting runner to the core, which creates the
//! device, or replaces one of the user's paired devices in its place, and
//! gives the runner its token. Each principal may try ten codes a minute.
//!
//! The core makes and, when the runner goes away first, unmakes the device
//! in the runner's own task: a claim whose caller stops waiting leaves no
//! device half made.
//!
//! Where the token is kept, which finds the device when its runner connects
//! again, is the pairing's owner's ([`DeviceTokens`]): a server's control
//! database, or the device's record in a process's core.
//!
//! An agent pairs a computer it reaches without the user typing the code (`jush
//! device pair`): the code is proof enough, since it reaches only the runner's
//! output and its log, which only an account that runs commands on that
//! computer reads, so an agent holding it already controls the computer.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jush_core_store::StorageError;
use std::sync::Arc;

use jush_core_store::devices::{DeviceRecord, DeviceReplaceRollback, ReplaceDeviceRefusal};
use jush_core_store::store::CoreStore;
use jush_core_store::tokens::TokenHash;
use jush_runner_protocol::wire::RunnerInfo;
use jush_web_api_protocol::devices::{DeviceDto, DeviceKind};
use jush_web_api_protocol::ids::{DeviceId, UserId};
use futures_util::future::BoxFuture;
use tokio::sync::oneshot;

use jush_shared_gates::RateWindow;

use crate::codes::ClaimCode;

/// Where a paired device's token is kept, which finds the device when its
/// runner connects again.
pub trait DeviceTokens: Send + Sync {
    /// Makes `runner`'s device `id` in `owner`'s core, `store`, which the
    /// token whose hash is `token` finds from then on.
    fn create<'a>(
        &'a self,
        store: &'a CoreStore,
        owner: &'a UserId,
        id: DeviceId,
        runner: &'a RunnerInfo,
        token: TokenHash,
        ephemeral: bool,
    ) -> BoxFuture<'a, Result<DeviceRecord, StorageError>>;

    /// Gives `runner` the place of `owner`'s paired device `id`, which the
    /// token whose hash is `token` finds from then on, and no earlier one.
    fn replace<'a>(
        &'a self,
        store: &'a CoreStore,
        owner: &'a UserId,
        id: DeviceId,
        runner: &'a RunnerInfo,
        token: TokenHash,
        ephemeral: bool,
    ) -> BoxFuture<'a, Result<Result<Replaced, ReplaceDeviceRefusal>, StorageError>>;

    /// Puts back the device [`Self::replace`] replaced, whose new runner went
    /// away before it held its token: the earlier token finds it again.
    fn restore<'a>(
        &'a self,
        store: &'a CoreStore,
        owner: &'a UserId,
        replaced: Replaced,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Unmakes the device `id` that [`Self::create`] made, whose runner went
    /// away before it held its token.
    fn delete<'a>(&'a self, store: &'a CoreStore, id: DeviceId) -> BoxFuture<'a, Result<(), StorageError>>;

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

/// A paired device a claim gave a new runner, and what puts it back as it
/// was.
pub struct Replaced {
    pub device: DeviceRecord,
    /// The record as it was.
    pub rollback: DeviceReplaceRollback,
    /// The hash of the token that found the device before, where the
    /// pairing's owner keeps it apart from the record; none where the record
    /// keeps it.
    pub earlier_token: Option<TokenHash>,
    /// The hash of the token the new runner was to hold.
    pub token: TokenHash,
}

/// The tokens a program's process keeps: each in its device's record, which
/// the process finds among its open cores.
pub struct RecordedTokens;

impl DeviceTokens for RecordedTokens {
    fn create<'a>(
        &'a self,
        store: &'a CoreStore,
        _: &'a UserId,
        id: DeviceId,
        runner: &'a RunnerInfo,
        token: TokenHash,
        ephemeral: bool,
    ) -> BoxFuture<'a, Result<DeviceRecord, StorageError>> {
        Box::pin(store.create_device(id, runner.name.clone(), runner.platform, Some(token), ephemeral))
    }

    fn replace<'a>(
        &'a self,
        store: &'a CoreStore,
        _: &'a UserId,
        id: DeviceId,
        runner: &'a RunnerInfo,
        token: TokenHash,
        ephemeral: bool,
    ) -> BoxFuture<'a, Result<Result<Replaced, ReplaceDeviceRefusal>, StorageError>> {
        Box::pin(async move {
            let replaced = store.replace_device(id, runner.platform, Some(token.clone()), ephemeral).await?;
            Ok(replaced.map(|(device, rollback)| Replaced {
                device,
                rollback,
                earlier_token: None,
                token,
            }))
        })
    }

    fn restore<'a>(
        &'a self,
        store: &'a CoreStore,
        _: &'a UserId,
        replaced: Replaced,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            store.restore_replaced_device(replaced.rollback, Some(replaced.token)).await.map(|_| ())
        })
    }

    fn delete<'a>(&'a self, store: &'a CoreStore, id: DeviceId) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move { store.delete_device(id).await.map(|_| ()) })
    }

    fn finds<'a>(&'a self, store: &'a CoreStore, id: &'a DeviceId, token: TokenHash) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async move { Ok(store.device_by_token(token).await?.is_some_and(|device| device.id == *id)) })
    }
}

/// The window claim attempts are counted in. Attempts are limited because a
/// pairing code is short, and unlimited tries would let a user guess one.
const ATTEMPT_WINDOW: Duration = Duration::from_secs(60);

/// The runners waiting to be paired, and each principal's recent claims.
pub struct PendingClaims {
    tokens: Arc<dyn DeviceTokens>,
    /// A `std` mutex: the edge's threads share the waiting runners, and no
    /// section awaits.
    state: Mutex<State>,
    /// Each user's claims within the last minute.
    attempts: RateWindow<UserId>,
}

#[derive(Default)]
struct State {
    waiting: HashMap<ClaimCode, Waiting>,
    closed: bool,
}

struct Waiting {
    runner: RunnerInfo,
    grant: oneshot::Sender<ClaimGrant>,
}

/// A waiting runner a claim took: it is no longer anyone else's to claim.
pub struct PendingRunner {
    pub runner: RunnerInfo,
    grant: oneshot::Sender<ClaimGrant>,
}

/// What a claim asks besides its runner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimOptions {
    /// The user's paired device whose place the runner takes, which keeps
    /// its id, name, projects, conversations and forwards; none to pair a
    /// new device.
    pub replace: Option<DeviceId>,
    /// Whether the device is revoked once it has been offline for the
    /// ephemeral grace window.
    pub ephemeral: bool,
}

/// Why a claim paired no device.
#[derive(Debug, thiserror::Error)]
pub enum ClaimRefusal {
    /// The user tried as many codes as a minute allows.
    #[error("too many claim attempts")]
    TooManyAttempts,
    /// No runner waits under the code: it expired, was claimed, or was
    /// never issued.
    #[error("unknown or expired pairing code")]
    UnknownCode,
    /// The device to replace is none of the user's.
    #[error("device not found")]
    DeviceNotFound,
    /// The device to replace is managed, such as the Cloud, which no runner
    /// a person installs takes the place of.
    #[error("managed devices cannot be replaced by pairing")]
    DeviceManaged,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What a claim hands its runner: the user who claimed it, what the claim
/// asks, where the tokens are kept, and where the answer goes once the
/// user's core bound the runner's socket or refused the claim.
pub struct ClaimGrant {
    pub owner: UserId,
    pub options: ClaimOptions,
    pub tokens: Arc<dyn DeviceTokens>,
    pub bound: oneshot::Sender<Result<DeviceDto, ClaimRefusal>>,
}

impl PendingClaims {
    pub fn new(tokens: impl DeviceTokens + 'static, attempts_per_minute: usize) -> Self {
        Self {
            tokens: Arc::new(tokens),
            state: Mutex::default(),
            attempts: RateWindow::new(attempts_per_minute, ATTEMPT_WINDOW),
        }
    }

    /// Where the tokens of the devices it pairs are kept.
    pub fn tokens(&self) -> Arc<dyn DeviceTokens> {
        self.tokens.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // No section panics while it holds the lock, so a poisoned one still
        // holds whole records.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pairs the runner waiting under `code`, spelled as a person types it,
    /// with `user`, whose core `store` is: the core makes the device, or
    /// gives the runner the place of the one `options` names, its token goes
    /// to that runner alone, and the answer is the device once the runner's
    /// socket is bound. Add Device's and Replace's `POST /devices/claim` and
    /// `jush device pair` all claim this way.
    pub async fn claim(
        &self,
        store: &CoreStore,
        user: &UserId,
        code: &str,
        options: ClaimOptions,
    ) -> Result<DeviceDto, ClaimRefusal> {
        if !self.attempts.attempt(user) {
            return Err(ClaimRefusal::TooManyAttempts);
        }
        // A device that cannot be replaced leaves the code to the runner
        // that printed it.
        if let Some(target) = &options.replace {
            match store.device(target.clone()).await? {
                Some(device) if device.kind == DeviceKind::User => {}
                Some(_) => return Err(ClaimRefusal::DeviceManaged),
                None => return Err(ClaimRefusal::DeviceNotFound),
            }
        }
        let pending = ClaimCode::parse(code)
            .and_then(|code| self.take(&code))
            .ok_or(ClaimRefusal::UnknownCode)?;
        // A runner that went away, or a core that closed before it took the
        // runner, leaves no device.
        match pending.grant(user.clone(), options, self.tokens.clone()).await {
            Ok(answer) => answer,
            Err(_) => Err(ClaimRefusal::UnknownCode),
        }
    }

    /// [`Self::claim`] for an agent's `jush device pair`, whose refusal tells
    /// the agent what to do next.
    pub async fn pair(
        &self,
        store: &CoreStore,
        user: &UserId,
        code: &str,
        options: ClaimOptions,
    ) -> Result<DeviceDto, String> {
        match self.claim(store, user, code, options).await {
            Ok(device) => Ok(device),
            Err(ClaimRefusal::UnknownCode) => Err(format!(
                "{code}: no computer waits under this pairing code; it expired or was never issued. The installer shows a new code when one expires: read the newest one it shows and pass that."
            )),
            Err(ClaimRefusal::TooManyAttempts) => Err(
                "Too many pairing codes were tried in the last minute; wait a minute, then pass the newest code the installer shows.".into(),
            ),
            Err(ClaimRefusal::DeviceNotFound) => {
                Err("the device to replace no longer exists (see `jush device list`)".into())
            }
            Err(ClaimRefusal::DeviceManaged) => Err("the Cloud cannot be replaced by pairing".into()),
            Err(ClaimRefusal::Storage(error)) => Err(error.to_string()),
        }
    }

    /// The runner waiting under `code`, which only this claim holds from now
    /// on.
    fn take(&self, code: &ClaimCode) -> Option<PendingRunner> {
        let waiting = self.lock().waiting.remove(code)?;
        Some(PendingRunner {
            runner: waiting.runner,
            grant: waiting.grant,
        })
    }

    /// Puts `runner` up for claiming under `code`; none once the server or
    /// the process stops.
    pub fn wait(
        &self,
        code: ClaimCode,
        runner: RunnerInfo,
    ) -> Option<oneshot::Receiver<ClaimGrant>> {
        let mut state = self.lock();
        if state.closed {
            return None;
        }
        let (grant, granted) = oneshot::channel();
        state.waiting.insert(code, Waiting { runner, grant });
        Some(granted)
    }

    /// Takes a code back: it expired, or its runner went away.
    pub fn withdraw(&self, code: &ClaimCode) {
        self.lock().waiting.remove(code);
    }

    /// Lets every waiting runner go, whose sockets then close, and puts up
    /// no more.
    pub fn close(&self) {
        let waiting = {
            let mut state = self.lock();
            state.closed = true;
            std::mem::take(&mut state.waiting)
        };
        drop(waiting);
    }
}

impl PendingRunner {
    /// Hands the runner to `owner`'s core with what the claim asks. The
    /// answer is the device as it is once the runner is bound, or why the
    /// core refused the claim; none when the runner went away or the core
    /// closed before.
    pub fn grant(
        self,
        owner: UserId,
        options: ClaimOptions,
        tokens: Arc<dyn DeviceTokens>,
    ) -> oneshot::Receiver<Result<DeviceDto, ClaimRefusal>> {
        let (bound, answer) = oneshot::channel();
        // A runner that went away dropped its end, and `answer` then resolves
        // without a device.
        let _ = self.grant.send(ClaimGrant {
            owner,
            options,
            tokens,
            bound,
        });
        answer
    }
}

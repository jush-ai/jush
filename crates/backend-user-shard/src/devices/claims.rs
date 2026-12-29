//! Runners waiting to be paired.
//!
//! An unpaired runner has no user yet, so it waits at the edge, under the code
//! it printed, until a signed-in user claims that code. The claim hands the
//! waiting runner to the user's core, where it gets its device and its token
//! (`pairing.rs`). Each user may try ten codes a minute.
//!
//! An agent pairs a computer it reaches without the user typing the code (`jush
//! device pair`): the code is proof enough, since it reaches only the runner's
//! output and its log, which only an account that runs commands on that
//! computer reads, so an agent holding it already controls the computer.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jush_backend_product_store::devices::DeviceOrigin;
use jush_core_store::StorageError;
use jush_shared_gates::RateWindow;
use jush_web_api_protocol::devices::ListedDevice;
use jush_web_api_protocol::ids::{DeviceId, UserId};
use tokio::sync::oneshot;

use super::codes::ClaimCode;
use crate::services::Services;

/// The window claim attempts are counted in. Attempts are limited because a
/// pairing code is short, and unlimited tries would let a user guess one.
const ATTEMPT_WINDOW: Duration = Duration::from_secs(60);

/// The runners waiting to be paired, and each user's recent claims.
pub struct PendingClaims {
    /// A `std` mutex: the edge's threads share the waiting runners, and no
    /// section awaits.
    state: Mutex<State>,
    /// Each user's claims within the last minute.
    attempts: RateWindow<UserId>,
}

#[derive(Default)]
struct State {
    waiting: HashMap<ClaimCode, oneshot::Sender<ClaimGrant>>,
    closed: bool,
}

/// What a claim asks beside its code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairOptions {
    /// The user's paired device whose place the runner takes, which keeps its
    /// id, name, projects, conversations and forwards; none to pair a new
    /// device.
    pub replace: Option<DeviceId>,
    /// Whether the device is revoked once it has been offline for a while
    /// (`expiry.rs`).
    pub ephemeral: bool,
    /// Whether the device is restricted; one whose place the runner takes
    /// stays so without it.
    pub restricted: bool,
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
    /// The device to replace is the Cloud, which no runner a person installs
    /// takes the place of.
    #[error("managed devices cannot be replaced by pairing")]
    DeviceManaged,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What a claim hands its runner: the user who claimed it, what the claim
/// asks, and where the answer goes once the user's core bound the runner's
/// socket or the claim was refused.
pub(super) struct ClaimGrant {
    pub owner: UserId,
    pub options: PairOptions,
    pub bound: oneshot::Sender<Result<ListedDevice, ClaimRefusal>>,
}

impl PendingClaims {
    pub fn new(attempts_per_minute: usize) -> Self {
        Self {
            state: Mutex::default(),
            attempts: RateWindow::new(attempts_per_minute, ATTEMPT_WINDOW),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // No section panics while it holds the lock, so a poisoned one still
        // holds whole records.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runner waiting under `code`, which only this claim holds from now
    /// on.
    fn take(&self, code: &ClaimCode) -> Option<oneshot::Sender<ClaimGrant>> {
        self.lock().waiting.remove(code)
    }

    /// Puts a runner up for claiming under `code`; none once the server stops.
    pub(super) fn wait(&self, code: ClaimCode) -> Option<oneshot::Receiver<ClaimGrant>> {
        let mut state = self.lock();
        if state.closed {
            return None;
        }
        let (grant, granted) = oneshot::channel();
        state.waiting.insert(code, grant);
        Some(granted)
    }

    /// Takes a code back: it expired, or its runner went away.
    pub(super) fn withdraw(&self, code: &ClaimCode) {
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

/// Pairs the runner waiting under `code`, spelled as a person types it, with
/// `user`: the device is made, or the runner takes the place of the one
/// `options` names, its token goes to that runner alone, and the answer is the
/// device once the runner's socket is bound. Add Device's and Replace's
/// `POST /devices/claim` and `jush device pair` all claim this way.
pub async fn claim(services: &Services, user: &UserId, code: &str, options: PairOptions) -> Result<ListedDevice, ClaimRefusal> {
    let claims = &services.claims;
    if !claims.attempts.attempt(user) {
        return Err(ClaimRefusal::TooManyAttempts);
    }
    // A device that cannot be replaced leaves the code to the runner that
    // printed it.
    if let Some(target) = &options.replace {
        match services.product_stores.of(user).await?.device(target.clone()).await? {
            Some(device) if device.origin == DeviceOrigin::Paired => {}
            Some(_) => return Err(ClaimRefusal::DeviceManaged),
            None => return Err(ClaimRefusal::DeviceNotFound),
        }
    }
    let runner = ClaimCode::parse(code)
        .and_then(|code| claims.take(&code))
        .ok_or(ClaimRefusal::UnknownCode)?;
    let (bound, answer) = oneshot::channel();
    // A runner that went away dropped its end, and `answer` then resolves
    // without a device, as it does when the core closes before it took the
    // runner.
    let _ = runner.send(ClaimGrant {
        owner: user.clone(),
        options,
        bound,
    });
    answer.await.unwrap_or(Err(ClaimRefusal::UnknownCode))
}

/// What an agent whose `jush device pair` tried `code` reads of `refusal`: what
/// to do next.
pub(crate) fn told_agent(code: &str, refusal: ClaimRefusal) -> String {
    match refusal {
        ClaimRefusal::UnknownCode => format!(
            "{code}: no computer waits under this pairing code; it expired or was never issued. The installer shows a new code when one expires: read the newest one it shows and pass that."
        ),
        ClaimRefusal::TooManyAttempts => {
            "Too many pairing codes were tried in the last minute; wait a minute, then pass the newest code the installer shows.".into()
        }
        ClaimRefusal::DeviceNotFound => "the device to replace no longer exists (see `jush device list`)".into(),
        ClaimRefusal::DeviceManaged => "the Cloud cannot be replaced by pairing".into(),
        ClaimRefusal::Storage(error) => error.to_string(),
    }
}

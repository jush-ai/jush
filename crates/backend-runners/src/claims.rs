//! Runners waiting to be paired (`crates/backend-http/src/runner_socket.rs`).
//!
//! An unpaired runner has no user yet, so it waits at the edge, under the code
//! it printed, until a signed-in user claims that code. The claim creates the
//! device and hands the waiting runner its token, and the runner's socket moves
//! into the user's shard. Each user may try ten codes a minute.
//!
//! An agent pairs a computer it reaches without the user typing the code (`jush
//! device pair`): the code is proof enough, since it reaches only the runner's
//! output and its log, which only an account that runs commands on that
//! computer reads, so an agent holding it already controls the computer.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;
use jush_runner_protocol::wire::RunnerInfo;
use jush_web_api_protocol::devices::{DeviceDto, DeviceKind};
use jush_web_api_protocol::ids::{DeviceId, UserId};
use tokio::sync::oneshot;

use jush_shared_gates::RateWindow;

use crate::codes::ClaimCode;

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

/// Options carried by a pairing claim.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimOptions {
    /// Replace this paired device in place instead of creating a new one.
    pub replace: Option<DeviceId>,
    /// Revoke the device automatically after staying offline past the grace window.
    pub ephemeral: bool,
    /// Mark the device restricted (attach-only, no backend RPC commands, no
    /// outbound port forwards, no synced skills, no skill fetching, and no
    /// provider request routing). Sticky when replacing a restricted device.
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
    /// `replace` named no device owned by the caller.
    #[error("device not found")]
    DeviceNotFound,
    /// `replace` named a managed device (such as the Cloud).
    #[error("managed devices cannot be replaced by pairing")]
    DeviceManaged,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What a claim hands its waiting runner: the claiming user, the claim options
/// (create vs replace, ephemeral), and where the shard sends the outcome once
/// the handover finishes or rolls back.
///
/// The database mutation and rollback live inside the user's shard rather than
/// the HTTP or CLI request future so cancelling a client request mid-flight
/// cannot abort rollback or leave an orphaned device token.
pub struct ClaimGrant {
    pub user: UserId,
    pub options: ClaimOptions,
    pub bound: oneshot::Sender<Result<DeviceDto, ClaimRefusal>>,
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

    /// Pairs the runner waiting under `code`, spelled as a person types it,
    /// with `user`: hands the claim to the runner's task so the user's shard
    /// creates or replaces the device under its per-device gate, sends the
    /// token to that runner alone, and answers with the bound device.
    /// `POST /devices/claim` and `jush device pair` both claim this way.
    pub async fn claim(
        &self,
        control: &ControlService,
        user: &UserId,
        code: &str,
        options: ClaimOptions,
    ) -> Result<DeviceDto, ClaimRefusal> {
        if !self.attempts.attempt(user) {
            return Err(ClaimRefusal::TooManyAttempts);
        }
        // Validate the replacement target before taking the pairing code so
        // an invalid target does not burn a waiting runner's code.
        if let Some(target) = options.replace.as_ref() {
            let existing = control.device(target.clone()).await?;
            match existing {
                Some(record) if record.user == *user => {
                    if record.kind != DeviceKind::User {
                        return Err(ClaimRefusal::DeviceManaged);
                    }
                }
                _ => return Err(ClaimRefusal::DeviceNotFound),
            }
        }
        let pending = ClaimCode::parse(code)
            .and_then(|code| self.take(&code))
            .ok_or(ClaimRefusal::UnknownCode)?;
        match pending.grant(user.clone(), options).await {
            Ok(outcome) => outcome,
            Err(_) => Err(ClaimRefusal::UnknownCode),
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

    /// Puts `runner` up for claiming under `code`; none once the backend is
    /// shutting down.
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
    /// Hands the waiting runner its claiming user and options. The answer is
    /// the bound device or refusal from the user's shard; closed when the
    /// runner went away or the backend closed before the shard ran.
    pub fn grant(
        self,
        user: UserId,
        options: ClaimOptions,
    ) -> oneshot::Receiver<Result<DeviceDto, ClaimRefusal>> {
        let (bound, answer) = oneshot::channel();
        // A runner that went away dropped its end, and `answer` then resolves
        // as closed.
        let _ = self.grant.send(ClaimGrant {
            user,
            options,
            bound,
        });
        answer
    }
}

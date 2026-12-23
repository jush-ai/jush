//! A runner's socket as every way in to a core takes it
//! (`crates/runner-protocol/src/wire/mod.rs`): its first message is its
//! hello, which must come within the hello deadline, and a socket whose
//! device is known moves into the core that holds it.
//!
//! - A runner that dials a server, or a process on its own, presents the
//!   token of its device, which the way in finds; what becomes of one without
//!   a token is the way in's too ([`accept`]).
//! - A runner on a channel a program gives is the device the channel names
//!   ([`accept_device`]).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use jush_core::pool::Shards;
use jush_core::tuning::RunnerTuning;
use jush_core::{Core, KeptJobs};
use jush_core_devices::devices::{RunnerSocket, send};
use jush_core_devices::tokens::{DeviceTokens, PresentedToken};
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceRecord, NewDevice};
use jush_core_store::tokens::TokenHash;
use jush_runner_protocol::values::DeviceToken;
use jush_runner_protocol::wire::{self, HelloErrorCode, Inbound, Outbound, RunnerInfo};
use jush_web_api_protocol::ids::{DeviceId, UserId};

/// What a runner's hello says.
struct Hello {
    protocol: u32,
    token: Option<DeviceToken>,
    runner: RunnerInfo,
    kept: KeptJobs,
}

/// What a runner's token finds, as the way in that took its socket looks.
pub enum Presented {
    /// The device it names, in the core of its owner.
    Device(UserId, DeviceRecord),
    /// No device: the runner is told so, and stops.
    Unknown,
    /// No device that takes its runner now, which the lookup logged: the
    /// socket closes without a word, and the runner dials again, as after a
    /// dropped connection.
    Away,
}

/// A runner whose hello presented no token.
pub struct Unknown {
    pub socket: RunnerSocket,
    pub runner: RunnerInfo,
    /// The number this start of the runner drew.
    pub instance: u64,
}

/// Serves the socket of a runner that dialed until a core takes it or it
/// closes: a token, one of `tokens`, finds its device by `find`; `unknown`
/// serves a runner without one.
pub async fn accept<Found, Served>(
    socket: RunnerSocket,
    tuning: &RunnerTuning,
    tokens: Arc<dyn DeviceTokens>,
    shards: &Shards,
    find: impl FnOnce(TokenHash) -> Found,
    unknown: impl FnOnce(Unknown) -> Served,
) where
    Found: Future<Output = Result<Presented, StorageError>>,
    Served: Future<Output = ()>,
{
    let Some((mut socket, hello)) = greet(socket, tuning.hello_deadline).await else {
        return;
    };
    let Hello { token, runner, kept, .. } = hello;
    let Some(token) = token else {
        let instance = kept.instance;
        unknown(Unknown { socket, runner, instance }).await;
        return;
    };
    let hash = TokenHash::of(token.expose());
    let found = tokio::select! {
        found = find(hash.clone()) => found,
        // The runner went away during the lookup: its socket never becomes
        // online. A repeated hello says nothing new.
        () = closed(&mut socket) => return,
    };
    let (owner, device) = match found {
        Ok(Presented::Device(owner, device)) => (owner, device),
        Ok(Presented::Unknown) => {
            refuse(socket, &runner, HelloErrorCode::UnknownDevice, "unknown device").await;
            return;
        }
        Ok(Presented::Away) => return,
        Err(error) => {
            tracing::error!(
                event = "runner_device.read_failed",
                error = &error as &dyn std::error::Error,
                "a runner's device could not be read"
            );
            refuse(socket, &runner, HelloErrorCode::Internal, "the device could not be read").await;
            return;
        }
    };
    let presented = PresentedToken {
        tokens,
        token: hash,
    };
    let adopted = shards
        .of(&owner)
        .adopt(move |core| async move { core.adopt_runner(device, Some(presented), runner, kept, socket).await })
        .await;
    if adopted.is_err() {
        closing_refused("runner");
    }
}

/// The hello of the socket, which must come within `deadline`, in the
/// protocol this end speaks; none once the socket closed or was refused.
async fn greet(mut socket: RunnerSocket, deadline: Duration) -> Option<(RunnerSocket, Hello)> {
    let hello = match tokio::time::timeout(deadline, hello(&mut socket)).await {
        Ok(Some(hello)) => hello,
        Ok(None) => return None,
        Err(_) => {
            tracing::info!(event = "runner_connection.closed", reason = "no_hello", deadline_ms = u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX), "closing a runner connection that sent no hello");
            return None;
        }
    };
    if hello.protocol != wire::VERSION {
        let reason = format!("unsupported protocol {}; this backend speaks {}", hello.protocol, wire::VERSION);
        refuse(socket, &hello.runner, HelloErrorCode::UnsupportedProtocol, &reason).await;
        return None;
    }
    Some((socket, hello))
}

/// Logs that a core that closes took no runner: dropping the socket closes
/// it without a word, and the runner dials again.
pub fn closing_refused(kind: &'static str) {
    tracing::info!(event = "socket.refused", kind, reason = "shutting_down", "a runner arrived while its core closes");
}

/// The first message, which must be a hello; none when the socket closed or
/// sent something else, which breaks the protocol.
async fn hello(socket: &mut WebSocket) -> Option<Hello> {
    loop {
        let frame = match socket.recv().await? {
            Ok(Message::Binary(frame)) => frame,
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            Ok(Message::Text(_)) => {
                tracing::info!(event = "runner_connection.closed", reason = "text_frame", "closing a runner connection that sent a text frame");
                return None;
            }
            Ok(Message::Close(_)) | Err(_) => return None,
        };
        // The hello belongs to the connection: no number covers it.
        let own = match wire::Session::new().read(&frame) {
            Ok(wire::Read::Own(own)) => own,
            _ => {
                tracing::info!(event = "runner_connection.closed", reason = "first_not_hello", "closing a runner connection whose first message is not a hello");
                return None;
            }
        };
        return match wire::decode::<Outbound>(own) {
            Ok(Outbound::Hello {
                protocol,
                device_token,
                runner,
                instance,
                jobs,
                resume,
            }) => Some(Hello {
                protocol,
                token: device_token,
                runner,
                kept: KeptJobs {
                    instance,
                    jobs,
                    resume,
                },
            }),
            Ok(_) => {
                tracing::info!(event = "runner_connection.closed", reason = "first_not_hello", "closing a runner connection whose first message is not a hello");
                None
            }
            Err(error) => {
                tracing::info!(event = "runner_connection.closed", reason = "malformed_frame", %error, "closing a runner connection over a malformed frame");
                None
            }
        };
    }
}

/// Resolves once the socket closed; the messages before that are dropped,
/// since a runner sends nothing but its hello before it is answered.
async fn closed(socket: &mut WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        if matches!(message, Message::Close(_)) {
            return;
        }
    }
}

/// Answers the hello with a refusal and closes the socket.
pub async fn refuse(mut socket: RunnerSocket, runner: &RunnerInfo, code: HelloErrorCode, reason: &str) {
    tracing::warn!(
        event = "runner_hello.refused",
        code = %code,
        reason,
        runner_name = %runner.name,
        platform = %runner.platform,
        "a runner's hello was refused"
    );
    let refusal = Inbound::HelloError {
        code,
        reason: reason.into(),
    };
    // A runner that went away hears nothing, and there is nothing to close.
    if send(&mut socket, &refusal).await.is_ok() {
        let _ = socket.send(Message::Close(None)).await;
    }
}


/// Serves the socket of the runner a channel carries for the device `device`
/// of `owner`'s core until the core takes it: the runner's hello must come
/// within `deadline`, and presents no token, since the channel names the
/// device, which it makes when the core has none of the id.
pub async fn accept_device(
    deadline: std::time::Duration,
    shards: Shards,
    owner: UserId,
    device: DeviceId,
    socket: RunnerSocket,
) {
    let Some((socket, hello)) = greet(socket, deadline).await else {
        return;
    };
    let Hello { runner, kept, .. } = hello;
    let adopted = shards
        .of(&owner)
        .adopt(move |core: Rc<Core>| async move {
            match core.ensure_device(device, NewDevice::default()).await {
                Ok(record) => core.adopt_runner(record, None, runner, kept, socket).await,
                Err(error) => {
                    tracing::error!(
                        event = "runner_device.read_failed",
                        error = &error as &dyn std::error::Error,
                        "a runner's device could not be read"
                    );
                    refuse(socket, &runner, HelloErrorCode::Internal, "the device could not be read").await;
                }
            }
        })
        .await;
    if adopted.is_err() {
        closing_refused("runner");
    }
}


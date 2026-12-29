//! Pairing: a runner that dialed without a token waits under a code, and once
//! a user claimed it, its device is made, or it takes the place of the runner
//! of one, and it gets the device's token.
//!
//! The runner's own task pairs it, so a caller that stops waiting for the
//! claim never cuts a pairing or its rollback short. Sending the runner its
//! token is the point of no return: until then what was written, a new device
//! or the token of one whose runner it replaces, is put back when the runner
//! goes away; from then on the runner holds the device, even when the core
//! starts to close. Only a replacement that restricts the device, and fails
//! to record it, still takes the token back, since a machine the user does
//! not trust is never served as one they do.

use std::rc::Rc;
use std::sync::Arc;

use axum::extract::ws::Message;
use jush_backend_product_store::devices::DeviceOrigin;
use jush_core::pool::Shards;
use jush_core::{Core, PairedRunner};
use jush_core_api::runner_socket::{Unknown, closing_refused, refuse};
use jush_core_devices::devices::{RunnerSocket, send};
use jush_core_devices::tokens::new_device_token;
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceChange, DeviceRecord, NewDevice, new_device_id};
use jush_core_store::tokens::TokenHash;
use jush_runner_client::DeviceSession;
use jush_runner_protocol::wire::{HelloErrorCode, Inbound, RunnerInfo};
use jush_web_api_protocol::ids::DeviceId;
use tokio::sync::oneshot;

use super::claims::{ClaimGrant, ClaimRefusal, PairOptions};
use super::codes::ClaimCode;
use super::listed_device;
use crate::list::ConversationList;
use crate::port_forwards;
use crate::server_starter::ServerCore;
use crate::services::Services;

/// Serves the socket of a runner that presented no token until it is claimed:
/// it gets a new code each time one expires, and once claimed it moves into
/// the core of the user who claimed it. What it sends meanwhile is ignored;
/// unclaimed runners are not pinged.
pub async fn await_claim(services: Arc<Services>, shards: Shards, unknown: Unknown) {
    let Unknown {
        mut socket,
        runner,
        instance,
    } = unknown;
    // A managed device is born with its token; one without it is misbooted,
    // never a device waiting to be paired.
    if runner.managed == Some(true) {
        let reason = "a managed device presents its device token; it is never paired";
        refuse(socket, &runner, HelloErrorCode::UnknownDevice, reason).await;
        return;
    }
    let claims = &services.claims;
    loop {
        let code = ClaimCode::generate();
        let Some(granted) = claims.wait(code) else {
            return;
        };
        let pending = Inbound::ClaimPending {
            claim_token: code.printed(),
        };
        if send(&mut socket, &pending).await.is_err() {
            claims.withdraw(&code);
            return;
        }
        let expired = tokio::time::sleep(services.pairing.claim_lifetime);
        tokio::pin!(expired, granted);
        let grant = loop {
            tokio::select! {
                () = &mut expired => break None,
                grant = &mut granted => match grant {
                    Ok(grant) => break Some(grant),
                    // The server is shutting down and lets its waiting
                    // runners go.
                    Err(_) => return,
                },
                message = socket.recv() => match message {
                    Some(Ok(Message::Close(_)) | Err(_)) | None => {
                        claims.withdraw(&code);
                        return;
                    }
                    Some(Ok(_)) => {}
                },
            }
        };
        let Some(grant) = grant else {
            // The code expired: it is dead, and a new one goes out.
            claims.withdraw(&code);
            continue;
        };
        // A core that closes leaves the grant unanswered, and the claim fails
        // with no device made.
        let adopted = shards
            .of(&grant.owner.clone())
            .adopt(move |core| async move { pair(core, runner, instance, grant, socket).await })
            .await;
        if adopted.is_err() {
            closing_refused("runner_claimed");
        }
        return;
    }
}

/// Pairs the claimed runner with `core`'s user and serves its socket, once the
/// grant is answered: with the device when the runner is bound, or why the
/// claim was refused.
async fn pair(core: Rc<Core>, runner: RunnerInfo, instance: u64, grant: ClaimGrant, mut socket: RunnerSocket) {
    let ClaimGrant { options, bound, .. } = grant;
    let token = new_device_token();
    let session = DeviceSession::draw_number();
    let replaces = options.replace.is_some();
    let id = options.replace.clone().unwrap_or_else(new_device_id);
    let gate = core.device_gate(&id).await;
    let written = if core.is_closing() {
        Err(ClaimRefusal::UnknownCode)
    } else {
        Written::new(&core, &id, &runner, TokenHash::of(token.expose()), &options).await
    };
    let mut written = match written {
        Ok(written) => written,
        Err(refusal) => {
            let _ = bound.send(Err(refusal));
            return;
        }
    };
    let claimed = Inbound::Claimed {
        device_token: token,
        device_id: id.to_string(),
        device_name: written.device.name.clone(),
        session,
    };
    if send(&mut socket, &claimed).await.is_err() {
        if let Err(error) = written.undo(&core).await {
            tracing::error!(event = "runner_adoption.rollback_failed", device_id = %id, error = &error as &dyn std::error::Error, "what was written of a device whose runner went away could not be put back");
        }
        let _ = bound.send(Err(ClaimRefusal::UnknownCode));
        return;
    }
    if replaces {
        if options.restricted && !written.device.restricted {
            let restrict = DeviceChange { restricted: Some(true), ..DeviceChange::default() };
            if let Err(error) = core.change_device_held(id.clone(), restrict, &gate).await {
                tracing::error!(event = "runner_adoption.record_failed", device_id = %id, what = "restricted", outcome = "claim_refused", error = &error as &dyn std::error::Error, "a replaced device could not be restricted");
                if let Err(error) = written.undo(&core).await {
                    tracing::error!(event = "runner_adoption.rollback_failed", device_id = %id, error = &error as &dyn std::error::Error, "the token of a device that was not replaced could not be put back");
                }
                let _ = bound.send(Err(error.into()));
                return;
            }
            written.device.restricted = true;
            if let Err(error) = port_forwards::restricted(&core, &id).await {
                tracing::warn!(event = "runner_adoption.record_failed", device_id = %id, what = "port_forwards", error = &error as &dyn std::error::Error, "the forwards a restricted device listened for could not be turned off, and do not run");
            }
        }
        let list = ConversationList::of(&core).store();
        if let Err(error) = list.pair_device(id.clone(), options.ephemeral).await {
            tracing::warn!(event = "runner_adoption.record_failed", device_id = %id, what = "row", error = &error as &dyn std::error::Error, "when a replaced device was paired, and whether it is ephemeral, could not be recorded");
        }
        core.replace_runner(&id, runner.platform).await;
        if let Err(error) = list.forget_worktrees(id.clone()).await {
            tracing::warn!(event = "runner_adoption.clear_failed", device_id = %id, what = "worktrees", error = &error as &dyn std::error::Error, "what the replaced runner reported of its device could not be cleared");
        }
    }
    let (told, reported) = oneshot::channel();
    let answering = core.clone();
    core.tasks().spawn_local(async move {
        // A closing core takes no runner, which holds its token all the same
        // and connects again once the core opens.
        let _ = reported.await;
        let device = match listed_device(&answering, &id).await {
            Ok(Some(device)) => Ok(device),
            // It was removed again at once.
            Ok(None) => Err(ClaimRefusal::DeviceNotFound),
            Err(error) => Err(error.into()),
        };
        // The claim that waits for this answer may have gone; the runner is
        // paired all the same.
        let _ = bound.send(device);
    });
    let paired = PairedRunner {
        device: written.device,
        replaces,
        runner,
        instance,
        session,
        socket,
    };
    core.adopt_paired(paired, gate, told).await;
}

/// The rows and the token written for a runner that does not hold its token
/// yet.
struct Written {
    device: DeviceRecord,
    /// Whether it is new; else its runner is replaced.
    new: bool,
    /// The token of the runner it replaces.
    earlier: Option<TokenHash>,
}

impl Written {
    /// Writes the device `id` for `runner`: a new one, or the token alone of
    /// the paired one whose runner it takes the place of, which keeps its name,
    /// its projects and its conversations, and whose row changes once the
    /// runner holds the token. `token` finds it from now on, and no earlier
    /// one.
    async fn new(core: &Core, id: &DeviceId, runner: &RunnerInfo, token: TokenHash, options: &PairOptions) -> Result<Self, ClaimRefusal> {
        let control = &core.server_services().control;
        let list = ConversationList::of(core).store();
        let owner = core.user().clone();
        if options.replace.is_none() {
            // The routing row comes before the record: a device is never one no
            // request reaches.
            list.pair_device(id.clone(), options.ephemeral).await?;
            let new = NewDevice {
                name: Some(runner.name.clone()),
                platform: Some(runner.platform),
                restricted: options.restricted,
                ..NewDevice::default()
            };
            let written = async {
                control.record_device_owner(id.clone(), owner, Some(token)).await?;
                core.store().add_device(id.clone(), new).await
            };
            return match written.await {
                Ok(device) => Ok(Self { device, new: true, earlier: None }),
                Err(error) => {
                    undo_new(core, id).await?;
                    Err(error.into())
                }
            };
        }
        // Read again under the gate: a removal may have come first.
        if list.device(id.clone()).await?.is_some_and(|row| row.origin != DeviceOrigin::Paired) {
            return Err(ClaimRefusal::DeviceManaged);
        }
        let device = core.store().device(id.clone()).await?.ok_or(ClaimRefusal::DeviceNotFound)?;
        let earlier = control.device_token(id.clone()).await?;
        control.rotate_device_token(id.clone(), owner, token).await?;
        Ok(Self { device, new: false, earlier })
    }

    /// Puts everything back as it was before the claim.
    async fn undo(self, core: &Rc<Core>) -> Result<(), StorageError> {
        let id = self.device.id;
        if self.new {
            return undo_new(core, &id).await;
        }
        if let Some(earlier) = self.earlier {
            let control = &core.server_services().control;
            control.rotate_device_token(id, core.user().clone(), earlier).await?;
        }
        Ok(())
    }
}

/// Removes what was written of a new device.
async fn undo_new(core: &Core, id: &DeviceId) -> Result<(), StorageError> {
    core.store().delete_device(id.clone()).await?;
    core.server_services().control.forget_device_owner(id.clone()).await?;
    ConversationList::of(core).store().unpair_device(id.clone()).await
}

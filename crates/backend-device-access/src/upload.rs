//! One admitted write from Files. The HTTP edge spends the ticket on the
//! shard thread, next to the reservation, before any device wait. The shard
//! owns the task even if the first request vanishes. Only an active attempt
//! gets a pipe; only the original task can authorize publication.
//!
//!     page --- POST, GET, finish, DELETE ---> shard --- grant ---> runner
//!       |                                       ^                   |
//!       +----- PATCH ---> resumable sink -------|-----------------> stage
//!       +----- direct channel ------------------|----------------->  |
//!                                               +---- position ------+

use std::{cell::{Cell, RefCell}, collections::HashMap, future::Future, rc::Rc};

use jush_device_interface::DeviceErrorKind;
use jush_runner_client::{FileUpload, UploadPipe};
use jush_runner_protocol::{direct::{ChannelError, ChannelErrorCode}, wire::RECONNECT_FOR};
use jush_web_api_protocol::{
    files::{StartUpload, UploadState, UploadWindow},
    ids::{ConversationId, DeviceId}, sessions::SessionId,
};
use tokio::{sync::{oneshot, watch}, time::{Instant, sleep_until}};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;
use uuid::Uuid;

use crate::{
    DeviceShard,
    access::{DeviceAccessError, Refusal, Waits},
    transfer::{OpenTransfer, bind_to},
};

#[derive(Default)]
pub(crate) struct Uploads(RefCell<HashMap<Uuid, Rc<Record>>>);

struct Record {
    key: UploadKey,
    /// None when DELETE spent the ticket before the opening POST.
    start: Option<StartUpload>,
    file: FileUpload,
    expires: Cell<Option<Instant>>,
}

#[derive(PartialEq, Eq)]
pub struct UploadKey {
    pub ticket: Uuid,
    pub session: SessionId,
    pub conversation: ConversationId,
    pub device: DeviceId,
}

pub enum UploadAction {
    Start(StartUpload),
    Status,
    Window(UploadWindow),
    Finish,
    Cancel,
}

pub enum UploadAnswer {
    State(watch::Receiver<UploadState>),
    Conflict(UploadState),
    Window(UploadPipe, watch::Receiver<UploadState>),
}

/// The legacy PUT owns the only attempt. Dropping `finish` without
/// sending it means the HTTP body never ended cleanly.
pub struct LegacyUpload {
    pub input: Option<UploadPipe>,
    pub finish: oneshot::Sender<()>,
    pub state: watch::Receiver<UploadState>,
}

impl dyn DeviceShard + '_ {
    pub async fn upload_request(
        &self, mut key: UploadKey, action: UploadAction, claim: impl FnOnce(&SessionId, Uuid) -> bool,
        signed_out: impl Future<Output = ()> + 'static,
    ) -> Result<UploadAnswer, DeviceAccessError> {
        key.conversation = self.owned_conversation(&key.conversation).await?.id;
        let mut table = self.conversations().uploads.0.borrow_mut();
        if let Some(record) = table.get(&key.ticket) {
            if key != record.key { return Ok(UploadAnswer::Conflict(UploadState::Unknown)); }
            if record.expires.get().is_some_and(|until| until <= Instant::now()) {
                return Ok(unknown());
            }
            let file = &record.file;
            let state = file.status();
            let current = state.borrow().clone();
            match action {
                UploadAction::Start(start) if record.start.as_ref().is_some_and(|held| *held != start) => {
                    return Ok(UploadAnswer::Conflict(current));
                }
                UploadAction::Window(window) => {
                    // The page may be ahead of this snapshot on a direct
                    // channel. The stage, not the snapshot, fences attempts.
                    if !matches!(current, UploadState::Receiving { .. }) || file.cancellation().is_cancelled() {
                        return Ok(UploadAnswer::Conflict(current));
                    }
                    let input = file.window(Some(window))?;
                    return Ok(UploadAnswer::Window(input, state));
                }
                UploadAction::Finish => match current {
                    UploadState::Opening | UploadState::Receiving { .. } => return Ok(UploadAnswer::Conflict(current)),
                    UploadState::Ready => file.finish(),
                    _ => {}
                },
                UploadAction::Cancel if !current.settled() => file.cancel(),
                _ => {}
            }
            return Ok(UploadAnswer::State(state));
        }
        let start = match action {
            UploadAction::Start(start) => Some(start),
            UploadAction::Cancel => None,
            _ => return Ok(unknown()),
        };
        if !claim(&key.session, key.ticket) { return Ok(unknown()); }
        let held = Rc::new(Record { key, start, file: FileUpload::default(), expires: Cell::new(None) });
        let state = held.file.status();
        table.insert(held.key.ticket, held.clone());
        drop(table);
        // No await separates the ownership check, the claim and the
        // registration a transition will end.
        let open = held.start.as_ref().map(|_| self.register_upload(&held.key.conversation));
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let result = match (open, &held.start) {
                (Some(Ok(open)), Some(start)) => {
                    shard.write_upload(&held.file, &held.key, &start.path, start.replace, Some(start.size), open, signed_out).await
                }
                (Some(Err(error)), _) => failed(error),
                _ => UploadState::Cancelled,
            };
            // No admission, lane or staged bytes survive just for a lookup.
            held.file.settle(result);
            let until = Instant::now() + RECONNECT_FOR;
            held.expires.set(Some(until));
            tokio::select! {
                () = shard.closed() => {}
                () = sleep_until(until) => {}
            }
            shard.conversations().uploads.0.borrow_mut().remove(&held.key.ticket);
        }.in_current_span());
        Ok(UploadAnswer::State(state))
    }

    pub async fn legacy_upload(
        &self, mut key: UploadKey, path: String, replace: bool, cancel: &CancellationToken,
        signed_out: impl Future<Output = ()> + 'static,
    ) -> Result<LegacyUpload, DeviceAccessError> {
        key.conversation = self.owned_conversation(&key.conversation).await?.id;
        let open = self.register_upload(&key.conversation)?;
        let file = Rc::new(FileUpload::default());
        let mut state = file.status();
        let (finish, request) = oneshot::channel();
        let owner = file.clone();
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let work = shard.write_upload(&owner, &key, &path, replace, None, open, signed_out);
            tokio::pin!(work);
            let result = tokio::select! {
                result = &mut work => result,
                end = request => {
                    if end.is_ok() { owner.finish(); } else { owner.cancel(); }
                    work.await
                }
            };
            owner.settle(result);
        }.in_current_span());
        let receiving = tokio::select! {
            () = cancel.cancelled() => return Err(DeviceAccessError::Cancelled),
            first = state.wait_for(|state| *state != UploadState::Opening) => {
                first.is_ok_and(|state| matches!(*state, UploadState::Receiving { .. }))
            }
        };
        let input = receiving.then(|| file.window(None)).transpose()?;
        Ok(LegacyUpload { input, finish, state })
    }

    fn register_upload(&self, conversation: &ConversationId) -> Result<OpenTransfer, DeviceAccessError> {
        Ok(self.conversations().slot(conversation).transfers.open().map_err(|_| Refusal::Busy)?)
    }

    async fn write_upload(
        &self, file: &FileUpload, key: &UploadKey, path: &str, replace: bool, size: Option<u64>,
        open: OpenTransfer, signed_out: impl Future<Output = ()>,
    ) -> UploadState {
        let ended = &open.ended;
        let work = async {
            let waits = Waits::until_ended(file.cancellation(), ended);
            let admitted = self.admit_device(&key.conversation, None, waits).await?;
            admitted.device.require_device(&key.device)?;
            bind_to(&open, &admitted)?;
            let upload = async {
                if ended.is_cancelled() || file.cancellation().is_cancelled() { return Err(DeviceAccessError::Cancelled); }
                let path = admitted.device.path(path);
                admitted.device.device.upload_file(
                    file, path, replace, size, key.ticket.simple().to_string(), key.session.as_str(), ended,
                ).await?;
                Ok::<_, DeviceAccessError>(())
            };
            match &admitted.borrowed {
                Some(binding) => while_live(ended, binding.cancelled(), upload).await,
                None => upload.await,
            }
        };
        match while_live(ended, signed_out, work).await {
            Ok(()) => UploadState::Published,
            Err(DeviceAccessError::Device(error)) if error.code() == Some("cancelled") => UploadState::Cancelled,
            Err(DeviceAccessError::Device(error)) if matches!(error.kind, DeviceErrorKind::Failed { .. }) => {
                UploadState::Failed { error: ChannelError::write(error.code(), error.message.clone()) }
            }
            Err(_) if file.granted() => UploadState::Unknown,
            Err(_) if ended.is_cancelled() || file.cancellation().is_cancelled() => UploadState::Cancelled,
            Err(error) => failed(error),
        }
    }
}

/// Poll revocation in the task that can issue the grant, before polling
/// that work. A separate task might still be queued after sign-out. Let
/// the work report a result that already won the race.
async fn while_live<T>(
    ended: &CancellationToken, revoked: impl Future<Output = ()>, work: impl Future<Output = T>,
) -> T {
    tokio::pin!(work);
    tokio::select! {
        biased;
        () = revoked => {
            ended.cancel();
            work.await
        }
        result = &mut work => result,
    }
}

fn unknown() -> UploadAnswer {
    UploadAnswer::State(watch::channel(UploadState::Unknown).1)
}

fn failed(error: DeviceAccessError) -> UploadState {
    let (_, status) = error.code();
    let message = if status == 500 { "The device could not start the upload".into() } else { error.to_string() };
    UploadState::Failed { error: ChannelError::new(ChannelErrorCode::DeviceOperationFailed, status, message) }
}

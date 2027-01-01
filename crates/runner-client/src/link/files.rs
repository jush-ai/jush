//! An accepted file request outlives the socket, never the session. On
//! rejoin, check the old ID. A missing start is a failure, not another
//! start. A result that crossed the break precedes the check's answer in
//! the runner's ordered backlog.

use super::*;
use crate::{Pipe, PipeFailure, PipeWriter};
use jush_runner_protocol::direct::{UploadState, UploadWindow};

#[derive(Default)]
pub(crate) struct FileRequests(RefCell<HashMap<String, Request>>);

struct Request {
    waiting: Option<Waiting>,
    pipe: Option<Pipe>,
    attempt: u64,
    recovery: wire::Recovery,
    ready: watch::Sender<Option<(WeakLink, u64)>>,
    granted: Rc<Cell<bool>>,
    progress: Option<watch::Sender<UploadState>>,
}

impl Request {
    fn fail(self, reason: &str) {
        if let Some(pipe) = self.pipe {
            pipe.fail(reason);
        }
        if let Some(waiting) = self.waiting {
            let error = if self.granted.get() {
                DeviceError::interrupted("The device may have saved the file, but its result is unknown")
            } else {
                DeviceError::offline(reason)
            };
            let _ = waiting.answer.send(Err(error));
        }
    }
}

struct Outstanding {
    session: DeviceSession,
    id: String,
}

impl Drop for Outstanding {
    fn drop(&mut self) {
        if let Some(request) = self.session.files().0.borrow_mut().remove(&self.id) {
            if request.waiting.is_some() || request.pipe.as_ref().is_some_and(|pipe| !pipe.delivered()) {
                let _ = self.session.send(&Inbound::FileCancel { id: self.id.clone() });
                request.fail("file transfer ended");
            }
        }
    }
}

impl FileRequests {
    pub fn end(&self, reason: &str, session: Option<&DeviceSession>) {
        for (id, request) in self.0.take() {
            if let Some(session) = session {
                // The same runner may still be waiting for publication. A
                // replacement session, in contrast, never owns these IDs.
                let _ = session.send(&Inbound::FileCancel { id });
            }
            request.fail(reason);
        }
    }

    pub fn disconnected(&self) {
        for request in self.0.borrow().values() {
            request.recovery.lost();
            request.ready.send_replace(None);
        }
    }

    pub fn check(&self, link: &Link) {
        for (id, request) in self.0.borrow_mut().iter_mut() {
            request.attempt += 1;
            link.post(&Inbound::FileCheck { id: id.clone(), attempt: request.attempt });
        }
    }

    pub(super) fn status(&self, link: &Link, id: String, attempt: u64, state: wire::FileState) {
        let mut files = self.0.borrow_mut();
        let Some(request) = files.get_mut(&id) else { return };
        if request.attempt != attempt { return }
        // A completed read can leave its reader draining locally. A missing
        // start only contradicts an answer that has not yet arrived.
        if !request.recovery.joined() || (state == wire::FileState::Missing && request.waiting.is_some()) {
            if let Some(request) = files.remove(&id) {
                request.fail("the device did not keep the file transfer");
            }
        } else if state == wire::FileState::Ready
            && matches!(request.waiting.as_ref().map(|w| w.expected), Some(Expected::Fs("writeFile")))
        {
            if !request.granted.get() && let Some(progress) = &request.progress {
                progress.send_if_modified(|state| {
                    if matches!(state, UploadState::Opening | UploadState::Receiving { .. }) {
                        *state = UploadState::Ready;
                        true
                    } else { false }
                });
            }
            request.ready.send_replace(Some((link.downgrade(), attempt)));
        }
    }

    pub(super) fn position(&self, id: &str, offset: u64) {
        let files = self.0.borrow();
        if let Some(progress) = files.get(id).and_then(|request| request.progress.as_ref()) {
            progress.send_if_modified(|state| {
                if matches!(state, UploadState::Opening) || matches!(state, UploadState::Receiving { offset: at } if *at < offset) {
                    *state = UploadState::Receiving { offset };
                    true
                } else { false }
            });
        }
    }

    pub(super) fn take(&self, id: &str) -> Option<Waiting> {
        let mut files = self.0.borrow_mut();
        let request = files.get_mut(id)?;
        if !request.recovery.joined() {
            files.remove(id)?.fail("the file transfer expired");
            return None;
        }
        request.waiting.take()
    }
}

impl Link {
    pub(super) async fn file_request(
        &self, message: &Inbound, expected: Expected, cancel: Option<&CancellationToken>, upload: Option<&FileUpload>,
    ) -> Result<Answer, DeviceError> {
        let id = message.transfer_id().expect("a registered file request").to_owned();
        let session = self.0.session.clone();
        let pipe = match message {
            Inbound::FsReadFile { output, .. } => Some(self.pipes().pipe(&output.id).ok_or_else(|| {
                DeviceError::interrupted("the file pipe ended before the request")
            })?),
            _ => None,
        };
        let (ready, mut grants) = watch::channel(None);
        let (answer, mut answered) = oneshot::channel();
        let recovery = wire::Recovery::default();
        session.files().0.borrow_mut().insert(id.clone(), Request {
            waiting: Some(Waiting { expected, answer }), pipe: pipe.clone(),
            recovery: recovery.clone(), attempt: 0, ready,
            granted: upload.map(|upload| upload.granted.clone()).unwrap_or_default(),
            progress: upload.map(|upload| upload.state.clone()),
        });
        let outstanding = Outstanding { session: session.clone(), id: id.clone() };
        self.send(message)?;
        if let Some(upload) = upload {
            upload.endpoint.replace(Some(Endpoint {
                id: id.clone(), session: session.clone(), pipes: self.pipes().clone(), device: self.device().to_owned(),
            }));
        }
        let deadline = recovery.clone();
        let stop = async move {
            let canceled = async {
                match cancel {
                    Some(cancel) => cancel.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = canceled => "the file transfer was canceled",
                () = deadline.expired() => "the file transfer expired",
                () = async {
                    match upload {
                        Some(upload) => upload.idle().await,
                        None => std::future::pending().await,
                    }
                } => "the upload stalled",
            }
        };
        tokio::pin!(stop);
        let mut deleting = false;
        let answer = loop {
            tokio::select! {
                biased;
                result = &mut answered => break result.map_err(|_| self.offline())??,
                reason = &mut stop => {
                    if let Some(request) = session.files().0.borrow_mut().remove(&id) {
                        request.fail(reason);
                        let _ = session.send(&Inbound::FileCancel { id: id.clone() });
                    }
                    return answered.await.map_err(|_| self.offline())?;
                }
                () = async {
                    match upload {
                        Some(upload) => upload.cancel.cancelled().await,
                        None => std::future::pending().await,
                    }
                }, if !deleting => {
                    // A user cancellation that races a grant needs the
                    // runner's actual result. A revoked admission above
                    // never waits for the device to come back.
                    deleting = true;
                    let granted = session.files().0.borrow().get(&id).is_some_and(|request| request.granted.get());
                    if !granted { return Err(DeviceError::failed(Some("cancelled".into()), "the upload was cancelled")); }
                    session.send(&Inbound::FileCancel { id: id.clone() })?;
                }
                changed = async {
                    if let Some(upload) = upload { upload.finish.cancelled().await; }
                    grants.changed().await
                }, if !deleting => {
                    changed.map_err(|_| self.offline())?;
                    // Poll only under the caller's live admission and its
                    // cancellation branch. Never queue a grant for a later link.
                    let Some((link, attempt)) = grants.borrow().clone() else { continue };
                    if let Some(link) = link.upgrade()
                        && let Some(request) = session.files().0.borrow_mut().get_mut(&id)
                        && request.attempt == attempt && request.recovery.joined()
                        && link.send(&Inbound::FilePublish { id: id.clone(), attempt }).is_ok()
                    {
                        request.granted.set(true);
                        if let Some(progress) = &request.progress {
                            progress.send_replace(UploadState::Publishing);
                        }
                    }
                }
            }
        };
        if let Some(pipe) = pipe {
            // The HTTP edge owns the Send reader. The shard keeps the
            // registration until the reader reaches EOF or is dropped.
            session.follow_file(async move {
                let _held = outstanding;
                tokio::select! {
                    _ = pipe.done() => {}
                    () = recovery.expired() => pipe.fail("the file transfer expired"),
                }
            });
        }
        Ok(answer)
    }
}

/// One admitted upload. The shard holds this across page requests. A
/// status reader owns only a snapshot, not the device session or gate.
pub struct FileUpload {
    endpoint: RefCell<Option<Endpoint>>,
    state: watch::Sender<UploadState>,
    finish: CancellationToken,
    granted: Rc<Cell<bool>>,
    cancel: CancellationToken,
    settled: CancellationToken,
}

struct Endpoint {
    id: String,
    device: String,
    session: DeviceSession,
    pipes: crate::Pipes,
}

/// The edge receives only the sending end of this attempt, never a grant
/// to write or publish the file.
pub struct UploadPipe {
    pub writer: PipeWriter,
    pub received: futures_util::future::BoxFuture<'static, Result<(), PipeFailure>>,
}

impl Default for FileUpload {
    fn default() -> Self {
        Self {
            endpoint: RefCell::default(), state: watch::Sender::new(UploadState::Opening),
            finish: CancellationToken::new(), granted: Rc::default(),
            cancel: CancellationToken::new(), settled: CancellationToken::new(),
        }
    }
}

impl FileUpload {
    pub fn status(&self) -> watch::Receiver<UploadState> { self.state.subscribe() }

    /// A page's intent can be accepted while control is away. Only a
    /// grant sent on a live link makes a missing outcome ambiguous.
    pub fn granted(&self) -> bool { self.granted.get() }

    pub fn finish(&self) {
        self.finish.cancel();
        if matches!(*self.state.borrow(), UploadState::Ready) {
            self.state.send_replace(UploadState::Publishing);
        }
    }

    /// Polls and failed attempts don't buy time. Publication and device
    /// admission have their own lifetimes, independent of browser input.
    async fn idle(&self) {
        let mut state = self.status();
        loop {
            let waiting = matches!(*state.borrow_and_update(), UploadState::Receiving { .. } | UploadState::Ready);
            if waiting {
                if tokio::time::timeout(jush_runner_protocol::direct::TRANSFER_IDLE, state.changed()).await.is_err() {
                    return;
                }
            } else if state.changed().await.is_err() { return; }
        }
    }

    pub fn cancel(&self) { self.cancel.cancel(); }

    pub fn cancellation(&self) -> &CancellationToken { &self.cancel }

    pub fn settle(&self, state: UploadState) {
        self.endpoint.take();
        self.settled.cancel();
        self.state.send_replace(state);
    }

    pub fn window(&self, window: Option<UploadWindow>) -> Result<UploadPipe, DeviceError> {
        let held = self.endpoint.borrow();
        let gone = || DeviceError::interrupted("the upload is no longer receiving bytes");
        let end = held.as_ref().ok_or_else(gone)?;
        if self.cancel.is_cancelled() || self.finish.is_cancelled()
            || !matches!(*self.state.borrow(), UploadState::Receiving { .. })
            || !end.session.files().0.borrow().get(&end.id).is_some_and(|request| request.waiting.is_some())
        { return Err(gone()); }
        let pipe = end.pipes.upload(&end.device);
        let writer = pipe.writer().map_err(|_| gone())?;
        let input = pipe.bind_sink(&end.session).map_err(DeviceError::interrupted)?;
        // An attach is harmless if this start was lost: it cannot create a
        // stage. The original session orders it ahead of its settlement.
        end.session.send(&Inbound::FileWindow { id: end.id.clone(), window, input })?;
        let received = Box::pin(pipe.done());
        let settled = self.settled.clone();
        end.session.follow_file(async move {
            tokio::select! {
                _ = pipe.done() => {}
                () = settled.cancelled() => pipe.fail("the upload ended"),
            }
        });
        Ok(UploadPipe { writer, received })
    }
}

impl Link {
    pub(crate) async fn upload(
        &self, upload: &FileUpload, path: String, cwd: String, replace: bool, size: Option<u64>,
        ticket: String, sign_in: &str, ended: &CancellationToken,
    ) -> Result<(), DeviceError> {
        let peers = if size.is_some() {
            let state = self.0.state.borrow();
            state.files_peers.iter().filter(|(id, owner)| {
                owner.sign_in == sign_in && !owner.active.is_cancelled()
                    && state.direct_peers.get(*id).is_some_and(|lane| !lane.is_closed())
            }).map(|(id, _)| id.clone()).collect()
        } else { Vec::new() };
        let message = Inbound::FsUpload {
            id: uuid::Uuid::new_v4().simple().to_string(), path, cwd, size, ticket, peers,
            exists: if replace { wire::WriteExists::Replace } else { wire::WriteExists::Refuse },
        };
        self.file_request(&message, Expected::Fs("writeFile"), Some(ended), Some(upload)).await?;
        Ok(())
    }
}

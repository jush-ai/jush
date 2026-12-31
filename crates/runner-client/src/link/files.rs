//! An accepted file request outlives the socket, never the session. On
//! rejoin, check the old ID. A missing start is a failure, not another
//! start. A result that crossed the break precedes the check's answer in
//! the runner's ordered backlog.

use super::*;
use crate::Pipe;

#[derive(Default)]
pub(crate) struct FileRequests(RefCell<HashMap<String, Request>>);

struct Request {
    waiting: Option<Waiting>,
    pipe: Option<Pipe>,
    attempt: u64,
    recovery: wire::Recovery,
    ready: watch::Sender<Option<(WeakLink, u64)>>,
    granted: bool,
}

impl Request {
    fn fail(self, reason: &str) {
        if let Some(pipe) = self.pipe {
            pipe.fail(reason);
        }
        if let Some(waiting) = self.waiting {
            let error = if self.granted {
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
            request.ready.send_replace(Some((link.downgrade(), attempt)));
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
        &self, message: &Inbound, expected: Expected, cancel: Option<&CancellationToken>,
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
            recovery: recovery.clone(), attempt: 0, ready, granted: false,
        });
        let outstanding = Outstanding { session: session.clone(), id: id.clone() };
        self.send(message)?;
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
            }
        };
        tokio::pin!(stop);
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
                changed = grants.changed() => {
                    changed.map_err(|_| self.offline())?;
                    // Poll only under the caller's live admission and its
                    // cancellation branch. Never queue a grant for a later link.
                    let Some((link, attempt)) = grants.borrow().clone() else { continue };
                    if let Some(link) = link.upgrade()
                        && let Some(request) = session.files().0.borrow_mut().get_mut(&id)
                        && request.attempt == attempt && request.recovery.joined()
                        && link.send(&Inbound::FilePublish { id: id.clone(), attempt }).is_ok()
                    {
                        request.granted = true;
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

//! File work that outlives its connection. A registration exists before
//! the link acknowledges its start. Its answer enters the session queue
//! before it disappears, so checking a lost request never repeats it.

use std::{collections::HashMap, io, sync::{Arc, Mutex}};

use jush_runner_process::pipes::Reports;
use jush_runner_protocol::wire::{self, FileState};
use tokio::sync::{mpsc, oneshot};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

#[derive(Clone)]
pub(super) enum Replies {
    Connection(mpsc::UnboundedSender<wire::Frame>),
    Session(wire::SessionSender),
}

impl Reports for Replies {
    fn report(&self, frame: wire::Frame) -> bool {
        match self {
            Self::Connection(output) => output.report(frame),
            Self::Session(sender) => sender.push(frame),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Operations(Arc<Mutex<HashMap<String, Entry>>>);

struct Entry {
    cancel: CancellationToken,
    recovery: wire::Recovery,
    attempt: u64,
    phase: Phase,
    upload: Option<super::upload::Address>,
}

enum Phase {
    Running,
    Ready { grant: oneshot::Sender<()>, until: Option<tokio::time::Instant> },
    Publishing,
}

pub(super) struct Registration {
    operations: Operations,
    id: String,
    _expiry: AbortOnDropHandle<()>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.operations.0.lock().expect("the file table is intact").remove(&self.id);
    }
}

impl Operations {
    pub fn insert(&self, id: &str, cancel: CancellationToken) -> io::Result<Registration> {
        let mut entries = self.0.lock().expect("the file table is intact");
        if entries.contains_key(id) {
            return Err(io::Error::other("duplicate file operation"));
        }
        let recovery = wire::Recovery::default();
        entries.insert(id.to_owned(), Entry {
            cancel: cancel.clone(), recovery: recovery.clone(), attempt: 0, phase: Phase::Running, upload: None,
        });
        let expiry = tokio::spawn(async move {
            recovery.expired().await;
            cancel.cancel();
        });
        Ok(Registration { operations: self.clone(), id: id.to_owned(), _expiry: AbortOnDropHandle::new(expiry) })
    }

    pub fn upload(&self, id: &str) -> Option<super::upload::Address> {
        self.0.lock().expect("the file table is intact").get(id)
            .filter(|entry| !entry.cancel.is_cancelled()).and_then(|entry| entry.upload.clone())
    }

    pub fn direct(&self, peer: &str, ticket: &str) -> Option<super::upload::Address> {
        self.0.lock().expect("the file table is intact").values()
            .filter(|entry| !entry.cancel.is_cancelled() && entry.recovery.online())
            .filter_map(|entry| entry.upload.as_ref())
            .find(|address| address.permits(peer, ticket)).cloned()
    }

    pub fn lost(&self) {
        for entry in self.0.lock().expect("the file table is intact").values() {
            entry.recovery.lost();
        }
    }

    pub fn cancel(&self, id: &str) {
        if let Some(entry) = self.0.lock().expect("the file table is intact").get(id) {
            entry.cancel.cancel();
        }
    }

    pub fn check(&self, id: String, attempt: u64, output: &Replies) -> io::Result<()> {
        let mut entries = self.0.lock().expect("the file table is intact");
        let state = match entries.get_mut(&id) {
            Some(entry) if attempt <= entry.attempt => return Ok(()),
            Some(entry) if entry.recovery.joined() && (!entry.cancel.is_cancelled() || matches!(entry.phase, Phase::Publishing)) => {
                entry.attempt = attempt;
                match entry.phase {
                    Phase::Ready { .. } => FileState::Ready,
                    Phase::Running | Phase::Publishing => FileState::Running,
                }
            }
            _ => FileState::Missing,
        };
        status(output, id, attempt, state)
    }

    /// The publication decision is serialized with cancellation. Once this
    /// takes the grant, the task finishes the rename even if its caller goes.
    pub fn publish(&self, id: &str, attempt: u64) {
        let mut entries = self.0.lock().expect("the file table is intact");
        if let Some(entry) = entries.get_mut(id)
            && entry.attempt == attempt && !entry.cancel.is_cancelled()
            && entry.recovery.joined()
            && matches!(entry.phase, Phase::Ready { until, .. } if until.is_none_or(|at| tokio::time::Instant::now() < at))
            && let Phase::Ready { grant, .. } = std::mem::replace(&mut entry.phase, Phase::Publishing)
        {
            let _ = grant.send(());
        }
    }
}

impl Registration {
    pub fn receive(&self, address: super::upload::Address) {
        let mut entries = self.operations.0.lock().expect("the file table is intact");
        entries.get_mut(&self.id).expect("the task owns its registration").upload = Some(address);
    }

    pub fn prepare(&self, output: &Replies, until: Option<tokio::time::Instant>) -> io::Result<oneshot::Receiver<()>> {
        let (grant, granted) = oneshot::channel();
        {
            let mut entries = self.operations.0.lock().expect("the file table is intact");
            let entry = entries.get_mut(&self.id).expect("the task owns its registration");
            entry.phase = Phase::Ready { grant, until };
            status(output, self.id.clone(), entry.attempt, FileState::Ready)?;
        }
        Ok(granted)
    }

    pub async fn ready(&self, output: &Replies, cancel: &CancellationToken) -> io::Result<()> {
        let granted = self.prepare(output, None)?;
        tokio::select! {
            biased;
            result = granted => result.map_err(io::Error::other),
            () = cancel.cancelled() => Err(io::Error::other("file transfer cancelled")),
        }
    }
}

fn status(output: &Replies, id: String, attempt: u64, state: FileState) -> io::Result<()> {
    let message = wire::encode(&wire::Outbound::FileStatus { id, attempt, state }).map_err(io::Error::other)?;
    if !output.report(message) {
        return Err(io::Error::other("file transfer session ended"));
    }
    Ok(())
}

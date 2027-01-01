//! A recovery deadline belongs to a detached end, not to each connection
//! attempt. A healthy end never times out because its consumer is slow.

use jush_shared_types::BlobRef;
use sha2::{Digest, Sha256};
use tokio::{sync::watch, time::Instant};

use crate::direct::READ_BLOCK_BYTES;

#[derive(Clone)]
pub struct Recovery(watch::Sender<State>);

#[derive(Clone, Copy)]
enum State {
    Attached,
    Detached(Instant),
    Paused(Option<std::time::Duration>),
    Expired,
}

impl Default for Recovery {
    fn default() -> Self {
        Self(watch::Sender::new(State::Attached))
    }
}

impl Recovery {
    pub fn same(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }

    pub fn online(&self) -> bool {
        matches!(*self.0.borrow(), State::Attached | State::Paused(None))
    }

    pub async fn until_online(&self) {
        let mut changes = self.0.subscribe();
        let _ = changes.wait_for(|state| matches!(state, State::Attached | State::Paused(None))).await;
    }

    /// Subscribe *before* handing out a lane. Even a complete disconnect
    /// and reconnect between polls invalidates the preceding transport.
    pub fn connection(&self) -> Option<impl Future<Output = ()> + Send + 'static> {
        let mut changes = self.0.subscribe();
        if !matches!(*changes.borrow_and_update(), State::Attached | State::Paused(None)) {
            return None;
        }
        Some(async move { let _ = changes.changed().await; })
    }

    /// A deliberate checkpoint can freeze a running machine. Exclude
    /// just that interval, even if the lane was already disconnected.
    pub fn pause(&self, paused: bool) {
        self.0.send_if_modified(|state| {
            let now = Instant::now();
            *state = match (paused, *state) {
                (true, State::Attached) => State::Paused(None),
                (true, State::Detached(until)) if until > now => State::Paused(Some(until - now)),
                (true, State::Detached(_)) => State::Expired,
                (false, State::Paused(None)) => State::Attached,
                (false, State::Paused(Some(remaining))) => State::Detached(now + remaining),
                _ => return false,
            };
            true
        });
    }

    pub fn lost(&self) {
        self.0.send_if_modified(|state| {
            *state = match *state {
                State::Attached => State::Detached(Instant::now() + super::RECONNECT_FOR),
                State::Paused(None) => State::Paused(Some(super::RECONNECT_FOR)),
                _ => return false,
            };
            true
        });
    }

    /// Never let a late hello win against an expiry whose task hasn't run.
    pub fn joined(&self) -> bool {
        self.0.send_if_modified(|state| {
            *state = match *state {
                State::Detached(until) if until > Instant::now() => State::Attached,
                State::Detached(_) => State::Expired,
                State::Paused(Some(_)) => State::Paused(None),
                _ => return false,
            };
            true
        });
        matches!(*self.0.borrow(), State::Attached | State::Paused(None))
    }

    pub async fn expired(&self) {
        let mut changes = self.0.subscribe();
        loop {
            let state = *changes.borrow_and_update();
            match state {
                State::Attached | State::Paused(_) => { let _ = changes.changed().await; }
                State::Detached(until) => tokio::select! {
                    _ = changes.changed() => {}
                    () = tokio::time::sleep_until(until) => {
                        self.0.send_if_modified(|state| {
                            if !matches!(state, State::Detached(at) if *at == until) {
                                return false;
                            }
                            *state = State::Expired;
                            true
                        });
                    }
                },
                State::Expired => return,
            }
        }
    }
}

/// The digest of the block digests up to an exact byte. Finalizing a
/// snapshot must leave a partial block available to the next chunk.
#[derive(Default)]
pub struct ReadReceipt {
    blocks: Sha256,
    partial: Sha256,
    used: usize,
}

impl ReadReceipt {
    pub fn add(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let (part, rest) = bytes.split_at(bytes.len().min(READ_BLOCK_BYTES as usize - self.used));
            self.partial.update(part);
            self.used += part.len();
            if self.used == READ_BLOCK_BYTES as usize {
                self.blocks.update(self.partial.finalize_reset());
                self.used = 0;
            }
            bytes = rest;
        }
    }

    pub fn hash(&self) -> BlobRef {
        let mut blocks = self.blocks.clone();
        if self.used != 0 {
            blocks.update(self.partial.clone().finalize());
        }
        BlobRef::try_from(format!("{:x}", blocks.finalize())).expect("SHA-256 is a blob reference")
    }
}

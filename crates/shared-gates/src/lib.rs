//! Named gates that serialize work across awaits.
//!
//! - An [`ActivityGate`] admits leases and quiets for reservations.
//! - A [`SerialGate`] admits one holder at a time. Its permit can move into a
//!   task.
//! - A [`KeyedSerialGate`] keeps a serial gate for each key while anyone uses
//!   it.
//! - A [`RateWindow`] admits so many attempts of each key within a sliding
//!   window.
//!
//! Every lease, reservation and permit releases when dropped, and waiting gives
//! up its place when its future is dropped.
//!
//! # Activity gate
//!
//! A lease of an `ActivityGate` is one permit: work in progress, such as one
//! device access. A reservation takes every permit: a transition that needs the
//! gate quiet, such as a target switch.
//!
//! Entrants are served first in, first out, so a waiting reservation holds back
//! every later entrant, and trying to reserve succeeds only when nothing holds
//! the gate. The gate publishes its state as a snapshot, including when demand
//! last ended, which idle watches read.
//!
//! The crate knows no user, conversation, device or other domain.

mod activity;
mod rate;
mod serial;

pub use activity::{ActivityGate, ActivityHub, GateLease, GateState, Purpose, Reservation};
pub use rate::RateWindow;
pub use serial::{KeyedPermit, KeyedSerialGate, SerialGate, SerialPermit};

/// Retry only an idempotent handoff, never the action that produced it.
/// Don't interrupt a write in flight. A minute bounds the delay after a
/// long storage outage. The owner decides what to retry and when to quit.
pub async fn retry_handoff<T, E, F: Future<Output = Result<T, E>>>(
    closed: impl Future<Output = ()>, mut attempt: impl FnMut() -> F, failed: impl Fn(&E),
) -> Option<T> {
    use std::time::Duration;
    tokio::pin!(closed);
    let mut delay = Duration::from_secs(1);
    loop {
        match attempt().await {
            Ok(value) => return Some(value),
            Err(error) => failed(&error),
        }
        tokio::select! {
            _ = &mut closed => return None,
            _ = tokio::time::sleep(delay) => delay = (delay * 2).min(Duration::from_secs(60)),
        }
    }
}

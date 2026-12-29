//! A URL trigger's calls.
//!
//! # Who may start a run
//!
//! A `POST` starts a run when it carries the secret in one of two ways:
//!
//! - as a bearer token;
//! - signed with the secret as GitHub signs.
//!
//! Any other call is refused, and the plugin says whether for its address
//! or for its secret. The server answers both alike, so its caller cannot
//! tell which addresses exist, but not in every case: an unknown address is
//! refused before its body is read, so only a call to a known address meets
//! the limit on the body's size and the wait for a body that does not
//! finish.
//!
//! # Limits and bursts
//!
//! - A delivery ID seen in the last hour is answered as the first and starts
//!   nothing.
//! - Once the day's limit is reached, a call is answered and counted in the
//!   day's skipped run.
//! - Calls in a burst make one run: each restarts a 30-second wait, up to 2
//!   minutes from the first.
//! - A call that comes while a run of the schedule works waits for its end
//!   and joins the next one.
//!
//! Each call is kept as a value of the plugin as it is taken, until a run
//! takes it, so a closed core loses none and starts the wait again. The
//! server holds the size and rate limits.

use std::rc::Rc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use jush_plugin_interface::{PluginError, PluginPort};
use jush_shared_types::{ScheduleId, Timestamp};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

use crate::protocol::{RunCause, Trigger};
use crate::runs::{new_run_id, retry};
use crate::scheduler::{hold_back, limit_reached};
use crate::store::{self, Body, Delivery};
use crate::{CallAnswer, HookCall, State, Target, now};

/// The wait each call of a burst restarts.
const BURST_WAIT: Duration = Duration::from_secs(30);
/// The longest a burst gathers calls, from its first.
const BURST_MAX: Duration = Duration::from_secs(120);
/// How long a delivery ID is remembered.
const DELIVERY_MEMORY: Duration = Duration::from_secs(3600);

/// The headers a run's message leaves out: the secret and what proves it, and
/// those Jush's own server and the proxies and CDNs in front of it add, which
/// describe Jush, not the call.
const STRIPPED: [&str; 13] = [
    "authorization",
    "cookie",
    "x-hub-signature",
    "x-hub-signature-256",
    "host",
    "x-real-ip",
    "via",
    "forwarded",
    "cdn-loop",
    "true-client-ip",
    "x-client-ip",
    "x-cluster-client-ip",
    "x-request-start",
];
/// The prefixes of the headers proxies and CDNs add.
const STRIPPED_PREFIXES: [&str; 7] = ["x-forwarded-", "cf-", "x-amz-cf-", "fastly-", "x-vercel-", "x-azure-", "akamai-"];

/// Whether a run's message shows the header `name`, in lowercase.
fn shown_header(name: &str) -> bool {
    !STRIPPED.contains(&name) && !STRIPPED_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// A burst of a schedule's calls waiting out its quiet; its calls wait as
/// values.
pub(crate) struct Burst {
    /// Woken when a call restarts the wait.
    restarted: Rc<Notify>,
    timer: AbortOnDropHandle<()>,
}

/// The value of the header `name`, in lowercase, the first of them.
fn header<'a>(call: &'a HookCall, name: &str) -> Option<&'a str> {
    call.headers
        .iter()
        .find(|(each, _)| each == name)
        .map(|(_, value)| value.as_str())
}

fn signs(key: &[u8], parts: &[&[u8]], signature: &[u8]) -> bool {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        return false;
    };
    for part in parts {
        mac.update(part);
    }
    // `verify_slice` compares in constant time.
    mac.verify_slice(signature).is_ok()
}

/// Whether the call proves it holds `secret`.
fn verified(call: &HookCall, secret: &str) -> bool {
    if let Some(token) = header(call, "authorization").and_then(|value| value.strip_prefix("Bearer "))
        && bool::from(token.trim().as_bytes().ct_eq(secret.as_bytes()))
    {
        return true;
    }
    if let Some(signature) = header(call, "x-hub-signature-256").and_then(|value| value.strip_prefix("sha256="))
        && let Ok(signature) = hex::decode(signature.trim())
        && signs(secret.as_bytes(), &[call.body.as_bytes()], &signature)
    {
        return true;
    }
    false
}

impl State {
    /// A call of the schedule `id`'s URL, which the server found to be the
    /// user's.
    pub(crate) async fn hook_call(&self, id: &ScheduleId, call: HookCall, port: &PluginPort) -> Result<CallAnswer, PluginError> {
        // Read the secret under the same lock that rotates it. A rename
        // is no reason to refuse a delivery authenticated by this secret.
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await?.filter(|s| matches!(s.record.trigger, Trigger::Url {})) else {
            return Ok(CallAnswer::Unknown);
        };
        let Some(secret) = store::secret(port, id).await? else { return Ok(CallAnswer::Unknown) };
        if !verified(&call, &secret) { return Ok(CallAnswer::Secret) }
        let now = now();
        let delivery = header(&call, "x-github-delivery").or_else(|| header(&call, "idempotency-key")).map(str::to_owned);
        let since = now.to_jiff().checked_sub(DELIVERY_MEMORY).map(Timestamp::truncate).unwrap_or(now);
        let record = &mut stored.record;
        record.deliveries.retain(|delivery| delivery.at >= since);
        if let Some(id) = delivery {
            if record.deliveries.iter().any(|seen| seen.id == id) { return Ok(CallAnswer::Taken) }
            record.deliveries.push(Delivery { id, at: now });
        }
        let live = record.live(false, now) && record.availability(port).await? == Target::Active;
        let limited = live && limit_reached(record, now).is_some();
        if limited { hold_back(record, now, 1); }
        let gather = live && !limited && !record.working();
        let calls = if live && !limited {
            let HookCall { method, headers, body } = call;
            let headers = headers.into_iter().filter(|(name, _)| shown_header(name)).collect();
            vec![store::keep_call(port, &stored, now, method, headers, body).await?]
        } else { vec![] };
        store::commit(port, &stored, calls).await?;
        if gather { self.gather(id) }
        drop(_changing);
        if limited { self.changed(port).await }
        Ok(CallAnswer::Taken)
    }

    fn gather(&self, id: &ScheduleId) {
        let mut pending = self.pending.borrow_mut();
        let entry = pending.entry(id.clone()).or_default();
        match &entry.burst {
            Some(burst) => burst.restarted.notify_one(),
            None => {
                let restarted = Rc::new(Notify::new());
                let generation = entry.generation;
                let quiet = restarted.clone();
                let gathered = id.clone();
                let task = tokio::task::spawn_local(gather_until_quiet(
                    self.this.clone(),
                    gathered,
                    generation,
                    Instant::now(),
                    quiet,
                ));
                entry.burst = Some(Burst {
                    restarted,
                    timer: AbortOnDropHandle::new(task),
                });
            }
        }
    }

    /// A run of the schedule ended: the calls that came while it worked
    /// start the next burst.
    pub(crate) async fn run_ended(&self, port: &PluginPort, id: &ScheduleId) {
        if let Some(true) = retry(port, "read waiting calls", || store::has_calls(port, id)).await {
            self.gather(id);
        }
    }

    pub(crate) async fn resume_calls(&self, port: &PluginPort) -> Result<(), PluginError> {
        for id in store::with_calls(port).await? {
            if let Some(stored) = store::read(port, &id).await? && !stored.record.working() {
                self.gather(&id);
            }
        }
        Ok(())
    }

    /// `None` drains the last calls at a schedule's end. Only waiting
    /// calls are eligible, never those claimed by an outstanding input.
    pub(crate) async fn burst(
        &self, port: &PluginPort, id: &ScheduleId, generation: Option<u64>,
    ) -> Result<bool, PluginError> {
        let _changing = self.changing.lock().await;
        if generation.is_some_and(|generation| !self.current(id, generation)) { return Ok(false) }
        let Some(mut stored) = store::read(port, id).await? else { return Ok(false) };
        let record = &mut stored.record;
        let at = now();
        if !matches!(record.trigger, Trigger::Url {}) || !record.on(false) || record.working()
            || record.over(at) != generation.is_none() || record.availability(port).await? != Target::Active
        { return Ok(false) }
        let run = new_run_id();
        let calls = if limit_reached(record, at).is_some() {
            let calls = store::release(port, id, None).await?;
            if calls.is_empty() { return Ok(false) }
            hold_back(record, at, u32::try_from(calls.len()).unwrap_or(u32::MAX));
            calls
        } else {
            let calls = store::claim(port, id, &run).await?;
            if calls.is_empty() { return Ok(false) }
            let body = Body::Calls { prompt: record.prompt.clone(), zone: record.time_zone.clone() };
            record.start(run, RunCause::Url, at, None, body);
            calls
        };
        store::commit(port, &stored, calls).await?;
        drop(_changing);
        if stored.record.working() { self.work(id) }
        self.changed(port).await;
        Ok(true)
    }
}

async fn gather_until_quiet(
    state: std::rc::Weak<State>,
    id: ScheduleId,
    generation: u64,
    first: Instant,
    restarted: Rc<Notify>,
) {
    loop {
        let deadline = (Instant::now() + BURST_WAIT).min(first + BURST_MAX);
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => break,
            () = restarted.notified() => {}
        }
        if Instant::now() >= first + BURST_MAX {
            break;
        }
    }
    let Some(state) = state.upgrade() else {
        return;
    };
    let port = state.port().await;
    {
        let mut pending = state.pending.borrow_mut();
        let Some(entry) = pending.get_mut(&id).filter(|entry| entry.generation == generation) else {
            return;
        };
        // The timer is this task: dropping its handle would stop it at its
        // next wait, so it is let go of instead.
        if let Some(burst) = entry.burst.take() {
            drop(burst.timer.detach());
        }
    }
    retry(&port, "claim calls", || state.burst(&port, &id, Some(generation))).await;
}

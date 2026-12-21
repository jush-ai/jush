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
use crate::runs::{Admit, Fired, Payload};
use crate::scheduler::{archived, hold_back, limit_reached};
use crate::store::{self, Delivery};
use crate::{CallAnswer, HookCall, State, now};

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
        let schedule = store::read(port, id)
            .await?
            .filter(|stored| matches!(stored.record.trigger, Trigger::Url {}));
        let secret = match &schedule {
            Some(_) => store::secret(port, id).await?,
            None => None,
        };
        let (Some(schedule), Some(secret)) = (schedule, secret) else {
            return Ok(CallAnswer::Unknown);
        };
        if !verified(&call, &secret) {
            return Ok(CallAnswer::Secret);
        }
        let now = now();
        let delivery = header(&call, "x-github-delivery")
            .or_else(|| header(&call, "idempotency-key"))
            .map(str::to_owned);
        let archived = archived(port, &schedule.record.conversation).await?.unwrap_or(true);
        let since = now.to_jiff().checked_sub(DELIVERY_MEMORY).map(Timestamp::truncate).unwrap_or(now);
        let HookCall { method, headers, body } = call;
        let headers = headers.into_iter().filter(|(name, _)| shown_header(name)).collect();
        // Under the lock, the call is kept before its delivery ID: a
        // delivery sent again while it is kept is answered as the first, and
        // one whose keeping failed is taken when it is sent again.
        let (limited, gather) = {
            let _changing = self.changing.lock().await;
            let Some(mut stored) = store::read(port, id)
                .await?
                .filter(|stored| matches!(stored.record.trigger, Trigger::Url {}))
            else {
                return Ok(CallAnswer::Unknown);
            };
            let record = &mut stored.record;
            record.deliveries.retain(|delivery| delivery.at >= since);
            if let Some(delivery) = &delivery
                && record.deliveries.iter().any(|seen| seen.id == *delivery)
            {
                return Ok(CallAnswer::Taken);
            }
            // A paused schedule, one of an archived conversation, or one
            // whose end came, starts nothing, as `jush schedule run` alone
            // would; one at its daily limit counts the call in the day's
            // skipped run.
            let live = record.live(archived, now);
            let limited = live && limit_reached(record, now).is_some();
            if limited {
                hold_back(record, now, 1);
            }
            let kept = live && !limited;
            if kept {
                store::keep_call(port, id, now, method, headers, body).await?;
            }
            if let Some(delivery) = delivery {
                record.deliveries.push(Delivery { id: delivery, at: now });
            }
            store::write(port, id, record, Some(stored.revision)).await?;
            // A call while a run works waits for its end, which gathers it:
            // that end is recorded under this lock, before or after.
            (limited, kept && !record.working())
        };
        if limited {
            self.changed(port).await;
        }
        if gather {
            self.gather(id);
        }
        Ok(CallAnswer::Taken)
    }

    /// Starts the schedule's burst, or restarts its wait.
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
        match store::has_calls(port, id).await {
            Ok(true) => self.gather(id),
            Ok(false) => {}
            Err(error) => tracing::warn!(event = "schedule_calls.failed", schedule = %id, step = "run_ended", %error, "the calls waiting for a run were not read"),
        }
    }

    /// As the core opens: the calls kept waiting before it closed start
    /// their bursts again, unless a run left working takes them at its end.
    pub(crate) async fn resume_calls(&self, port: &PluginPort) {
        let ids = match store::with_calls(port).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(event = "schedule_calls.failed", step = "read_all", %error, "the calls waiting for runs were not read");
                return;
            }
        };
        for id in ids {
            match store::read(port, &id).await {
                Ok(Some(stored)) if stored.record.working() => {}
                Ok(Some(_)) => self.gather(&id),
                // Calls of a schedule that is gone go with it.
                Ok(None) => {
                    if let Err(error) = store::drop_calls(port, &id).await {
                        tracing::warn!(event = "schedule_calls.failed", schedule = %id, step = "drop", %error, "the calls of a deleted schedule stay");
                    }
                }
                Err(error) => tracing::warn!(event = "schedule_calls.failed", schedule = %id, step = "keep", %error, "the calls waiting for a run stay"),
            }
        }
    }
}

/// Waits until the burst of the schedule `id` is quiet for 30 seconds,
/// or 2 minutes passed since its first call, and fires one run with every
/// call waiting, unless the schedule was paused, its trigger changed or it
/// was deleted since `generation`.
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
    let live = match store::read(&port, &id).await {
        Ok(Some(stored)) => {
            let archived = archived(&port, &stored.record.conversation).await.ok().flatten().unwrap_or(true);
            stored.record.live(archived, now()) && matches!(stored.record.trigger, Trigger::Url {})
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(event = "schedule_url_run.deferred", schedule = %id, step = "read_schedule", %error, "a URL's calls started no run yet");
            return;
        }
    };
    if !live {
        return;
    }
    let calls = match store::take_calls(&port, &id).await {
        Ok(calls) => calls,
        Err(error) => {
            tracing::warn!(event = "schedule_url_run.deferred", schedule = %id, step = "take_calls", %error, "a URL's calls started no run yet");
            return;
        }
    };
    // A pause or an edit while the calls were read drops them.
    if calls.is_empty() || !state.current(&id, generation) {
        return;
    }
    let fired = Fired { cause: RunCause::Url, task: None, at: now(), payload: Payload::Calls(calls) };
    // A pause since drops the calls, as it drops a burst that still waits.
    state.fire(&port, &id, fired, |fresh| Admit::when(!fresh.paused)).await;
}

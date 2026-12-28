//! A URL trigger's calls.
//!
//! # Who may start a run
//!
//! A `POST` starts a run when it carries the secret in one of two ways:
//!
//! - as a bearer token;
//! - signed with the secret as GitHub signs.
//!
//! Any other call is refused with the answer an unknown address gets. The
//! answer is the same, but not in every case: an unknown address is refused
//! before its body is read, so only a call to a known address meets the
//! limit on the body's size and the wait for a body that does not finish.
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
//! Each call is kept in the database as it is taken, with its delivery ID,
//! until a run takes it, so a restart loses none and starts the wait again. The
//! edge holds the size and rate limits.

use std::time::Duration;

use bytes::Bytes;
use jush_backend_database::schedules::{CallStatus, NewCall, Occurrence, PendingCall, StoredSchedule};
use jush_backend_database::StorageError;
use jush_backend_database::tree;
use jush_backend_device_access::access::ConversationDevice;
use jush_backend_device_access::root_of;
use jush_command_protocol::CommandCaller;
use jush_device_interface::{FileContents, Device, WhenExists, WriteOptions};
use jush_shared_types::{NodeId, ScheduleId, ScheduleRunId, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::Pending;
use crate::shard::Shard;

/// The wait each call of a burst restarts.
pub(crate) const BURST_WAIT: Duration = Duration::from_secs(30);
/// The longest a burst gathers calls, from its first.
pub(crate) const BURST_MAX: Duration = Duration::from_secs(120);
/// How long a delivery ID is remembered.
pub(crate) const DELIVERY_MEMORY: Duration = Duration::from_secs(3600);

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

/// A call of a schedule's URL as the edge received it.
#[derive(Debug, Clone)]
pub struct HookCall {
    pub method: String,
    /// Each header, its name in lowercase, in the order they came.
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

/// How a call is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookAnswer {
    /// 200: it was taken, whether or not it starts a run.
    Taken,
    /// 401: an unknown address, or a call without the secret.
    Refused,
}

/// A call as a run's message carries it: when, how, and its headers
/// without what proves the secret.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub at: Timestamp,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl From<PendingCall> for Call {
    fn from(call: PendingCall) -> Self {
        Self {
            at: call.at,
            method: call.method,
            headers: call.headers,
            body: Bytes::from(call.body),
        }
    }
}

/// A burst of a schedule's calls waiting out its quiet; its calls wait
/// in the database.
pub(super) struct Burst {
    through: i64,
    first: Instant,
    deadline: Instant,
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
pub(crate) fn verified(call: &HookCall, secret: &str) -> bool {
    if let Some(token) = header(call, "authorization").and_then(|value| value.strip_prefix("Bearer "))
        && bool::from(token.trim().as_bytes().ct_eq(secret.as_bytes()))
    {
        return true;
    }
    if let Some(signature) = header(call, "x-hub-signature-256").and_then(|value| value.strip_prefix("sha256="))
        && let Ok(signature) = hex::decode(signature.trim())
        && signs(secret.as_bytes(), &[&call.body], &signature)
    {
        return true;
    }
    false
}

impl Shard {
    /// A call of the schedule `id`'s URL, which the edge found to be the
    /// user's.
    pub async fn hook_call(&self, id: &ScheduleId, call: HookCall) -> Result<HookAnswer, StorageError> {
        let control = &self.services().control;
        let Some(sealed) = control.schedule_secret(id.clone()).await? else { return Ok(HookAnswer::Refused) };
        let now = control.now();
        if !verified(&call, &self.open_schedule_secret(id, &sealed)?) {
            return Ok(HookAnswer::Refused);
        }
        let delivery = header(&call, "x-github-delivery")
            .or_else(|| header(&call, "idempotency-key"))
            .map(str::to_owned);
        let since = now
            .to_jiff()
            .checked_sub(DELIVERY_MEMORY)
            .map(Timestamp::truncate)
            .unwrap_or(now);
        let kept = NewCall {
            at: now,
            delivery,
            method: call.method,
            headers: call.headers.into_iter().filter(|(name, _)| shown_header(name)).collect(),
            body: call.body.to_vec(),
        };
        match control.accept_call(id.clone(), sealed, kept, since, super::schedule_day).await? {
            CallStatus::Refused => return Ok(HookAnswer::Refused),
            CallStatus::Gather => self.rearm_schedules(),
            CallStatus::Held(conversation) => self.mark(jush_backend_page_sync::Part::Metadata(conversation)),
            CallStatus::Taken => {}
        }
        Ok(HookAnswer::Taken)
    }

    /// The scheduler's clock also owns the quiet period. Only seeing a
    /// later call resets it, not a page read or a retry of a failed write.
    pub(super) async fn url_due(
        &self, schedule: &StoredSchedule, through: Option<i64>, at: Timestamp,
    ) -> Result<Option<Instant>, StorageError> {
        let id = &schedule.id;
        let Some(through) = through else {
            self.drop_pending(id);
            return Ok(None);
        };
        let now = Instant::now();
        {
            let mut pending = self.schedules().pending.borrow_mut();
            let entry = pending.entry(id.clone()).or_insert_with(|| Pending::Burst(Burst {
                through, first: now, deadline: now + BURST_WAIT,
            }));
            let Pending::Burst(burst) = entry else { return Ok(None) };
            if through != burst.through {
                burst.through = through;
                burst.deadline = (now + BURST_WAIT).min(burst.first + BURST_MAX);
            }
            if burst.deadline > now { return Ok(Some(burst.deadline)) }
        }
        self.register(schedule, Occurrence::Calls { at, through }).await?;
        self.drop_pending(id);
        Ok(None)
    }

    /// Writes each call's body to `recipient`'s scratch directory on its
    /// device, never the project (`crates/runner-jobs/src/scratch.rs`), and
    /// answers each file's path, none for an empty body.
    pub(crate) async fn write_bodies(
        &self,
        conversation: &ConversationId,
        recipient: &NodeId,
        run: &ScheduleRunId,
        calls: &[Call],
    ) -> Result<Vec<Option<String>>, String> {
        if calls.iter().all(|call| call.body.is_empty()) {
            return Ok(vec![None; calls.len()]);
        }
        let record = if *recipient == root_of(conversation) {
            None
        } else {
            let node = recipient.clone();
            self.services()
                .conversations
                .read(conversation, move |connection| tree::node_record(connection, &node))
                .await
                .map_err(|error| error.to_string())?
                .flatten()
        };
        let device = record
            .as_ref()
            .and_then(|record| record.placement.as_ref())
            .and_then(|placement| placement.device.as_deref())
            .and_then(|device| DeviceId::try_from(device.to_owned()).ok());
        let folder = record
            .as_ref()
            .and_then(|record| CommandCaller::agent(record.number).scratch_folder());
        let cancel = CancellationToken::new();
        let write = async |admitted: &ConversationDevice| {
            let identity = admitted.device.identity();
            if identity.scratch_root.is_empty() {
                return Err("the device has not named its scratch directory".to_owned());
            }
            let mut scratch = identity
                .paths
                .join(&identity.scratch_root, &jush_command_protocol::scratch_name(conversation.as_str()));
            if let Some(folder) = &folder {
                scratch = identity.paths.join(&scratch, folder);
            }
            let mut written = Vec::with_capacity(calls.len());
            let short: String = run.as_str().chars().take(8).collect();
            for (index, call) in calls.iter().enumerate() {
                if call.body.is_empty() {
                    written.push(None);
                    continue;
                }
                let json = call.headers.iter().any(|(name, value)| {
                    name == "content-type" && value.to_ascii_lowercase().contains("json")
                });
                let file = format!("schedule-{short}-call-{}.{}", index + 1, if json { "json" } else { "txt" });
                let path = identity.paths.join(&scratch, &file);
                let name = admitted
                    .device
                    .fs()
                    .write_file(&path, FileContents::Bytes(call.body.clone()), WriteOptions {
                        exists: WhenExists::Rename,
                    })
                    .await
                    .map_err(|error| error.message)?;
                written.push(Some(identity.paths.join(&scratch, &name)));
            }
            Ok(written)
        };
        let written = match &device {
            Some(device) => self.device_shard().with_agent_device(conversation, device, &cancel, write).await,
            None => self.device_shard().with_device(conversation, None, &cancel, write).await,
        };
        written.map_err(|error| error.to_string())?
    }
}

/// The calls a URL takes a minute, the refused ones included; more are
/// answered 429.
///
/// Bounded because the URL is public: anyone who knows it can call, and each
/// call may start a run.
pub const CALLS_PER_MINUTE: u32 = 30;

const MINUTE: Duration = Duration::from_secs(60);

/// The client addresses whose calls of unknown URLs are counted at once;
/// past it, the address counted longest ago is forgotten.
///
/// Bounded because the callers are held in memory and anyone can add one.
const UNKNOWN_CALLERS: usize = 4096;

/// A minute's count of calls, from its first.
#[derive(Clone, Copy)]
struct Window {
    start: std::time::Instant,
    calls: u32,
}

impl Window {
    /// Counts a call at `now`; false when it is over the limit.
    fn admit(&mut self, now: std::time::Instant) -> bool {
        if now.duration_since(self.start) >= MINUTE {
            *self = Self { start: now, calls: 0 };
        }
        self.calls = self.calls.saturating_add(1);
        self.calls <= CALLS_PER_MINUTE
    }
}

/// The calls the URLs took this minute: each schedule's in a window of
/// its own, which its deletion drops; a URL no schedule has, by the
/// address it was called from, of a bounded number of addresses.
#[derive(Default)]
pub struct HookLimits(std::sync::Mutex<Limits>);

#[derive(Default)]
struct Limits {
    known: std::collections::HashMap<ScheduleId, Window>,
    unknown: std::collections::HashMap<Option<std::net::IpAddr>, Window>,
    /// The addresses of `unknown` in the order they were first counted.
    order: std::collections::VecDeque<Option<std::net::IpAddr>>,
}

impl HookLimits {
    /// Counts a call of the schedule `id`; false when it is over the limit.
    pub fn admit_known(&self, id: &ScheduleId, now: std::time::Instant) -> bool {
        let mut limits = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        limits
            .known
            .entry(id.clone())
            .or_insert(Window { start: now, calls: 0 })
            .admit(now)
    }

    /// Drops the window of the deleted schedule `id`.
    pub(crate) fn forget(&self, id: &ScheduleId) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .known
            .remove(id);
    }

    /// Counts a call of a URL no schedule has from `client`; false when
    /// it is over the limit.
    pub fn admit_unknown(&self, client: Option<std::net::IpAddr>, now: std::time::Instant) -> bool {
        let mut limits = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !limits.unknown.contains_key(&client) {
            if limits.order.len() >= UNKNOWN_CALLERS
                && let Some(oldest) = limits.order.pop_front()
            {
                limits.unknown.remove(&oldest);
            }
            limits.order.push_back(client);
        }
        limits
            .unknown
            .entry(client)
            .or_insert(Window { start: now, calls: 0 })
            .admit(now)
    }

}

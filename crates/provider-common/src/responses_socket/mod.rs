//! A session's WebSocket to a Responses endpoint, kept between its requests so
//! that each carries only what is new.
//!
//! The endpoint keeps the last response of a socket in the socket's memory,
//! `store: false` included. A request that extends what that response answered
//! names it in `previous_response_id` and sends the items after it; any other
//! sends the whole context.
//!
//! ```text
//! request 1   response.create { …, input: [everything] }
//!             <- response.completed { id: resp_1, output }
//! request 2   response.create { …, previous_response_id: resp_1,
//!                               input: [what came after the output] }
//! ```
//!
//! - `encoded`: a request's body, encoded once for either way it may go.
//! - `kept`: the socket a session keeps, the baseline its next request is
//!   compared with, and a request's events on it.
//! - `pump`: the task that owns the socket. It answers pings even between
//!   requests and checks a quiet connection only during a request.
//!
//! A provider opens the socket itself ([`crate::ProviderHttp::websocket`]),
//! with its own headers, and says how its messages are read ([`Wire`]). When a
//! request cannot go on or start on a socket, it chooses what follows: another
//! socket, or the same request over server-sent events.

mod encoded;
mod kept;
mod pump;

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures_util::stream::LocalBoxStream;
use jush_shared_types::{Clock, Timestamp};

pub use encoded::Encoded;
pub use kept::{Answer, KeptSocket, Missed, Unanswered};

use crate::{
    ProviderFailure,
    wire::{WireError, responses::Received},
};

/// The events of a request, each with the text it arrived as, until the
/// response ends or its token fires.
pub type Events = LocalBoxStream<'static, Result<Received, ProviderFailure>>;

/// Reads one message; none for a type Jush does not map.
pub type Decode = Rc<dyn Fn(&str) -> Result<Option<Received>, WireError>>;

/// How a provider's messages are read, and what its requests weighed.
#[derive(Clone)]
pub struct Wire {
    /// How failure messages name the vendor.
    pub label: &'static str,
    /// How long the endpoint may take to say anything of a request it was
    /// sent, before it counts as [`Missed::Silent`]; none for no limit.
    pub silence: Option<Duration>,
    /// How long a response may go without a message; none for no limit.
    pub idle: Option<Duration>,
    pub decode: Decode,
    /// The bytes of every request sent with it.
    pub sent: Rc<Cell<u64>>,
}

/// The provider is retrying a request the socket did not answer. A later
/// call outcome alone cannot say which transport answered it.
pub fn log_fallback() {
    tracing::info!(
        event = "responses_socket.fallback",
        "the WebSocket gave no usable answer; trying the request over server-sent events"
    );
}

/// How long an entry's requests go over server-sent events after its endpoint
/// could not take one over a WebSocket.
///
/// It is long enough that an endpoint or a network without WebSockets does not
/// cost each request a failed attempt, and short enough that a passing failure
/// does not cost the WebSocket for long.
const PAUSE: Duration = Duration::from_secs(600);

/// Whether an entry's requests keep to server-sent events for now, shared by
/// all of its sessions.
#[derive(Debug, Default)]
pub struct SocketPause(Mutex<Option<Timestamp>>);

impl SocketPause {
    pub fn is_on(&self, clock: &dyn Clock) -> bool {
        self.until().is_some_and(|until| clock.now() < until)
    }

    /// Starts the pause, or starts it anew.
    pub fn start(&self, clock: &dyn Clock) {
        *self.until() = clock.now().to_jiff().checked_add(PAUSE).ok().map(Timestamp::truncate);
    }

    fn until(&self) -> MutexGuard<'_, Option<Timestamp>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

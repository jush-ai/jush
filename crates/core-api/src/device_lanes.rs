//! The lanes on which a program starts and stops the devices of one core:
//! it opens one, `{ kind: "devices" }`, on its connection to the core, and
//! the core's calls travel on it as text messages
//! (`jush_web_api_protocol::devices::DeviceCall`).
//!
//! Several lanes may be open, as several programs drive the core or one that
//! restarts opens its lane before its old connection is gone. A call goes on
//! the newest. One whose lane closes before its answer goes again, under its
//! number, on the newest lane then open, or on the next that opens soon.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::ws::close_code;
use jush_core::{Lane, LaneClose, LaneEnd, LaneMessage, LaneReader};
use jush_web_api_protocol::devices::{DeviceCall, DeviceCallAnswer};
use tokio::sync::{Notify, mpsc, oneshot};

/// The lanes of one core on which its devices are started and stopped.
#[derive(Default)]
pub struct DeviceLanes {
    state: Mutex<State>,
    /// Notified as a lane opens, which a call that waits for one hears.
    opened: Notify,
}

#[derive(Default)]
struct State {
    /// The open lanes, oldest first.
    lanes: Vec<OpenLane>,
    /// How many lanes were opened for the core.
    opens: u64,
    /// How many calls were made in the core.
    calls: u64,
}

/// An open lane: a call sent to it is answered on the call's own channel,
/// which drops when the lane ends first.
struct OpenLane {
    number: u64,
    calls: mpsc::UnboundedSender<(DeviceCall, oneshot::Sender<Result<(), String>>)>,
}

/// Why the program did not do what a call asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallError {
    /// No lane was open, nor opened in time.
    Unreachable,
    /// The program's own failure, in its words.
    Failed(String),
}

impl DeviceLanes {
    fn state(&self) -> MutexGuard<'_, State> {
        // No section panics while it holds the lock.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the call `call` names under its number, and answers once the
    /// program did. While no lane is open, it waits for one for `wait`.
    pub(crate) async fn call(&self, call: impl FnOnce(u64) -> DeviceCall, wait: Duration) -> Result<(), CallError> {
        let call = {
            let mut state = self.state();
            state.calls += 1;
            call(state.calls)
        };
        loop {
            let deadline = tokio::time::Instant::now() + wait;
            let answer = loop {
                let opened = self.opened.notified();
                let newest = self.state().lanes.last().map(|lane| lane.calls.clone());
                if let Some(lane) = newest {
                    let (answer, answered) = oneshot::channel();
                    if lane.send((call.clone(), answer)).is_ok() {
                        break answered;
                    }
                }
                if tokio::time::timeout_at(deadline, opened).await.is_err() {
                    return Err(CallError::Unreachable);
                }
            };
            // A lane that ended without the answer: the program makes the
            // call again from its next lane.
            if let Ok(answer) = answer.await {
                return answer.map_err(CallError::Failed);
            }
        }
    }

    /// Opens a lane, which takes every new call until a newer one opens.
    pub(crate) fn claim(self: &Arc<Self>) -> Claim {
        let (sender, calls) = mpsc::unbounded_channel();
        let number = {
            let mut state = self.state();
            state.opens += 1;
            let number = state.opens;
            state.lanes.push(OpenLane { number, calls: sender });
            number
        };
        self.opened.notify_waiters();
        Claim {
            lanes: self.clone(),
            number,
            calls,
            waiting: HashMap::new(),
        }
    }
}

/// An open lane, from its claim until it ends.
pub(crate) struct Claim {
    lanes: Arc<DeviceLanes>,
    number: u64,
    calls: mpsc::UnboundedReceiver<(DeviceCall, oneshot::Sender<Result<(), String>>)>,
    /// The calls sent that the program did not answer yet, by number.
    waiting: HashMap<u64, oneshot::Sender<Result<(), String>>>,
}

impl Claim {
    /// Carries the core's calls to the program and its answers back, until
    /// the program closes the lane, its connection ends, or the core closes.
    pub(crate) async fn serve(mut self, mut lane: Lane, mut reader: LaneReader) {
        let end = loop {
            tokio::select! {
                call = self.calls.recv() => {
                    // The lanes hold the lane's sender while it is listed.
                    let Some((call, answer)) = call else {
                        break LaneEnd::Close(LaneClose { code: close_code::AWAY, reason: "core_closing" });
                    };
                    let (DeviceCall::Start { call: number, .. } | DeviceCall::Stop { call: number, .. }) = &call;
                    self.waiting.insert(*number, answer);
                    let text = serde_json::to_string(&call).expect("a call of a device is JSON");
                    if lane.send(text.into()).await.is_err() {
                        break LaneEnd::Gone;
                    }
                }
                message = reader.next() => {
                    let Some(message) = message else {
                        break LaneEnd::Gone;
                    };
                    let read = match &message {
                        LaneMessage::Text(text) => serde_json::from_str::<DeviceCallAnswer>(text).map_err(|error| error.to_string()),
                        LaneMessage::Binary(_) => Err("a binary message".to_owned()),
                    };
                    match read {
                        Ok(DeviceCallAnswer { call, error }) => {
                            if let Some(answer) = self.waiting.remove(&call) {
                                let _ = answer.send(error.map_or(Ok(()), Err));
                            }
                        }
                        Err(error) => {
                            tracing::info!(event = "device_lane.unread", %error, "a program answered a device's call in a message that does not read");
                            break LaneEnd::Close(LaneClose { code: close_code::POLICY, reason: "unexpected_message" });
                        }
                    }
                }
            }
        };
        drop(self);
        lane.end(reader, end);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // The calls that wait here hear of it as their channels drop.
        self.lanes.state().lanes.retain(|open| open.number != self.number);
    }
}

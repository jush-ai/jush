//! What a plugin tidies up once a conversation stops running, such as the
//! tabs its agents left open.
//!
//! The wait is the backend's, in memory: a device knows nothing of the
//! agents' activity, and the backend decides when it goes. A restart of the
//! backend forgets the waits; the conversation's next stop sets its wait
//! again.

use std::{cell::RefCell, collections::HashMap, time::Duration};

use jush_web_api_protocol::ids::ConversationId;
use tokio_util::sync::CancellationToken;

/// How long what was left, such as a tab the user looks at, waits before it
/// is tidied again.
const RETRY: Duration = Duration::from_secs(60);

/// Whether a round of tidying leaves something for the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tidied {
    Whole,
    /// Something stays for now and may go later.
    Left,
}

/// Each stopped conversation's wait.
#[derive(Default)]
pub struct Stops {
    waits: RefCell<HashMap<ConversationId, CancellationToken>>,
}

impl Stops {
    /// Follows `conversation`, which started (`running`) or stopped running
    /// ([`Request::ConversationRunning`](crate::Request::ConversationRunning)).
    /// A stop runs `tidy` once the conversation stayed stopped for `after`,
    /// and then every [`RETRY`] while something is left; a start ends that.
    /// The call holds a stop's wait until it ends.
    pub async fn changed(
        &self,
        conversation: &ConversationId,
        running: bool,
        after: Duration,
        mut tidy: impl AsyncFnMut() -> Tidied,
    ) {
        let wait = CancellationToken::new();
        let previous = if running {
            self.waits.borrow_mut().remove(conversation)
        } else {
            self.waits.borrow_mut().insert(conversation.clone(), wait.clone())
        };
        if let Some(previous) = previous {
            previous.cancel();
        }
        if running {
            return;
        }
        let mut delay = after;
        while wait.run_until_cancelled(tokio::time::sleep(delay)).await.is_some() {
            if tidy().await == Tidied::Whole {
                break;
            }
            delay = RETRY;
        }
        // A wait that another change replaced was cancelled; one that was
        // not is still the conversation's.
        if !wait.is_cancelled() {
            self.waits.borrow_mut().remove(conversation);
        }
    }
}

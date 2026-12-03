//! Transient retries: the agent, not the provider, retries a request that
//! failed in a way waiting can fix, for as long as a model service a
//! gateway's restart takes away for a minute or two stays away.
//!
//! A provider makes one attempt per run and reports a classified failure, so
//! the time a request spends failing, backoff, cancellation, transcript
//! safety and the reports of a retry are the same for HTTP and streaming
//! failures. The one exception is a credential's refresh after an HTTP 401.
//!
//! An attempt is retried only when everything it wrote can be unwound:
//!
//! - Reasoning is unwound.
//! - Text already streamed out is not, because a product may have posted it and
//!   a second attempt would post a second answer beside it.
//! - Tool calls completed by earlier requests stay and are not run again.

use std::time::Duration;

use jush_provider_common::{ErrorCode, ProviderFailure};

/// When and how long a failed request is retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The most time a request spends failing: from its first failure on,
    /// its waits and its attempts that wrote nothing, since an attempt that
    /// streamed reasoning before it failed was being answered meanwhile. A
    /// model service that a restart or an upstream queue takes away for a
    /// minute or two comes back within it; one that stays away longer fails
    /// the turn, whose error a person or a program sees and resumes, instead
    /// of a turn that never ends.
    pub max_failing: Duration,
    /// The cap of the random wait before the second attempt; it doubles with
    /// each retry.
    pub base_delay: Duration,
    /// The backoff ceiling: no wait is longer, and a vendor wait beyond it
    /// makes the failure terminal at once.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_failing: Duration::from_secs(3 * 60),
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    /// The wait before the request goes again after `failure` of attempt
    /// `attempt`, counted from 1, once the request has spent `failing`
    /// failing, when everything the attempt wrote can be unwound; none when
    /// it is not retried. A wait that would take the request to
    /// [`max_failing`](Self::max_failing) or past it fails it at once, as a
    /// vendor's wait beyond the ceiling does, so a policy with no time to
    /// fail retries nothing.
    pub(crate) fn retry(&self, attempt: u32, failing: Duration, failure: &ProviderFailure) -> Option<Duration> {
        let transient = matches!(
            failure.code,
            Some(ErrorCode::RateLimit | ErrorCode::Overloaded | ErrorCode::DeviceOffline)
        );
        let outlasts = failure
            .retry_after
            .is_some_and(|wait| wait > self.max_delay);
        if !transient || outlasts {
            return None;
        }
        let wait = self.delay(attempt, failure.retry_after);
        (failing + wait < self.max_failing).then_some(wait)
    }

    /// The wait after attempt `attempt` failed: random below a cap that
    /// doubles with each retry, never shorter than the vendor's when it named
    /// one, nor above the ceiling. A vendor's wait of nothing, such as
    /// `Retry-After: 0`, leaves the backoff's, so a vendor that answers at
    /// once is not asked again at once.
    pub(crate) fn delay(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        let vendor = retry_after.unwrap_or(Duration::ZERO);
        let doublings = attempt.saturating_sub(1);
        let cap = self
            .base_delay
            .saturating_mul(2_u32.saturating_pow(doublings))
            .min(self.max_delay);
        let cap_ms = u64::try_from(cap.as_millis()).unwrap_or(u64::MAX);
        let drawn = if cap_ms == 0 {
            Duration::ZERO
        } else {
            Duration::from_millis(rand::random_range(0..cap_ms))
        };
        drawn.max(vendor).min(self.max_delay)
    }
}

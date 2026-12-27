//! The user's local time, which the first request of each turn, and the first
//! after the turn resumes, starts with: the model has no clock of its own, and
//! a device's clock tells that device's zone, not the user's.
//!
//! The zone is the one the user's page last reported, which schedules and
//! history searches read too; the minute is the backend's clock. Before any
//! page reported a zone, or for one this build does not know, the block gives
//! UTC and says the user's zone is unknown, so the model does not take UTC
//! for the user's. A user who does not share their local time (Settings ›
//! Agent) has no block at all, not one in UTC: the model then asks a device's
//! clock when it needs one. The block follows the turn's input, never in the system
//! prompt, whose cache then holds across days.

use std::rc::Weak;

use futures_util::future::LocalBoxFuture;
use jiff::tz::TimeZone;
use jush_agent_tools::{ContextAnswer, ContextSource, NodeContext, SeenBlock};
use jush_shared_types::{PERSISTENT_EFFORT, Timestamp, TurnId, USER_TIME_SOURCE};

use crate::schedules::plan;
use crate::shard::Shard;

/// Interval between periodic time reminders during a long-running persistent
/// turn, keeping the model aware of elapsed time against its deadline without
/// adding a block on every tool call.
const PERSISTENT_REFRESH_SECS: i64 = 10 * 60;

/// The `user_time` context source: a block when the node's turn has none
/// since it started or last resumed, so a compaction that drops it brings
/// it again, and every ten minutes during an active persistent turn; none
/// while the user does not share their local time.
pub(crate) struct UserTime {
    pub(crate) shard: Weak<Shard>,
}

impl ContextSource for UserTime {
    fn name(&self) -> &str {
        USER_TIME_SOURCE
    }

    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        _: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>> {
        Box::pin(async move {
            let Some(shard) = self.shard.upgrade() else {
                return Ok(None);
            };
            let now = shard.services().clock.now();
            if let Some(latest) = seen.iter().rev().find(|block| block.current) {
                let persistent = !node.is_side && node.thinking_effort == Some(PERSISTENT_EFFORT);
                let elapsed = now
                    .to_jiff()
                    .duration_since(latest.created_at.to_jiff())
                    .as_secs();
                if !persistent || elapsed < PERSISTENT_REFRESH_SECS {
                    return Ok(None);
                }
            }
            let preferences = shard
                .services()
                .control
                .preferences(shard.user().clone())
                .await
                .map_err(|error| format!("the user's time zone cannot be read: {error}"))?;
            if !preferences.shares_local_time() {
                return Ok(None);
            }
            let zone = preferences.locale.map(|locale| locale.time_zone);
            Ok(Some(ContextAnswer::from(user_time(now, zone.as_deref()))))
        })
    }
}

/// The block's text for `now` in `zone`, the user's IANA zone; UTC when the
/// zone is not known.
fn user_time(now: Timestamp, zone: Option<&str>) -> String {
    let Some((name, found)) = zone.and_then(|name| Some((name, plan::zone(name).ok()?))) else {
        let utc = now.to_jiff().to_zoned(TimeZone::UTC);
        return format!(
            "Now: {} UTC; the user's time zone is not known.",
            utc.strftime("%A, %Y-%m-%d %H:%M"),
        );
    };
    let local = now.to_jiff().to_zoned(found);
    format!(
        "Now: {} in the user's time zone, {name} (UTC{}).",
        local.strftime("%A, %Y-%m-%d %H:%M"),
        local.strftime("%:z"),
    )
}

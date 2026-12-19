//! Persistent-mode instructions and per-turn time budget, delivered as an
//! append-only developer context block (`PERSISTENT_MODE_SOURCE`) so toggling
//! Persistent mode mid-conversation never mutates the leading system prompt.
//!
//! Only root nodes receive persistent-mode context; subagents never inherit or
//! run persistent turns. Within a single persistent turn, compaction resets
//! `seen`, and this source re-emits the guidance with the same original
//! `turn_started_at + budget_seconds` deadline so compaction neither drops the
//! mode nor silently extends the budget.

use futures_util::future::LocalBoxFuture;
use jiff::{SignedDuration, tz::TimeZone};
use jush_agent_tools::{ContextAnswer, ContextSource, NodeContext, SeenBlock};
use jush_shared_types::{PERSISTENT_EFFORT, PERSISTENT_MODE_SOURCE, Timestamp, TurnId};

/// Default turn time budget (24 hours) when the catalog does not advertise a
/// model-specific persistent budget.
const DEFAULT_PERSISTENT_BUDGET_SECONDS: u32 = 86_400;

/// Marker present only in retirement notices so `seen` distinguishes active
/// persistent blocks from disabled ones without extra stored metadata.
const RETIREMENT_MARKER: &str = "Persistent mode is now disabled.";

const PERSISTENT_MODE_INSTRUCTIONS: &str = "\
<persistent_mode>
Persistent mode is active for this session until a later developer message disables it.

Work thoroughly end-to-end toward the user's goal. Treat a first passing result as a starting point: check for weaknesses, test edge cases, challenge your assumptions, and verify your work before ending the turn. Before ending your turn, ask yourself what you would do next if the user simply replied \"keep going.\" If that next step would meaningfully improve, complete, or verify the requested result within scope, take it now and reassess.

Treat new user messages that arrive while you work as additive unless the user redirects, pauses, or cancels the task. After answering a mid-turn question, resume any remaining work toward the active goal. Share routine progress in concise intermediate replies; use `jush notify send` for major milestones, blockers, or decisions that need the user's attention without ending your turn.

When the only remaining work is waiting on a running background command, a subagent, or `jush schedule`, end your turn so Jush wakes you when it finishes; never wait by sleeping in loops or reasoning idly. Respect the user's scope, authorization, and any explicit time limit; do not invent unrelated work or take irreversible actions without approval.
</persistent_mode>";

/// The `persistent_mode` context source: emits append-only developer
/// instructions and turn deadlines on root persistent turns, and a short
/// retirement notice when persistent mode is turned off mid-window.
pub(crate) struct PersistentMode;

impl ContextSource for PersistentMode {
    fn name(&self) -> &str {
        PERSISTENT_MODE_SOURCE
    }

    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        _: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>> {
        Box::pin(async move {
            // Only root nodes may run persistent mode; non-root nodes (such as
            // side questions forked from a persistent root) have `active = false`
            // so any inherited active guidance receives a retirement notice
            // while fresh subagents (empty `seen`) emit nothing.
            let active = node.node == node.root && node.thinking_effort == Some(PERSISTENT_EFFORT);
            let latest = seen.last();
            let was_active = latest.is_some_and(|block| is_active(block.text));
            let instructions_visible = seen
                .iter()
                .rev()
                .take_while(|block| is_active(block.text))
                .any(|block| block.text.contains(PERSISTENT_MODE_INSTRUCTIONS));

            if !active {
                if !was_active {
                    return Ok(None);
                }
                return Ok(Some(ContextAnswer::from(format!(
                    "<persistent_mode>\n{RETIREMENT_MARKER} \
                     The previously provided persistent-mode instructions and task deadline no longer apply.\n\
                     </persistent_mode>"
                ))));
            }

            let budget_seconds = node
                .persistent_budget_seconds
                .unwrap_or(DEFAULT_PERSISTENT_BUDGET_SECONDS);
            let deadline_line = node
                .turn_started_at
                .map(|started| deadline_sentence(started, budget_seconds));

            if instructions_visible
                && let Some(last) = latest
                && is_active(last.text)
                && deadline_line
                    .as_deref()
                    .is_none_or(|line| last.text.contains(line))
            {
                return Ok(None);
            }

            let text = if instructions_visible {
                // Full instructions are still visible in this compaction
                // window; only announce the new turn's deadline.
                match deadline_line {
                    Some(line) => format!(
                        "<persistent_turn_budget>\n{line} This replaces the previous task deadline.\n</persistent_turn_budget>"
                    ),
                    None => return Ok(None),
                }
            } else {
                match deadline_line {
                    Some(line) => format!(
                        "{PERSISTENT_MODE_INSTRUCTIONS}\n\n\
                         <persistent_turn_budget>\n\
                         Use the available time budget to deliver a thoroughly verified result within scope. \
                         As the deadline approaches, wrap up cleanly, verify what is complete, and report any remaining gaps rather than rushing or cutting corners.\n\
                         {line}\n\
                         </persistent_turn_budget>"
                    ),
                    None => PERSISTENT_MODE_INSTRUCTIONS.to_owned(),
                }
            };
            Ok(Some(ContextAnswer::from(text)))
        })
    }
}

fn is_active(text: &str) -> bool {
    !text.contains(RETIREMENT_MARKER)
}

fn deadline_sentence(turn_started_at: Timestamp, budget_seconds: u32) -> String {
    let deadline = turn_started_at.to_jiff() + SignedDuration::from_secs(i64::from(budget_seconds));
    let formatted = deadline
        .to_zoned(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S UTC");
    format!("The task deadline is {formatted}.")
}

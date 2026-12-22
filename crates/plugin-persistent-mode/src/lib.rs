//! The `persistent-mode` plugin: what Jush asks of an agent that works in
//! Persistent mode, the thinking effort `persistent`. Jush's server registers
//! it; a program's process does not, and a program says itself what it wants of
//! that effort.
//!
//! - On a persistent turn, the agent reads the guidance and the turn's
//!   deadline: when the turn started and the time the model's catalog gives
//!   it. While the guidance is still visible, a new turn's block holds its
//!   deadline alone.
//! - Once Persistent mode is off, one short notice retires the guidance. A side
//!   question forked from a persistent agent gets it too, so that it stays
//!   scoped to the aside while the forked prefix stays cached.
//!
//! The blocks are appended developer messages, so turning the mode on or off
//! never changes the system prompt or an earlier block. A compaction inside a
//! turn drops the guidance; the plugin then gives it again with the same
//! deadline, so that a compaction neither ends the mode nor extends the time.
//!
//! The plugin is fixed: every user has it on.

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jiff::{SignedDuration, tz::TimeZone};
use jush_plugin_interface::{
    ContextBlockKind, ContextPlace, ContextRole, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, UserId,
};
use jush_shared_types::{PERSISTENT_EFFORT, Timestamp};

/// The plugin's id, which its blocks name as their source.
pub const PLUGIN: &str = "persistent-mode";

/// Default turn time budget (24 hours) when the catalog does not advertise a
/// model-specific persistent budget.
const DEFAULT_BUDGET_SECONDS: u32 = 86_400;

/// Marker present only in retirement notices so `seen` distinguishes active
/// persistent blocks from disabled ones without extra stored metadata.
const RETIREMENT_MARKER: &str = "Persistent mode is now disabled.";

const GUIDANCE: &str = "\
<persistent_mode>
Persistent mode is active for this session until a later developer message disables it.

Work thoroughly end-to-end toward the user's goal. Treat a first passing result as a starting point: check for weaknesses, test edge cases, challenge your assumptions, and verify your work before ending the turn. Before ending your turn, ask yourself what you would do next if the user simply replied \"keep going.\" If that next step would meaningfully improve, complete, or verify the requested result within scope, take it now and reassess.

Treat new user messages that arrive while you work as additive unless the user redirects, pauses, or cancels the task. After answering a mid-turn question, resume any remaining work toward the active goal. Share routine progress in concise intermediate replies; use `jush notify send` for major milestones, blockers, or decisions that need the user's attention without ending your turn.

When the only remaining work is waiting on a running background command, a subagent, or `jush schedule`, end your turn so Jush wakes you when it finishes; never wait by sleeping in loops or reasoning idly. Respect the user's scope, authorization, and any explicit time limit; do not invent unrelated work or take irreversible actions without approval.
</persistent_mode>";

/// The plugin's factory.
pub struct PersistentMode {
    manifest: Manifest,
}

impl PersistentMode {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Persistent Mode",
            "Tells an agent in Persistent mode how to use its time and when its turn must end.",
        );
        manifest.context = Some(ContextBlockKind { role: ContextRole::Developer, whole: true, place: ContextPlace::Turn });
        manifest.fixed = true;
        Self { manifest }
    }
}

impl Default for PersistentMode {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for PersistentMode {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance)
    }
}

struct Instance;

impl Plugin for Instance {
    fn call(&self, request: Request, _: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            let Request::Context { side, thinking_effort, turn_started_at, turn_budget_seconds, seen, .. } = request else {
                return Err(PluginError::undeclared("anything but its context"));
            };
            let active = !side && thinking_effort.as_deref() == Some(PERSISTENT_EFFORT);
            let text = if active {
                guidance(&seen, turn_started_at, turn_budget_seconds.unwrap_or(DEFAULT_BUDGET_SECONDS))
            } else {
                retirement(&seen)
            };
            Ok(Reply::Context { text, facts: None })
        })
    }
}

/// The notice that ends the guidance; none when the newest block is one, or
/// there is none.
fn retirement(seen: &[String]) -> Option<String> {
    seen.last().is_some_and(|newest| is_active(newest)).then(|| {
        format!(
            "<persistent_mode>\n{RETIREMENT_MARKER} \
             The previously provided persistent-mode instructions and task deadline no longer apply.\n\
             </persistent_mode>"
        )
    })
}

/// What an agent reads on a persistent turn that started at `started` and
/// may take `budget` seconds; none when `seen` says it all.
fn guidance(seen: &[String], started: Timestamp, budget: u32) -> Option<String> {
    let deadline = deadline_sentence(started, budget);
    let visible = seen
        .iter()
        .rev()
        .take_while(|text| is_active(text))
        .any(|text| text.contains(GUIDANCE));
    if !visible {
        return Some(format!(
            "{GUIDANCE}\n\n\
             <persistent_turn_budget>\n\
             Use the available time budget to deliver a thoroughly verified result within scope. \
             As the deadline approaches, wrap up cleanly, verify what is complete, and report any remaining gaps rather than rushing or cutting corners.\n\
             {deadline}\n\
             </persistent_turn_budget>"
        ));
    }
    if seen.last().is_some_and(|newest| newest.contains(&deadline)) {
        return None;
    }
    Some(format!(
        "<persistent_turn_budget>\n{deadline} This replaces the previous task deadline.\n</persistent_turn_budget>"
    ))
}

fn is_active(text: &str) -> bool {
    !text.contains(RETIREMENT_MARKER)
}

fn deadline_sentence(started: Timestamp, budget: u32) -> String {
    let deadline = started.to_jiff() + SignedDuration::from_secs(i64::from(budget));
    let formatted = deadline
        .to_zoned(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S UTC");
    format!("The task deadline is {formatted}.")
}

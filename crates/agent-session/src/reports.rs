//! Command reports: the commands the session's `shell` calls left running, each
//! with how it wakes the node and the task that watches it.
//!
//! The task reports the command's end once it ends, and, for a command that is
//! not a service, once when it has printed nothing for the runtime's
//! silence limit, which says it still runs. What each report says is the node's
//! to tell ([`SessionRuntime::report`]), and the session admits it as input
//! waiting for a boundary.
//!
//! [`SessionRuntime::report`]: crate::SessionRuntime::report
//!
//! The model never asks to be woken: the work it waits for wakes it, as a
//! background command or a subagent wakes Claude Code's model.
//!
//! - Every end of a command whose call returned is reported, except one the
//!   model saw in a look or caused itself with `jush shell stop`. An end report
//!   carries the output and media a result would, because a model woken by an
//!   end without its output spent one more request on a look every time.
//! - A command still running after the silence limit with no output is the one
//!   thing besides an end that wakes the node, and only once, so a hung command
//!   reaches it and a slow one that prints nothing costs it one request. The
//!   limit counts from the command's last output.
//! - A report names its command by number and the title of the call that
//!   started it, which the command's record keeps, so it reads the same
//!   whatever became of the call or the process that watched it.
//! - A command whose device's connection is away sends no silence report, since
//!   the silence is the connection's and the node could do nothing with one.
//!
//! The loss of a service opens no turn: it joins the running turn at
//! its next boundary or waits for the next turn, so a conversation left idle
//! with its dev server running is not woken, and charged a request, by every
//! upgrade that replaces its runner. A lost command that is not a
//! service still wakes its node, which may be waiting for it.
//!
//! The commands that end with the node's work, as an ended subagent's do, open
//! no turn either ([`AgentSession::end_with_work`]): a turn would start the
//! work again that just ended. Their ends wait for the turn that goes on with
//! the node, if one ever does, and their silence is not reported. Which ones
//! they are is no part of the checkpoint: who restores the node says so again.
//!
//! [`AgentSession::end_with_work`]: crate::AgentSession::end_with_work
//!
//! Reports not yet in the transcript and how each command wakes the node are
//! saved in the checkpoint, so both survive dispose and a restart.

use tracing::Instrument as _;
use std::{
    collections::HashSet,
    rc::{Rc, Weak},
    time::Duration,
};

use jush_agent_store::{CommandWatch, Watch};
use jush_device_interface::{ShellEnvironment, ShellError};
use jush_shared_types::{CommandId, ReportEvent};
use tokio_util::task::AbortOnDropHandle;

use super::{SessionShared, core::SessionCore, input::Opens};
use crate::SessionRuntime;

/// The commands the session's calls left running, in the order they were
/// left running.
#[derive(Default)]
pub(super) struct Watched {
    commands: Vec<WatchedCommand>,
    /// The commands that end with work of the node that has ended, watched or
    /// not: a command's number is never given again, so none leaves.
    ending: HashSet<CommandId>,
}

struct WatchedCommand {
    rule: CommandWatch,
    /// The task that watches it, which goes with the entry.
    task: Option<AbortOnDropHandle<()>>,
}

impl Watched {
    /// Replacing a watch moves it to the end. Keep the last occurrence in
    /// that order without searching all earlier watches for every command.
    pub(super) fn restored(saved: &[CommandWatch], interrupted: &[jush_agent_transcript::PendingCall]) -> Self {
        let mut seen = HashSet::new();
        let mut commands: Vec<_> = saved.iter().rev()
            .filter(|rule| seen.insert(&rule.command_id))
            .map(|rule| WatchedCommand { rule: rule.clone(), task: None })
            .collect();
        commands.reverse();
        for call in interrupted {
            let Some(command) = &call.command else { continue };
            if seen.insert(command) {
                // A lost service opens no turn, even if the crash came
                // before the tool could register its watch.
                let service = jush_shared_types::ShellCommand::starts_service(&call.input);
                commands.push(WatchedCommand {
                    rule: CommandWatch { command_id: command.clone(), watch: Watch::started(service) },
                    task: None,
                });
            }
        }
        Self { commands, ..Self::default() }
    }

    /// A command interrupted by shutdown needs a watch in the checkpoint
    /// but no task until the session resumes.
    pub(super) fn add(&mut self, command: CommandId, watch: Watch) {
        self.install(CommandWatch { command_id: command, watch }, None);
    }

    fn install(&mut self, rule: CommandWatch, task: Option<AbortOnDropHandle<()>>) {
        self.remove(&rule.command_id);
        self.commands.push(WatchedCommand { rule, task });
    }

    /// Has `commands` end with the node's work.
    pub(super) fn end_with_work(&mut self, commands: Vec<CommandId>) {
        self.ending.extend(commands);
    }

    /// The commands that end with the node's work.
    pub(super) fn ending(&self) -> Vec<CommandId> {
        self.ending.iter().cloned().collect()
    }

    /// Records that `command`'s silence was reported, so that only its end
    /// wakes the node from now on.
    fn silenced(&mut self, command: &CommandId) {
        if let Some(watched) = self.find(command) {
            watched.rule.watch = Watch::Silenced;
        }
    }

    /// Stops watching `command`, and its task with it.
    pub(super) fn remove(&mut self, command: &CommandId) {
        self.commands.retain(|watched| &watched.rule.command_id != command);
    }

    /// How `command` wakes the node, while it is watched.
    pub(super) fn get(&self, command: &CommandId) -> Option<Watch> {
        self.watches().find(|rule| &rule.command_id == command).map(|rule| rule.watch)
    }

    /// Whether `command` ends with the node's work.
    pub(super) fn is_ending(&self, command: &CommandId) -> bool {
        self.ending.contains(command)
    }

    /// The commands watched whose end the node waits for.
    fn awaited_now(&self) -> impl Iterator<Item = &CommandId> {
        self.watches()
            .filter(|rule| rule.watch != Watch::Service && !self.is_ending(&rule.command_id))
            .map(|rule| &rule.command_id)
    }

    /// Ends every watch and keeps the commands, as a disposed session's
    /// final checkpoint does.
    pub(super) fn stop_watching(&mut self) {
        for watched in &mut self.commands {
            watched.task = None;
        }
    }

    /// The commands watched, in the order they were left running.
    pub(super) fn commands(&self) -> Vec<CommandId> {
        self.watches().map(|rule| rule.command_id.clone()).collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// The commands watched whose end the node waits for.
    pub(super) fn awaited(&self) -> Vec<CommandId> {
        self.awaited_now().cloned().collect()
    }

    /// Whether a command is watched whose end the node waits for.
    pub(super) fn awaits(&self) -> bool {
        self.awaited_now().next().is_some()
    }

    /// Each command watched with how it wakes the node, as the checkpoint
    /// keeps it.
    pub(super) fn watches(&self) -> impl ExactSizeIterator<Item = &CommandWatch> + Clone {
        self.commands.iter().map(|watched| &watched.rule)
    }

    fn find(&mut self, command: &CommandId) -> Option<&mut WatchedCommand> {
        self.commands
            .iter_mut()
            .find(|watched| &watched.rule.command_id == command)
    }
}

/// Change the record, the call's hold and the watch without yielding to
/// Stop, the call's result or the job's exit in between.
pub(super) fn set_service(
    s: &Rc<SessionShared>, core: &mut SessionCore, environment: &dyn ShellEnvironment,
    command: &CommandId, service: bool,
) -> Result<(), ShellError> {
    let call = core.calls.values().find(|call| call.command().is_some_and(|started| &started.command == command));
    let watched = core.watched.get(command);
    if core.disposing || core.editing.is_some() || core.watched.is_ending(command)
        || (watched.is_none() && (call.is_none() || core.active_turn().is_none()))
    {
        return Err(ShellError::NotRunning(command.clone()));
    }
    // A foreground command isn't in the background just because neither
    // is a service. An explicit background request releases its wait too.
    if !environment.set_service(command, service)? && (service || watched.is_some()) {
        return Ok(());
    }
    if let Some(call) = call {
        call.hand_off(service, || environment.status(command).expect("the live command is still held"));
    }
    if service {
        core.withdraw_silence(command);
    }
    core.persist.command_kinds.push((command.clone(), service));
    let rule = CommandWatch { command_id: command.clone(), watch: Watch::started(service) };
    let task = start_watch(s, core, &rule, !service);
    core.watched.install(rule, Some(task));
    session_log!(core, info, event = "command.kind_changed", node = %core.id, %command, service,
        "a running command changed kind");
    Ok(())
}

/// Register the command and its task in the update that completes the
/// call. Stopping a turn leaves the command running, but closing a session
/// keeps only its watch.
pub(super) fn watch_running(s: &Rc<SessionShared>, core: &mut SessionCore, command: CommandId, service: bool) {
    let rule = CommandWatch { command_id: command, watch: Watch::started(service) };
    let task = (!core.disposing).then(|| start_watch(s, core, &rule, false));
    core.watched.install(rule, task);
}

/// Install the tasks in place, without looking up each command again or
/// publishing the list for every task.
pub(super) fn resume_watches(s: &Rc<SessionShared>) {
    if s.read(|core| core.disposing || core.watched.is_empty()) {
        return;
    }
    s.update(|core| {
        for index in 0..core.watched.commands.len() {
            let task = start_watch(s, core, &core.watched.commands[index].rule, false);
            core.watched.commands[index].task = Some(task);
        }
    });
}

fn start_watch(s: &Rc<SessionShared>, core: &SessionCore, rule: &CommandWatch, fresh: bool) -> AbortOnDropHandle<()> {
    let silence = s.config.silence;
    session_log!(
        core,
        info,
        event = "command_watch.started",
        node = %core.id,
        turn = core.running_turn().map(tracing::field::display),
        command = %rule.command_id,
        wakes = if rule.watch == Watch::Unreported { "end_and_silence" } else { "end" },
        silence_ms = u64::try_from(silence.as_millis()).unwrap_or(u64::MAX),
        "a command was watched for its end"
    );
    AbortOnDropHandle::new(tokio::task::spawn_local(
        watch_command(Rc::downgrade(s), rule.command_id.clone(), rule.watch, silence, fresh).instrument(s.span.clone()),
    ))
}

/// Reports `command`'s silence once, if it is not a service and has
/// not been reported, and its end once it ends; then the session no longer
/// watches it. The task holds the session only while it hands it a report.
async fn watch_command(session: Weak<SessionShared>, command: CommandId, watch: Watch, silence: Duration, mut fresh: bool) {
    let Some(s) = session.upgrade() else {
        return;
    };
    let runtime = s.runtime.clone();
    drop(s);
    let ended = runtime.command_ended(&command);
    tokio::pin!(ended);
    let mut over = false;
    if watch == Watch::Unreported {
        // A silence the node has nothing to tell of, such as a command whose
        // device is away, is looked at again after another silence.
        loop {
            let silent = next_silence(&*runtime, &command, silence, fresh);
            fresh = false;
            tokio::select! {
                biased;
                () = &mut ended => {
                    over = true;
                    break;
                }
                () = silent => {}
            }
            // A failed take-up may still be retrying. Without a live
            // command a silence timer cannot tell us that it ended.
            if runtime.quiet(&command).is_some() && report(&session, &command).await {
                if let Some(s) = session.upgrade() {
                    s.update(|core| core.watched.silenced(&command));
                }
                break;
            }
            tokio::select! {
                () = &mut ended => {
                    over = true;
                    break;
                }
                () = tokio::time::sleep(silence) => {}
            }
        }
    }
    if !over {
        ended.await;
    }
    report(&session, &command).await;
    if let Some(s) = session.upgrade() {
        // This drops the task's own handle, which aborts nothing more: the
        // task ends here, before any further await.
        s.update(|core| core.watched.remove(&command));
    }
}

/// Waits until `command` has printed nothing for `silence`.
async fn next_silence(runtime: &dyn SessionRuntime, command: &CommandId, silence: Duration, fresh: bool) {
    // A service's earlier quiet time doesn't count. Output while the
    // timer runs can move the deadline again, without waking this task.
    let mut quiet = if fresh { Duration::ZERO } else { runtime.quiet(command).unwrap_or_default() };
    while quiet < silence {
        tokio::time::sleep(silence - quiet).await;
        let Some(elapsed) = runtime.quiet(command) else { break };
        quiet = elapsed;
    }
}

/// Asks the node for `command`'s report now, and admits it as input when
/// the node has one to tell; whether it did.
async fn report(session: &Weak<SessionShared>, command: &CommandId) -> bool {
    let Some(s) = session.upgrade() else {
        return false;
    };
    if s.read(|core| core.watched.get(command)).is_none() {
        return false;
    }
    let (model, limits) = s.read(|core| (core.model.clone(), core.request_limits()));
    let runtime = s.runtime.clone();
    drop(s);
    let Some(report) = runtime.report(command, &model, limits).await else {
        return false;
    };
    let Some(s) = session.upgrade() else {
        return false;
    };
    s.update(|core| {
        // The node's work may have ended while the report was made.
        let Some(watch) = core.watched.get(command) else {
            return false;
        };
        let ending = core.watched.is_ending(command);
        let opens = match (&report.event, watch) {
            (ReportEvent::Running { .. }, _) if ending || watch != Watch::Unreported => return false,
            // Nothing waits for it.
            (ReportEvent::Lost { .. }, Watch::Service) => Opens::Nothing,
            _ if ending => Opens::Nothing,
            _ => Opens::Turn,
        };
        core.admit_report(report, opens);
        true
    })
}

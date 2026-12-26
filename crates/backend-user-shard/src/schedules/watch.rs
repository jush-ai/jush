//! Change watches.
//!
//! Every interval, the watch's command runs where the schedule's agent works,
//! as its shell would run it, through the conversation's device access: a
//! subagent's own device and directory, where it last worked once it has
//! ended, and the main agent's in the conversation's.
//!
//! The SHA-256 of its whole standard output and its exit status are compared
//! with the last ones, and its output's last 16 KB kept for the message. The
//! first run only records them, and a change fires a run.
//!
//! - A command that runs over 60 seconds is stopped and fails the check.
//! - A check a pause, an edit of the trigger or a deletion overtook is stopped,
//!   and records nothing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use jush_backend_database::schedules::{RunCause, StoredSchedule, WatchOutput};
use jush_backend_device_access::access::ConversationDevice;
use jush_backend_device_access::root_of;
use jush_backend_device_access::shells::agent_env_number;
use jush_backend_page_sync::Part;
use jush_backend_runners::device_key::device_of;
use jush_runner_client::{CommandSelection, ContextSource, EnvironmentOptions, RemoteDevice, RemoteShellEnvironment};
use jush_command_protocol::{AGENT_ENV, CommandCaller, CommandContext, Viewable};
use jush_device_interface::{
    CommandRecord, Device as _, Ending, ExecRequest, DeviceError, JobCaller, Numbers, OutputRecord, PageFeed,
    ShellEnvironment,
};
use jush_shared_types::{NodeId, Sequence, StreamKind, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::schedules::{RunNote, RunState, Trigger};
use futures_util::future::LocalBoxFuture;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::message::{CUT_BYTES, Output, last_bytes};
use super::runs::{Fired, Payload, Unrunnable};
use crate::shard::Shard;

/// How long a watch's command may run.
pub(crate) const COMMAND_TIME: Duration = Duration::from_secs(60);

/// How a check ended.
enum Checked {
    /// Its output, with the digest of the whole of its standard output.
    Output(Output, Vec<u8>),
    Unrunnable(Unrunnable),
    TimedOut,
    Failed(String),
}

/// A watch's jobs have no page that follows them.
struct NoPage(watch::Sender<bool>);

impl PageFeed for NoPage {
    fn changed(&self, _: &Rc<RefCell<CommandRecord>>) {}

    fn watching(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }
}

/// A watch's command numbers, which no one reads.
#[derive(Default)]
struct Count(Cell<u64>);

impl Numbers for Count {
    fn next(&self, _: Sequence) -> LocalBoxFuture<'_, Result<u64, DeviceError>> {
        self.0.set(self.0.get() + 1);
        let next = self.0.get();
        Box::pin(async move { Ok(next) })
    }
}

/// Holds an active-watch RPC admission entry until the watch check finishes.
struct ActiveWatchGuard {
    shard: Rc<Shard>,
    key: (ConversationId, DeviceId, NodeId, String),
}

impl Drop for ActiveWatchGuard {
    fn drop(&mut self) {
        self.shard.schedules().active_watches.borrow_mut().remove(&self.key);
    }
}

/// Runs `script` in `cwd` on `device` as `node`'s shell would, with its
/// declared `commands`, and answers its output or why there is none.
async fn run_command(
    device: RemoteDevice,
    cwd: Option<String>,
    context: CommandContext,
    agent_number: u64,
    node: NodeId,
    watch_call: String,
    commands: CommandSelection,
    script: String,
    stop: &CancellationToken,
) -> Checked {
    let source: ContextSource = Rc::new(move || {
        let context = context.clone();
        Box::pin(async move { Ok(context) })
    });
    let mut options = EnvironmentOptions::new(
        device,
        source,
        Rc::new(NoPage(watch::Sender::new(false))),
        Rc::new(Count::default()),
    );
    options
        .initial_env
        .insert(AGENT_ENV.to_owned(), agent_number.to_string());
    options.commands = Some(commands);
    let environment = RemoteShellEnvironment::new(options);
    let request = ExecRequest {
        script,
        cwd,
        caller: JobCaller {
            node,
            tool_use_id: watch_call,
            turn: None,
        },
        title: "Change watch".into(),
        service: true,
        viewable: Viewable {
            model: "none".into(),
            media_types: Some(Vec::new()),
        },
    };
    let cancel = CancellationToken::new();
    let command = match environment.start(request, cancel.clone()).await {
        Ok(command) => command,
        Err(error) => return Checked::Failed(error.to_string()),
    };
    let ended = tokio::select! {
        ended = tokio::time::timeout(COMMAND_TIME, environment.ended(&command)) => Some(ended),
        () = stop.cancelled() => None,
    };
    let checked = match ended {
        // Dropped by a pause, an edit or a deletion: what it gave is not read.
        None => Checked::Failed("the check was dropped".into()),
        Some(Err(_)) => Checked::TimedOut,
        Some(Ok(Err(error))) => Checked::Failed(error.to_string()),
        Some(Ok(Ok(Ending::Aborted))) => Checked::Failed("the command was stopped".into()),
        Some(Ok(Ok(Ending::Lost(reason)))) => Checked::Failed(reason),
        Some(Ok(Ok(Ending::Exited(exit)))) => match environment.status(&command) {
            Ok(status) => {
                let mut stdout = Vec::new();
                let mut digest = Sha256::new();
                if let Some(whole) = status.whole {
                    for record in whole.output.records() {
                        match record {
                            OutputRecord::Output(StreamKind::Stdout, bytes) => {
                                digest.update(bytes);
                                stdout.extend_from_slice(bytes);
                                if stdout.len() > 2 * CUT_BYTES {
                                    stdout = last_bytes(&stdout, CUT_BYTES);
                                }
                            }
                            // Past the 16 MB the device keeps, the middle is
                            // left out: its length stands for it.
                            OutputRecord::LeftOut(bytes) => digest.update(format!("\0left out {bytes}\0")),
                            OutputRecord::Output(..) => {}
                        }
                    }
                }
                Checked::Output(
                    Output {
                        stdout: last_bytes(&stdout, CUT_BYTES),
                        exit,
                    },
                    digest.finalize().to_vec(),
                )
            }
            Err(error) => Checked::Failed(error.to_string()),
        },
    };
    // A command over its time, or of a dropped check, is stopped, and every
    // one let go of.
    cancel.cancel();
    environment.dispose_all().await;
    checked
}

impl Shard {
    /// Whether the watch's check runs now, which the scheduler does not
    /// start again.
    pub(crate) fn schedule_checking(&self, id: &jush_shared_types::ScheduleId) -> bool {
        self.schedules()
            .pending
            .borrow()
            .get(id)
            .is_some_and(|pending| pending.check.is_some())
    }

    /// Runs the watch's check in a task of its own, which a pause, an edit
    /// of the trigger or a deletion stops; the scheduler starts it again
    /// only after it ends.
    pub(crate) fn start_watch(&self, schedule: StoredSchedule) {
        let mut pending = self.schedules().pending.borrow_mut();
        let entry = pending.entry(schedule.id.clone()).or_default();
        if entry.check.is_some() {
            return;
        }
        let generation = entry.generation;
        let stop = CancellationToken::new();
        entry.check = Some(stop.clone().drop_guard());
        drop(pending);
        let shard = self.this();
        self.tasks().spawn_local(async move {
            shard.check_watch(&schedule, generation, &stop).await;
            if shard.schedule_current(&schedule.id, generation) {
                let now = shard.services().control.now();
                shard.schedules().tried.borrow_mut().insert(schedule.id.clone(), now);
            }
            let done = {
                let mut pending = shard.schedules().pending.borrow_mut();
                pending
                    .get_mut(&schedule.id)
                    .filter(|entry| entry.generation == generation)
                    .and_then(|entry| entry.check.take())
            };
            // Its own guard: the check is over, nothing to stop.
            if let Some(done) = done {
                done.disarm();
            }
            shard.rearm_schedules();
        });
    }

    async fn check_watch(&self, schedule: &StoredSchedule, generation: u64, stop: &CancellationToken) {
        let Trigger::Change { command, .. } = &schedule.trigger else {
            return;
        };
        let control = &self.services().control;
        let checked = self.run_watch_command(schedule, command.clone(), stop).await;
        let now = control.now();
        if !self.schedule_current(&schedule.id, generation) {
            return;
        }
        let note = match checked {
            Checked::Output(output, digest) => {
                if let Err(error) = self.compare(schedule, output, digest, generation, now).await {
                    tracing::warn!(event = "schedule_watch.record_failed", schedule = %schedule.id, what = "output", %error, "a watch's output was not recorded");
                }
                return;
            }
            Checked::Unrunnable(Unrunnable::Offline(device)) => (RunState::Skipped, RunNote::Offline { device }),
            // `runnable_after_return` waited for it already.
            Checked::Unrunnable(Unrunnable::Returning { device, .. }) => (
                RunState::Skipped,
                RunNote::Offline { device: device.to_string() },
            ),
            // Its conversation is archived or gone, which keeps it from waking or deletes
            // the schedule: nothing to record.
            Checked::Unrunnable(Unrunnable::Gone) => return,
            Checked::TimedOut => (RunState::Failed, RunNote::CommandTimedOut),
            Checked::Failed(message) => (RunState::Failed, RunNote::CommandFailed { message }),
        };
        let mut run = super::runs::skipped(schedule, RunCause::Change, now, note.1);
        run.state = note.0;
        match control.insert_schedule_run(run).await {
            Ok(()) => self.mark(Part::Metadata(schedule.conversation.clone())),
            Err(error) => tracing::warn!(event = "schedule_watch.record_failed", schedule = %schedule.id, what = "run", %error, "a watch's run was not recorded"),
        }
    }

    /// Compares a check's output with the last one recorded: the first only
    /// records it, the same one moves its time, and a changed one fires a
    /// run, unless the day's limit was reached, which keeps the old one so
    /// the change fires the next day.
    async fn compare(
        &self,
        schedule: &StoredSchedule,
        output: Output,
        digest: Vec<u8>,
        generation: u64,
        now: Timestamp,
    ) -> Result<(), jush_backend_database::StorageError> {
        let control = &self.services().control;
        let record = WatchOutput {
            stdout: output.stdout.clone(),
            digest,
            exit: output.exit,
            checked_at: now,
        };
        let Some(before) = &schedule.watch else {
            return control.set_watch_output(schedule.id.clone(), Some(record)).await;
        };
        if before.digest == record.digest && before.exit == output.exit {
            return control.set_watch_output(schedule.id.clone(), Some(record)).await;
        }
        if self.limit_reached(schedule, now).await?.is_some() {
            return self.count_held_back(schedule, 1).await;
        }
        // Read anew after the wait: a change since drops this check.
        if !self.schedule_current(&schedule.id, generation) {
            return Ok(());
        }
        control.set_watch_output(schedule.id.clone(), Some(record)).await?;
        let fired = Fired {
            cause: RunCause::Change,
            task: None,
            at: now,
            payload: Payload::Change {
                before: Output {
                    stdout: before.stdout.clone(),
                    exit: before.exit,
                },
                now: output,
            },
        };
        self.fire(schedule, fired).await;
        Ok(())
    }

    fn hold_watch_rpc(
        &self,
        conversation: &ConversationId,
        device: &DeviceId,
        node: &NodeId,
        watch_call: String,
    ) -> ActiveWatchGuard {
        let key = (conversation.clone(), device.clone(), node.clone(), watch_call);
        self.schedules().active_watches.borrow_mut().insert(key.clone());
        ActiveWatchGuard { shard: self.this(), key }
    }

    /// Runs the watch's command where the schedule's agent works, as its
    /// shell would, or answers why it cannot.
    async fn run_watch_command(&self, schedule: &StoredSchedule, script: String, stop: &CancellationToken) -> Checked {
        let control = &self.services().control;
        if let Err(unrunnable) = self.runnable_after_return(schedule).await {
            return Checked::Unrunnable(unrunnable);
        }
        let failed = |error: &dyn std::fmt::Display| Checked::Failed(error.to_string());
        let root = root_of(&schedule.conversation);
        let (node, number, can_spawn, placement) = match &schedule.agent {
            None => (root.clone(), 0, true, None),
            Some(agent) => match self.schedule_agent_record(schedule).await {
                Ok(Some(record)) => (
                    agent.clone(),
                    record.number,
                    record.can_spawn_subagents,
                    record.placement,
                ),
                Ok(None) => (agent.clone(), 0, false, None),
                Err(error) => return failed(&error),
            },
        };
        let agent_number = match agent_env_number(control, &schedule.conversation, number).await {
            Ok(agent_number) => agent_number,
            Err(error) => return failed(&error),
        };
        let context = match jush_backend_runners::command_context::command_context(
            control,
            self.user(),
            &schedule.conversation,
            CommandCaller::agent(number),
        )
        .await
        {
            Ok(context) => context,
            Err(error) => return failed(&error),
        };
        let commands = match self.agent().commands_for(&root, &node, can_spawn).await {
            Ok(commands) => commands,
            Err(error) => return Checked::Failed(error),
        };
        let (_registration, selection) = match self.commands().registered(node.as_str(), &schedule.conversation) {
            Some((registration, selection)) if registration.same_commands(&commands) => {
                (registration, selection)
            }
            Some((registration, _)) => {
                let selection = match self.catalog().select(&commands) {
                    Ok(selection) => selection,
                    Err(error) => return failed(&error),
                };
                // Only a watch-only registration on a non-live node can lag
                // behind a plugin switch; live nodes are refreshed by
                // `AgentServer::adopt_toolset`.
                if self.agent().node(&root, &node).is_none() {
                    registration.replace(commands, selection);
                }
                let selection = registration.selection();
                (registration, selection)
            }
            None => {
                let selection = match self.catalog().select(&commands) {
                    Ok(selection) => selection,
                    Err(error) => return failed(&error),
                };
                let registration = self.commands().register(
                    node.as_str(),
                    &schedule.conversation,
                    commands,
                    selection,
                );
                let selection = registration.selection();
                (registration, selection)
            }
        };
        let device = placement.as_ref().and_then(|placement| placement.device.as_deref());
        let device = device.and_then(|device| DeviceId::try_from(device.to_owned()).ok());
        let cwd = placement.map(|placement| placement.directory);
        let run = async |admitted: &ConversationDevice| {
            let watch_call = format!("watch-{}", uuid::Uuid::new_v4().simple());
            let admitted_device = device_of(&admitted.device.key())
                .and_then(|id| DeviceId::try_from(id.to_owned()).ok());
            let _watch_rpc = admitted_device.as_ref().map(|device_id| {
                self.hold_watch_rpc(&schedule.conversation, device_id, &node, watch_call.clone())
            });
            run_command(
                admitted.device.clone(),
                cwd,
                context,
                agent_number,
                node.clone(),
                watch_call,
                selection,
                script,
                stop,
            )
            .await
        };
        let ran = match &device {
            Some(device) => self.device_shard().with_agent_device(&schedule.conversation, device, stop, run).await,
            None => self.device_shard().with_device(&schedule.conversation, None, stop, run).await,
        };
        ran.unwrap_or_else(|error| failed(&error))
    }
}

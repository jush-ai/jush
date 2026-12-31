//! `RemoteShellEnvironment`: the shell behind the `shell_*` tools on a device
//! reached through its runner (`crates/runner-shell/src/lib.rs`).
//!
//! Every exec is one job. The record holds two views of its output:
//!
//! - The model's view: the head while the job runs and the whole output once it
//!   ended.
//! - The pages' view, which also holds the newest output the runner sends while
//!   a page watches and the job is therefore followed
//!   (`crates/agent-server/src/server/tree/live.rs`).
//!
//! Every job starts in its node's working directory on the device, and nothing of
//! an earlier one carries over.
//!
//! A command outlives the environment: its keeper records it running before its
//! job starts, a disposed environment lets its jobs run on, and the next
//! environment of its node takes them up again
//! (`crates/runner-client/src/device_jobs.rs`).
//!
//! When a command ends, the keeper stores its whole output, and each medium
//! of one that exited or was lost as an attachment of the conversation,
//! before any result reports the end, so the result and the pages show the
//! same lines and the result names each medium's attachment.
//!
//! - The backend stores what it received when that is the whole output: each
//!   stream within its first 8 KiB and every byte received. Otherwise it reads
//!   the device's kept output once.
//! - A command lost with its connection keeps what the backend received up to
//!   the first byte it missed, followed by a line that counts the bytes lost.
//!
//! The stored output is never part of a request, so storing or removing it
//! changes no request.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use jush_command_protocol::{AGENT_ENV, CommandContext, EditKind as JobEditKind};
use jush_device_interface::{
    BinaryOutput, CommandMedium, CommandRecord, CommandSet, CommandStatus, CommandWait, DEFAULT_BINARY_LIMIT_BYTES,
    DEFAULT_OUTPUT_LIMIT_BYTES, EditedFiles, Ending, ExecRequest, Device, DeviceError, DeviceErrorKind, DeviceKey,
    JobCaller, JobDispatch, Missing, Numbers, OutputRead, OutputRecord, PageFeed, PageView, ProcessEnd, Seen,
    ShellEnvironment, ShellError, SpawnErrorKind, Streams, TakenUp, Unreachable, WholeOutput,
    binary_line,
};
use jush_runner_protocol::{
    manifest::ManifestError,
    wire::{self, JobFileChange},
};
use jush_shared_types::{
    BlobRef, CommandEnd, CommandId, EditCopies, EditKind, EditSegment, EditedFile, PathChange,
    Sequence, StreamKind,
};
use futures_util::future::LocalBoxFuture;
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    CommandCatalog, JobEnd, JobMedium, JobOutput, JobStart, RemoteDevice, RemoteJob, Withdrawal,
    device_jobs::Newest, manifest::CommandSelection,
};

/// The product's device access around one job: it holds what the device needs,
/// such as the conversation's file gate and a Cloud's admission, through the
/// job's start, output and edit publication, and refuses when the
/// conversation's device is no longer `device`. `cancel` ends its waits before
/// the job starts. While the job's start waits for its device, a paired
/// device whose runner is away, it says so through `shown`. It holds
/// `withdrawal` while the job runs, and makes the request when the device
/// leaves the conversation; the environment stops the command.
pub trait DeviceAccess {
    fn admit_job<'a>(
        &'a self,
        device: &'a DeviceKey,
        cancel: &'a CancellationToken,
        shown: &'a dyn Fn(Option<String>),
        withdrawal: Rc<Withdrawal>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn std::any::Any>, DeviceError>>;

    /// Registers a job taken up again after a restart, which runs on `device`,
    /// with the conversation, as [`admit_job`](Self::admit_job) does a new one,
    /// until the answer is dropped.
    fn hold_adopted<'a>(
        &'a self,
        device: &'a DeviceKey,
        withdrawal: Rc<Withdrawal>,
    ) -> LocalBoxFuture<'a, Option<Box<dyn std::any::Any>>>;
}

/// The durable handoff between the device and its command. Only `dispatch`
/// can authorize a start. Only a committed `keep_output` permits release.
pub trait CommandKeeper {
    fn register<'a>(
        &'a self, command: &'a CommandId, job: &'a str, request: &'a ExecRequest,
    ) -> LocalBoxFuture<'a, Result<(), DeviceError>>;

    fn dispatch<'a>(&'a self, job: &'a str) -> LocalBoxFuture<'a, Result<bool, DeviceError>>;

    /// None when shutdown left recovery to the next backend.
    fn recover<'a>(&'a self, command: &'a CommandId, job: &'a str) -> LocalBoxFuture<'a, Option<JobDispatch>>;

    fn stop<'a>(&'a self, job: &'a str) -> LocalBoxFuture<'a, bool>;

    /// The list the command's view shows of `files`: every file, each
    /// segment with its copies when they were stored.
    fn retain<'a>(
        &'a self,
        command: &'a CommandId,
        files: &'a [JobFileChange],
    ) -> LocalBoxFuture<'a, Vec<EditedFile>>;

    /// Stores each of `command`'s media whose bytes the backend has as an
    /// attachment of the conversation, the one that has its bytes already
    /// or a new one, and answers, in order, each one's id (`a12`) or why it
    /// could not store it; none for a medium whose bytes it does not have.
    /// A failure is the keeper's to log too.
    fn attach<'a>(
        &'a self,
        command: &'a CommandId,
        media: &'a [CommandMedium],
    ) -> LocalBoxFuture<'a, Vec<Option<Result<String, String>>>>;

    /// The bytes of the blob `blob` when the conversation owner's
    /// namespace holds it, so a medium it holds is not read from the device.
    fn stored_blob<'a>(&'a self, blob: &'a BlobRef) -> LocalBoxFuture<'a, Option<Bytes>>;

    /// Records that the model has seen `command`'s output as far as `seen`,
    /// in its record as running, so that a backend that starts again shows
    /// only what it has not seen
    /// (`crates/backend-database/src/command_outputs.rs`). A failure to
    /// record it is the keeper's to log.
    fn looked<'a>(&'a self, command: &'a CommandId, seen: Seen) -> LocalBoxFuture<'a, ()>;

    /// Records the command's end, `end`, with its whole output, what its
    /// result tells of its media and the title of the call that started it,
    /// in place of its record as running. False leaves the device's copy
    /// intact for the next owner.
    fn keep_output<'a>(
        &'a self,
        command: &'a CommandId,
        title: &'a str,
        end: CommandEnd,
        output: &'a WholeOutput,
        media: &'a [CommandMedium],
        detached: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, bool>;
}

/// Resolve the environment when starting a job, not when caching a shell.
/// The visible agent number can change without moving the node's scratch
/// directory, which the command context names.
pub type ContextSource = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<(CommandContext, u64), DeviceError>>>;

/// What an environment runs with.
pub struct EnvironmentOptions {
    pub device: RemoteDevice,
    /// The commands its jobs may run; none for jobs without declared
    /// commands.
    pub commands: Option<CommandSelection>,
    pub context: ContextSource,
    /// Where the pages' views of its commands go, and whether a page
    /// watches, which its jobs follow.
    pub feed: Rc<dyn PageFeed>,
    /// Where its commands' numbers come from: the conversation's
    /// sequences.
    pub numbers: Rc<dyn Numbers>,
    pub access: Option<Rc<dyn DeviceAccess>>,
    pub keeper: Option<Rc<dyn CommandKeeper>>,
    /// The budget of one status view's new output, per stream.
    pub output_limit: usize,
    /// The most of a binary final stdout a status carries.
    pub binary_limit: usize,
    /// The name of the device a call named, which the pages' views of its
    /// commands carry; none for its node's own device.
    pub named: Option<Arc<str>>,
}

impl EnvironmentOptions {
    pub fn new(
        device: RemoteDevice,
        context: ContextSource,
        feed: Rc<dyn PageFeed>,
        numbers: Rc<dyn Numbers>,
    ) -> Self {
        Self {
            device,
            commands: None,
            context,
            feed,
            numbers,
            access: None,
            keeper: None,
            output_limit: DEFAULT_OUTPUT_LIMIT_BYTES,
            binary_limit: DEFAULT_BINARY_LIMIT_BYTES,
            named: None,
        }
    }
}

/// Makes each node's environments against the catalog fixed at startup.
pub struct RemoteShellEnvironmentFactory {
    catalog: CommandCatalog,
}

impl RemoteShellEnvironmentFactory {
    pub fn new(catalog: CommandCatalog) -> Self {
        Self { catalog }
    }

    /// An environment whose jobs run `commands` on `options.device`.
    pub fn create(
        &self,
        commands: &Rc<CommandSet>,
        mut options: EnvironmentOptions,
    ) -> Result<RemoteShellEnvironment, ManifestError> {
        options.commands = Some(self.catalog.select(commands)?);
        Ok(RemoteShellEnvironment::new(options))
    }
}

/// A node's commands on a device behind a runner.
#[derive(Clone)]
pub struct RemoteShellEnvironment(Rc<Environment>);

struct Environment {
    /// What its jobs start with, without its commands, which `commands`
    /// holds.
    options: EnvironmentOptions,
    /// The manifest of its commands now, which each job pins as it starts.
    commands: RefCell<Option<CommandSelection>>,
    state: RefCell<State>,
    /// The jobs' tasks.
    tasks: TaskTracker,
    /// Cancelled when the environment lets go of its commands, which run
    /// on.
    detached: CancellationToken,
    /// Wakes waits for a recorded stop or an end. Neither waits on output.
    transitions: watch::Sender<()>,
}

#[derive(Default)]
struct State {
    records: HashMap<CommandId, Rc<RefCell<CommandRecord>>>,
    running: HashMap<CommandId, Rc<Running>>,
}

/// The two ways into the same follower. Only a start needs admission.
enum Begin {
    Start(ExecRequest),
    Adopt(JobCaller),
}

/// How a command ended and the whole output it settles with, which
/// [`CommandRecord::settle`] takes and the keeper records.
struct Settlement {
    end: CommandEnd,
    output: WholeOutput,
    binary_stdout: Option<BinaryOutput>,
    media: Vec<CommandMedium>,
    /// What the end adds to the pages' view.
    page: String,
}

impl Settlement {
    fn not_started(end: CommandEnd, reason: Option<&str>) -> Self {
        let mut output = Vec::new();
        let page = reason.map_or_else(String::new, |reason| push_reason(&mut output, reason));
        Self { end, output: WholeOutput::new(output, None), binary_stdout: None, media: Vec::new(), page }
    }
}

/// A job that ended: the job, its end as the runner reported it, and what
/// the backend received of each of its streams.
struct EndedJob<'a> {
    job: &'a RemoteJob,
    end: JobEnd,
    streams: [Received; 2],
}

/// The device can be finished before the command can publish its end.
/// Only the command record tells a reader that the result is available.
enum Progress {
    /// Stop during restore must cancel a waiting start, not a sent job.
    Recovering,
    StopIfWaiting,
    Starting,
    Following(RemoteJob),
    Saving(Option<RemoteJob>),
    Done,
}

impl Progress {
    fn job(&self) -> Option<&RemoteJob> {
        match self {
            Self::Recovering | Self::StopIfWaiting | Self::Starting | Self::Done => None,
            Self::Following(job) => Some(job),
            Self::Saving(job) => job.as_ref(),
        }
    }
}

struct Running {
    /// Stops it: an abort, or the caller's cancellation.
    stop: CancellationToken,
    progress: watch::Sender<Progress>,
    /// Asks it to stop, when its device leaves the conversation.
    withdrawal: Rc<Withdrawal>,
    /// Asks its stop to end it as lost instead of waiting for a runner that
    /// is away, which only that runner could report the stop of.
    loses_if_away: Withdrawal,
    /// The output the backend received within the streams' views, in the
    /// order it came: the whole output when neither stream went beyond.
    received: RefCell<Vec<OutputRecord>>,
}

impl Running {
    fn job(&self) -> Option<RemoteJob> {
        self.progress.borrow().job().cloned()
    }

    async fn started(&self) -> Option<RemoteJob> {
        let mut progress = self.progress.subscribe();
        progress.wait_for(|p| matches!(p, Progress::Following(_) | Progress::Saving(_) | Progress::Done))
            .await.ok()?.job().cloned()
    }

    async fn wait(&self, until: CommandWait) {
        let mut progress = self.progress.subscribe();
        let _ = progress.wait_for(|p| matches!(p, Progress::Done)
            || until == CommandWait::Device && matches!(p, Progress::Saving(_))).await;
    }
}

impl RemoteShellEnvironment {
    pub fn new(mut options: EnvironmentOptions) -> Self {
        Self(Rc::new(Environment {
            commands: RefCell::new(options.commands.take()),
            options,
            state: RefCell::default(),
            tasks: TaskTracker::new(),
            detached: CancellationToken::new(),
            transitions: watch::Sender::new(()),
        }))
    }

    /// The manifest of the commands a job that starts now offers.
    pub fn selection(&self) -> Option<CommandSelection> {
        self.0.commands.borrow().clone()
    }

    /// Starts the command, numbered with the conversation's next command
    /// number, as a job of its own.
    async fn start_command(
        &self,
        request: ExecRequest,
        cancel: CancellationToken,
    ) -> Result<CommandId, ShellError> {
        let command = numbered(self.0.options.numbers.next(Sequence::Command).await?);
        let job = RemoteDevice::job_id();
        let environment = self.clone();
        let running = self.track(&command, cancel.child_token(), Progress::Starting);
        let (registration, registered) = tokio::sync::oneshot::channel();
        // The caller can be dropped while a write is in flight. The owner
        // finishes registration and observes its cancellation either way.
        self.0.tasks.spawn_local(async move {
            if let Some(keeper) = &environment.0.options.keeper
                && let Err(error) = keeper.register(&command, &job, &request).await
            {
                environment.done(&command, &running);
                let _ = registration.send(Err(error));
                return;
            }
            let record = CommandRecord::new(
                command.clone(), request.block.clone(), request.caller.tool_use_id.clone(), request.title.clone(),
                &request.script, request.service,
            ).on_device(environment.0.options.named.clone());
            let record = environment.show(record);
            let _ = registration.send(Ok(command.clone()));
            environment.run(command, job, Begin::Start(request), running, record).await;
        });
        Ok(registered.await.map_err(|_| DeviceError::offline("the shell environment closed"))??)
    }

    /// Takes up `taken`, which its call started on this environment's device
    /// before the backend restarted or the environment that ran it let go of it
    /// (`crates/runner-client/src/device_jobs.rs`).
    ///
    /// The command is followed to its end as if nothing had happened, counting
    /// its time from its start and showing the model only output it has not
    /// seen. Its runner's next hello says whether it went on, ended or was
    /// lost. One whose start was never sent waits for its device again and is
    /// sent once its runner connects
    /// (`crates/backend-device-access/src/access.rs`). A command the environment
    /// holds already stays as it is.
    pub fn adopt(&self, taken: TakenUp) {
        let TakenUp { command, job, caller, title, script, service, running, seen } = taken;
        let state = self.0.state.borrow();
        if state.records.contains_key(&command) || state.running.contains_key(&command) {
            return;
        }
        drop(state);
        let record = CommandRecord::taken_up(
            command.clone(), caller.tool_use_id.clone(), title.clone(), &script, service, running, seen,
        ).on_device(self.0.options.named.clone());
        let running = self.track(&command, CancellationToken::new(), Progress::Recovering);
        let record = self.show(record);
        let environment = self.clone();
        self.0.tasks.spawn_local(async move {
            let dispatch = match &environment.0.options.keeper {
                Some(keeper) => tokio::select! {
                    recovered = keeper.recover(&command, &job) => match recovered {
                        Some(dispatch) => dispatch,
                        None => {
                            environment.0.detached.cancel();
                            return;
                        }
                    },
                    () = environment.0.detached.cancelled() => return,
                },
                None => JobDispatch::Sent,
            };
            let pending = running.progress.send_replace(Progress::Starting);
            if matches!(pending, Progress::StopIfWaiting) {
                if matches!(dispatch, JobDispatch::Waiting { .. }) { running.stop.cancel(); }
                environment.0.transitions.send_replace(());
            }
            let begin = match dispatch {
                JobDispatch::Waiting { cwd, viewable } => Begin::Start(ExecRequest {
                    block: None, script, cwd, caller, title, service, viewable,
                }),
                JobDispatch::Cancelled => {
                    running.stop.cancel();
                    environment.stopping(&record);
                    let stopped = Settlement::not_started(CommandEnd::Stopped, None);
                    environment.settle(&command, &running, &record, stopped).await;
                    return;
                }
                JobDispatch::Stopping | JobDispatch::Sent => {
                    if dispatch == JobDispatch::Stopping {
                        running.stop.cancel();
                        environment.stopping(&record);
                    }
                    Begin::Adopt(caller)
                }
            };
            environment.run(command, job, begin, running, record).await;
        });
    }

    /// A turn can stop while registration is in flight. Track the call
    /// before that write but show no command until registration succeeds.
    fn track(&self, command: &CommandId, stop: CancellationToken, progress: Progress) -> Rc<Running> {
        let running = Rc::new(Running {
            stop,
            progress: watch::Sender::new(progress),
            withdrawal: Rc::default(),
            loses_if_away: Withdrawal::default(),
            received: RefCell::new(Vec::new()),
        });
        self.0.state.borrow_mut().running.insert(command.clone(), running.clone());
        running
    }

    fn show(&self, record: CommandRecord) -> Rc<RefCell<CommandRecord>> {
        let command = record.command_id().clone();
        let record = Rc::new(RefCell::new(record));
        self.0.state.borrow_mut().records.insert(command, record.clone());
        self.report(&record);
        record
    }

    /// Tells the pages that `record`'s view changed.
    fn report(&self, record: &Rc<RefCell<CommandRecord>>) {
        self.0.options.feed.changed(record);
    }

    async fn run(
        &self,
        command: CommandId,
        id: String,
        begin: Begin,
        running: Rc<Running>,
        record: Rc<RefCell<CommandRecord>>,
    ) {
        // Withdrawal differs from an ordinary stop: a device the
        // conversation has left might never return.
        let withdrawal = async {
            let reason = running.withdrawal.asked().await;
            running.loses_if_away.withdraw(&reason);
            running.stop.cancel();
            std::future::pending::<()>().await;
        };
        let result = tokio::select! {
            result = self.drive(&command, &id, begin, &running, &record) => result,
            () = withdrawal => unreachable!("withdrawal asks the job to stop"),
        };
        // The access has ended. Retrying the save holds no file or Cloud
        // admission and never repeats the device work that made the result.
        let settlement = match result {
            Ok(Some(settlement)) => settlement,
            Ok(None) => return,
            Err(reason) => {
                let withdrawn = running.withdrawal.reason();
                if running.stop.is_cancelled() || withdrawn.is_some() {
                    running.progress.send_replace(Progress::Saving(None));
                    tokio::select! {
                        () = self.record_stop(&id, &record) => {}
                        () = self.0.detached.cancelled() => return,
                    }
                    Settlement::not_started(CommandEnd::Stopped, withdrawn.as_deref())
                } else if self.0.detached.is_cancelled() {
                    return;
                } else {
                    Settlement::not_started(CommandEnd::Exited { exit_code: 127 }, Some(&reason))
                }
            }
        };
        self.settle(&command, &running, &record, settlement).await;
    }

    /// Hold device access through the last read of files, output and media.
    /// A detached command stays in storage for the next owner.
    async fn drive(
        &self, command: &CommandId, id: &str, begin: Begin,
        running: &Running, record: &Rc<RefCell<CommandRecord>>,
    ) -> Result<Option<Settlement>, String> {
        let options = &self.0.options;
        let key = options.device.key();
        match begin {
            Begin::Start(request) => {
                let shown = |device| {
                    if record.borrow_mut().mark_waiting(device) {
                        self.report(record);
                    }
                };
                let _held = match &options.access {
                    Some(access) => {
                        let cancel = running.stop.child_token();
                        let admission = access.admit_job(&key, &cancel, &shown, running.withdrawal.clone());
                        tokio::pin!(admission);
                        let result = tokio::select! {
                            result = &mut admission => result,
                            () = self.0.detached.cancelled() => {
                                cancel.cancel();
                                admission.await
                            }
                        };
                        Some(result.map_err(|error| error.message)?)
                    }
                    None => None,
                };
                self.execute(command, request, id, running, record).await
            }
            Begin::Adopt(caller) => {
                let _held = match &options.access {
                    Some(access) => access.hold_adopted(&key, running.withdrawal.clone()).await,
                    None => None,
                };
                let job = options.device.adopt_job(
                    id.to_owned(), self.context().await, Some(caller), self.selection(), running.stop.clone(),
                );
                Ok(self.follow(command, job, false, running, record).await)
            }
        }
    }

    /// The command context of a job taken up again, whose rpc calls act
    /// for its node; with none, its calls are refused.
    async fn context(&self) -> Option<CommandContext> {
        match (self.0.options.context)().await {
            Ok((context, _)) => Some(context),
            Err(error) => {
                tracing::warn!(event = "command_context.missing", device_id = self.0.options.device.device_id().as_deref(), %error, "a command taken up again has no command context");
                None
            }
        }
    }

    /// Starts the job and follows it to its end; an error is why it never
    /// ran.
    async fn execute(
        &self,
        command: &CommandId,
        request: ExecRequest,
        id: &str,
        running: &Running,
        record: &Rc<RefCell<CommandRecord>>,
    ) -> Result<Option<Settlement>, String> {
        let (context, agent) = (self.0.options.context)()
            .await
            .map_err(|error| error.message)?;
        if running.stop.is_cancelled() || running.withdrawal.reason().is_some() {
            return Err("Shell command aborted".into());
        }
        // Every job starts in its node's working directory on the device, the
        // conversation's for the root (`crates/agent-tools/src/lib.rs`).
        let cwd = request
            .cwd
            .unwrap_or_else(|| self.0.options.device.default_cwd().to_owned());
        let mut env = BTreeMap::from([(AGENT_ENV.to_owned(), agent.to_string())]);
        env.insert("PWD".into(), cwd.clone());
        if self.0.detached.is_cancelled() {
            return Ok(None);
        }
        if let Some(keeper) = &self.0.options.keeper
            && !keeper.dispatch(id).await.map_err(|error| error.message)?
        {
            return Err("The job no longer has permission to start".to_owned());
        }
        // Stop can arrive during the write. Detach alone leaves a
        // committed dispatch running for the next owner to take up.
        if running.stop.is_cancelled() || running.withdrawal.reason().is_some() {
            return Err("Shell command aborted".into());
        }
        let job = self
            .0
            .options
            .device
            .start_job(JobStart {
                invoking_job: None,
                id: id.to_owned(),
                script: request.script,
                cwd,
                env,
                context,
                viewable: Some(request.viewable),
                caller: Some(request.caller),
                commands: self.selection(),
                stdin: None,
                stdout: None,
                stop: running.stop.clone(),
            })
            .await
            .map_err(|error| error.message)?;
        // A new job starts unfollowed.
        Ok(self.follow(command, job, true, running, record).await)
    }

    /// Follows the job to its end and settles the command with it, unless
    /// the environment lets go of it first. `unfollowed` says the runner
    /// does not follow the job, as for one that just started; otherwise the
    /// runner is told first.
    async fn follow(
        &self,
        command: &CommandId,
        job: RemoteJob,
        unfollowed: bool,
        running: &Running,
        record: &Rc<RefCell<CommandRecord>>,
    ) -> Option<Settlement> {
        running.progress.send_replace(Progress::Following(job.clone()));
        let mut streams = [Received::default(), Received::default()];
        // The job is followed while a page watches; it starts unfollowed.
        let mut watching = self.0.options.feed.watching();
        let mut watch_open = true;
        let mut followed = false;
        // A new connection knows nothing of how the job was followed.
        let mut told = unfollowed;
        // A stop shows the command stopping until its runner says that the
        // job ended, which ends the output below.
        let stop = async {
            running.stop.cancelled().await;
            // An unavailable database must not keep a reachable process
            // running. A page can rely on the stop once it sees it.
            let save = self.record_stop(job.id(), record);
            let signal = async {
                tokio::select! {
                    _ = job.stop() => {}
                    _ = async {
                        let reason = running.loses_if_away.asked().await;
                        job.lose_when_away(&reason).await
                    } => {}
                }
            };
            tokio::join!(save, signal);
        };
        tokio::pin!(stop);
        let mut stopped = false;

        let mut attachments = job.clone();
        loop {
            let follow = watch_open && *watching.borrow_and_update();
            if follow != followed || !told {
                followed = follow;
                told = true;
                if let Err(error) = job.follow(followed).await {
                    // The job's end or the connection's loss says what
                    // happened; a following that could not change is
                    // diagnostic.
                    tracing::debug!(event = "job_follow.change_failed", device_id = self.0.options.device.device_id().as_deref(), %command, %error, "the job's following could not change");
                }
            }
            tokio::select! {
                chunk = job.next_output() => {
                    let Some(chunk) = chunk else {
                        break;
                    };
                    let stream = &mut streams[stream_index(chunk.stream)];
                    if stream.receive(record, chunk, &running.received) {
                        self.report(record);
                    }
                }
                changed = watching.changed(), if watch_open => {
                    // A feed that is gone has no page.
                    watch_open = changed.is_ok();
                }
                () = attachments.reattached() => told = false,
                () = &mut stop, if !stopped => stopped = true,
                () = self.0.detached.cancelled() => {
                    job.let_go();
                    return None;
                }
            }
        }
        let end = job.end().await;
        // Stop can now return even if fetching the result stalls. It
        // mustn't keep a page lane waiting for the later detach.
        self.0.transitions.send_replace(());
        let ended = EndedJob {
            job: &job,
            end,
            streams,
        };
        self.finish(command, running, record, ended).await
    }

    /// Settles the record from the job's end: its edits and its whole
    /// output, which the backend received or reads from the device
    /// now; the runner then lets the job's directory go.
    async fn finish(
        &self,
        command: &CommandId,
        running: &Running,
        record: &Rc<RefCell<CommandRecord>>,
        ended: EndedJob<'_>,
    ) -> Option<Settlement> {
        let EndedJob { job, end, streams } = ended;
        // The reads the completion needs go out together (`crates/runner/src/environment.rs`): the edits' copies, the kept output and the
        // media.
        let retained = async {
            if end.files.is_empty() && end.path_changes.is_empty() {
                return None;
            }
            let files = match &self.0.options.keeper {
                Some(keeper) => keeper.retain(command, &end.files).await,
                None => end.files.iter().map(unkept).collect(),
            };
            Some(EditedFiles {
                files,
                path_changes: end.path_changes.iter().map(path_change).collect(),
                truncated: end.files_truncated,
            })
        };
        let mut received = running.received.take();
        let set_files = |files: Option<EditedFiles>| {
            if let Some(files) = files {
                record.borrow_mut().set_files(files);
            }
        };
        let (exit_code, stopped) = match &end.status {
            // A job the runner could not run names why; any other kind is
            // bash's own.
            ProcessEnd::NotStarted(error) => {
                let reason = match (&error.kind, &error.detail) {
                    (SpawnErrorKind::Other, Some(detail)) => detail.clone(),
                    _ => format!("bash: {}", error.kind),
                };
                let page = push_reason(&mut received, &reason);
                set_files(retained.await);
                let settlement = Settlement {
                    end: CommandEnd::Exited { exit_code: 127 },
                    output: WholeOutput::new(received, None),
                    binary_stdout: None,
                    media: Vec::new(),
                    page,
                };
                return Some(settlement);
            }
            ProcessEnd::Lost(reason) => {
                // What the device held beyond what the backend received went
                // with the connection. The output keeps only what the
                // command printed: the end says why it was lost
                // (`crates/agent-server/src/server/shell_output.rs`).
                let missing = Some(Missing {
                    bytes: streams.iter().map(Received::unreceived).sum(),
                    reason: LOST.into(),
                })
                .filter(|missing| missing.bytes > 0);
                let page = missing
                    .as_ref()
                    .map_or_else(String::new, |missing| format!("{}\n", missing.line()));
                set_files(retained.await);
                // The media went with the connection too, but for those the
                // conversation owner's namespace holds.
                let announced = job.media();
                let held = self.held(&announced).await;
                let media = announced
                    .into_iter()
                    .zip(held)
                    .map(|(medium, held)| command_medium(medium, held.ok_or_else(|| LOST.into())))
                    .collect();
                let media = self.attached(command, media).await;
                let settlement = Settlement {
                    end: CommandEnd::Lost {
                        reason: reason.clone(),
                    },
                    output: WholeOutput::new(received, missing),
                    binary_stdout: None,
                    media,
                    page,
                };
                return Some(settlement);
            }
            // A stop may arrive while the runner is away and the script
            // has already exited. The stop cannot change that exit.
            ProcessEnd::Exited(code) => (*code, false),
            ProcessEnd::Signalled(signal) if matches!(signal.as_str(), "SIGTERM" | "SIGKILL") => {
                (130, running.stop.is_cancelled())
            }
            ProcessEnd::Signalled(_) => (128, false),
        };
        let lengths = end.output.unwrap_or(wire::OutputLengths {
            stdout_bytes: streams[0].received(),
            stderr_bytes: streams[1].received(),
        });
        let unreceived = lengths.stdout_bytes.saturating_sub(streams[0].received())
            + lengths.stderr_bytes.saturating_sub(streams[1].received());
        // What the end adds to the pages' view: the whole output when the
        // view lacks some of it, which shows its end anew; otherwise only a
        // line that stands for a binary stdout.
        let kept_output = async {
            if unreceived == 0 {
                None
            } else {
                Some(job.read_output().await)
            }
        };
        // Exit doesn't mean we have the result. A stalled read must not
        // keep disposal waiting for the link that shutdown closes next.
        // The next owner can fetch the same job. Once we have its bytes,
        // finish attaching and saving them before releasing it.
        let (files, kept_output, media) = tokio::select! {
            biased;
            read = async { tokio::join!(retained, kept_output, self.media(job)) } => read,
            () = self.0.detached.cancelled() => {
                job.let_go();
                return None;
            }
        };
        set_files(files);
        let (mut output, mut page, read) = match kept_output {
            None => (WholeOutput::new(received, None), String::new(), false),
            Some(Ok(output)) => (output, String::new(), true),
            Some(Err(error)) => {
                tracing::warn!(event = "command_output.read_failed", device_id = self.0.options.device.device_id().as_deref(), %command, %error, "the command's kept output could not be read");
                // The output ends with each stream's newest bytes the
                // runner sent, past what lies between them and the start.
                let newest = Received::newest_bytes(&streams);
                let kept: u64 = newest
                    .iter()
                    .map(|(left_out, _, bytes)| left_out + bytes.len() as u64)
                    .sum();
                if !newest.is_empty() {
                    let left_out = newest.iter().map(|(left_out, ..)| left_out).sum();
                    received.push(OutputRecord::LeftOut(left_out));
                    received.extend(
                        newest
                            .into_iter()
                            .map(|(_, stream, bytes)| OutputRecord::Output(stream, bytes)),
                    );
                }
                let missing = Some(Missing {
                    bytes: unreceived.saturating_sub(kept),
                    reason: format!("not read from the device: {}", error.message),
                })
                .filter(|missing| missing.bytes > 0);
                let page = missing
                    .as_ref()
                    .map_or_else(String::new, |missing| format!("{}\n", missing.line()));
                (WholeOutput::new(received, missing), page, false)
            }
        };
        let binary = output.binary_stdout(lengths.stdout_bytes, self.0.options.binary_limit);
        let binary_length = binary.as_ref().map(|binary| binary.info.total_bytes);
        if read {
            page = output
                .text(Streams::Both, binary_length, Seen::default())
                .display();
        } else if let Some(length) = binary_length {
            page.insert_str(0, &format!("{}\n", binary_line(length)));
        }
        let end = if stopped {
            // A stop that the device's detach made says why, as the end of a
            // command that never ran does.
            if let Some(reason) = running.withdrawal.reason() {
                page.push_str(&push_reason(output.records_mut(), &reason));
            }
            CommandEnd::Stopped
        } else {
            CommandEnd::Exited { exit_code }
        };
        // A stopped command's result shows no media, so none is attached.
        let media = if stopped {
            Vec::new()
        } else {
            self.attached(command, media).await
        };
        {
            let mut record = record.borrow_mut();
            record.grew(StreamKind::Stdout, lengths.stdout_bytes);
            record.grew(StreamKind::Stderr, lengths.stderr_bytes);
        }
        Some(Settlement { end, output, binary_stdout: binary, media, page })
    }

    /// The media the job's commands returned
    /// (`crates/agent-tools/src/result.rs`), each with its bytes: from the
    /// conversation owner's namespace when it holds them, otherwise read from
    /// the device, all with one request; or why the backend does not have them.
    async fn media(&self, job: &RemoteJob) -> Vec<CommandMedium> {
        let announced = job.media();
        let held = self.held(&announced).await;
        let unheld: Vec<u32> = announced
            .iter()
            .zip(&held)
            .filter(|(_, held)| held.is_none())
            .map(|(medium, _)| medium.number)
            .collect();
        let mut read = if unheld.is_empty() {
            Vec::new()
        } else {
            match job.read_media(&unheld).await {
                Ok(read) => read,
                Err(error) => unheld.iter().map(|_| Err(error.clone())).collect(),
            }
        }
        .into_iter();
        announced
            .into_iter()
            .zip(held)
            .map(|(medium, held)| {
                let bytes = match held {
                    Some(bytes) => Ok(bytes),
                    None => match read.next().expect("one answer per medium read") {
                        Ok(bytes) if BlobRef::of(&bytes) == medium.sha256 => Ok(bytes),
                        Ok(_) => Err("not read from the device: its bytes are not the ones the runner announced".into()),
                        Err(error) => Err(format!("not read from the device: {}", error.message)),
                    },
                };
                command_medium(medium, bytes)
            })
            .collect()
    }

    /// The bytes of each of `announced` that the conversation owner's
    /// namespace holds, in order.
    async fn held(&self, announced: &[JobMedium]) -> Vec<Option<Bytes>> {
        let mut held = Vec::with_capacity(announced.len());
        for medium in announced {
            held.push(match &self.0.options.keeper {
                Some(keeper) => keeper.stored_blob(&medium.sha256).await,
                None => None,
            });
        }
        held
    }

    /// `media`, each with the attachment the keeper stores it as.
    async fn attached(&self, command: &CommandId, media: Vec<CommandMedium>) -> Vec<CommandMedium> {
        let Some(keeper) = &self.0.options.keeper else {
            return media;
        };
        let attachments = keeper.attach(command, &media).await;
        media
            .into_iter()
            .zip(attachments)
            .map(|(medium, attachment)| CommandMedium { attachment, ..medium })
            .collect()
    }

    /// Publish the end and release the runner's copy only after commit.
    async fn settle(
        &self,
        command: &CommandId,
        running: &Running,
        record: &Rc<RefCell<CommandRecord>>,
        settlement: Settlement,
    ) {
        let job = running.job();
        running.progress.send_replace(Progress::Saving(job.clone()));
        self.0.transitions.send_replace(());
        let Settlement {
            end,
            output,
            binary_stdout,
            media,
            page,
        } = settlement;
        if let Some(keeper) = &self.0.options.keeper {
            let title = record.borrow().title().to_owned();
            if !keeper.keep_output(command, &title, end.clone(), &output, &media, &self.0.detached).await {
                if let Some(job) = job {
                    job.let_go();
                }
                self.0.detached.cancel();
                return;
            }
        }
        if let Some(job) = job {
            job.release().await;
        }
        let ended =
            record
                .borrow_mut()
                .settle(ending_of(end), Arc::new(output), binary_stdout, media, &page);
        self.done(command, running);
        if ended {
            self.report(record);
        }
    }

    fn done(&self, command: &CommandId, running: &Running) {
        self.0.state.borrow_mut().running.remove(command);
        running.progress.send_replace(Progress::Done);
        self.0.transitions.send_replace(());
    }

    fn record(&self, command: &CommandId) -> Result<Rc<RefCell<CommandRecord>>, ShellError> {
        self.0
            .state
            .borrow()
            .records
            .get(command)
            .cloned()
            .ok_or_else(|| ShellError::UnknownCommand(command.clone()))
    }

    /// The job of `command` while the command runs.
    fn running_job(&self, command: &CommandId) -> Result<Option<RemoteJob>, ShellError> {
        let record = self.record(command)?;
        if !record.borrow().is_running() {
            return Ok(None);
        }
        Ok(self
            .0
            .state
            .borrow()
            .running
            .get(command)
            .and_then(|running| running.job()))
    }

    /// The model's status of `command`.
    fn view(&self, command: &CommandId, read: OutputRead) -> Result<CommandStatus, ShellError> {
        let (hint, outliving) = match self.running_job(command)? {
            Some(job) => (job.running_hint(), job.outliving()),
            None => (None, Vec::new()),
        };
        let record = self.record(command)?;
        let mut record = record.borrow_mut();
        let before = record.seen();
        let status = record.status(self.0.options.output_limit, hint, outliving, read);
        let seen = record.seen();
        // The record of a command that runs keeps the model's place; one
        // that ended has no record as running any more.
        if seen != before
            && record.is_running()
            && let Some(keeper) = self.0.options.keeper.clone()
        {
            let command = command.clone();
            self.0.tasks.spawn_local(async move {
                keeper.looked(&command, seen).await;
            });
        }
        Ok(status)
    }

    /// Stops a running command: asks it to end, and its job's task ends it
    /// when it does not, and settles it once its runner says that the job
    /// ended, or it is lost (`crates/runner-shell/src/job.rs`).
    /// Returns once the stop is asked.
    fn stop_command(&self, command: &CommandId) -> Result<(), ShellError> {
        let record = self.record(command)?;
        let running = self.0.state.borrow().running.get(command).cloned();
        if let Some(running) = running.filter(|_| record.borrow().is_running()) {
            running.stop.cancel();
        }
        Ok(())
    }

    async fn record_stop(&self, job: &str, record: &Rc<RefCell<CommandRecord>>) {
        if record.borrow().is_stopping() { return }
        if let Some(keeper) = &self.0.options.keeper && !keeper.stop(job).await {
            // Shutdown closes the page lanes before it disposes the tree.
            // A lane waiting to acknowledge Stop must be able to leave.
            self.0.detached.cancel();
            return;
        }
        self.stopping(record);
    }

    fn stopping(&self, record: &Rc<RefCell<CommandRecord>>) {
        if record.borrow_mut().mark_stopping() {
            self.report(record);
            self.0.transitions.send_replace(());
        }
    }

    async fn wait_or_let_go(&self, running: &Running, until: CommandWait) {
        tokio::select! {
            () = running.wait(until) => {}
            () = self.0.detached.cancelled() => {}
        }
    }
}

impl ShellEnvironment for RemoteShellEnvironment {
    fn start(
        &self,
        request: ExecRequest,
        cancel: CancellationToken,
    ) -> LocalBoxFuture<'_, Result<CommandId, ShellError>> {
        Box::pin(self.start_command(request, cancel))
    }

    fn ended<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, Result<Ending, ShellError>> {
        Box::pin(async move {
            // The record outlives its release, which may come before this
            // wait sees the end.
            let record = self.record(command)?;
            let mut changes = self.0.transitions.subscribe();
            loop {
                if let Some(ending) = record.borrow().ending() {
                    return Ok(ending);
                }
                // The sender lives in the environment `self` borrows.
                let _ = changes.changed().await;
            }
        })
    }

    fn set_service(&self, command: &CommandId, service: bool) -> Result<bool, ShellError> {
        let record = self.record(command)?;
        // A stop may precede its page update. A job may already have ended
        // while the command still shows as running until its output is saved.
        let live = self.0.state.borrow().running.get(command).is_some_and(|running| {
            !running.stop.is_cancelled() && matches!(
                &*running.progress.borrow(), Progress::Following(job) if !job.is_ended()
            )
        });
        if !live {
            return Err(ShellError::NotRunning(command.clone()));
        }
        let changed = record.borrow_mut().set_service(service)?;
        if changed {
            self.report(&record);
        }
        Ok(changed)
    }

    fn read_status(&self, command: &CommandId, read: OutputRead) -> Result<CommandStatus, ShellError> {
        self.view(command, read)
    }

    fn title(&self, command: &CommandId) -> Option<String> {
        Some(self.record(command).ok()?.borrow().title().to_owned())
    }

    fn quiet(&self, command: &CommandId) -> Result<Duration, ShellError> {
        Ok(self.record(command)?.borrow().quiet())
    }

    fn outliving(&self, command: &CommandId) -> Vec<String> {
        // A command the environment does not hold names no task.
        self.running_job(command)
            .ok()
            .flatten()
            .map(|job| job.outliving())
            .unwrap_or_default()
    }

    fn unreachable(&self, command: &CommandId) -> Option<Unreachable> {
        let running = self.0.state.borrow().running.get(command).cloned()?;
        let away = running.job()?.away()?;
        Some(Unreachable {
            away_ms: u64::try_from(away.as_millis()).unwrap_or(u64::MAX),
        })
    }

    fn media(&self, command: &CommandId) -> Result<Vec<CommandMedium>, ShellError> {
        Ok(self.record(command)?.borrow().media().to_vec())
    }

    fn read_output<'a>(
        &'a self,
        command: &'a CommandId,
    ) -> LocalBoxFuture<'a, Result<WholeOutput, ShellError>> {
        Box::pin(async move {
            let record = self.record(command)?;
            let running = self.0.state.borrow().running.get(command).cloned();
            let Some(running) = running.filter(|_| record.borrow().is_running()) else {
                return Err(ShellError::NotRunning(command.clone()));
            };
            let job = running
                .started()
                .await
                .ok_or_else(|| ShellError::NotRunning(command.clone()))?;
            Ok(job.read_output().await?)
        })
    }

    fn abort<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, Result<(), ShellError>> {
        Box::pin(std::future::ready(self.stop_command(command)))
    }

    fn page_views(&self) -> Vec<PageView> {
        self.0
            .state
            .borrow()
            .records
            .values()
            .map(|record| record.borrow().page_view())
            .collect()
    }

    fn release_command<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            if self.record(command).is_err() {
                return false;
            }
            let running = self.0.state.borrow().running.get(command).cloned();
            if let Some(running) = running {
                running.stop.cancel();
                self.wait_or_let_go(&running, CommandWait::Saved).await;
            }
            // A command that ran keeps its output when its job ends, and
            // its device lets the job's directory go then.
            self.0.state.borrow_mut().records.remove(command);
            true
        })
    }

    fn adopt(&self, taken: TakenUp) {
        RemoteShellEnvironment::adopt(self, taken);
    }

    fn stop_waiting(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            // An interrupted call cancels its command before we get here.
            // It may already have left the device wait to record the stop.
            let targets: Vec<_> = {
                let state = self.0.state.borrow();
                state.running.iter().filter_map(|(id, running)| {
                    if matches!(*running.progress.borrow(), Progress::Recovering | Progress::StopIfWaiting) {
                        running.progress.send_replace(Progress::StopIfWaiting);
                        return Some(id.clone());
                    }
                    if state.records.get(id).is_some_and(|record| record.borrow().is_waiting()) {
                        running.stop.cancel();
                    }
                    running.stop.is_cancelled().then(|| id.clone())
                }).collect()
            };
            let mut changes = self.0.transitions.subscribe();
            loop {
                let pending = {
                    let state = self.0.state.borrow();
                    targets.iter().any(|id| {
                        let Some(running) = state.running.get(id) else { return false };
                        match &*running.progress.borrow() {
                            Progress::StopIfWaiting => true,
                            // A confirmed exit can't start over or take a signal.
                            Progress::Following(job) if job.is_ended() => false,
                            Progress::Saving(Some(_)) | Progress::Done => false,
                            _ => running.stop.is_cancelled()
                                && !state.records.get(id).is_some_and(|record| record.borrow().is_stopping()),
                        }
                    })
                };
                if !pending { return }
                tokio::select! {
                    _ = changes.changed() => {}
                    () = self.0.detached.cancelled() => return,
                }
            }
        })
    }

    fn detach_all(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            self.0.detached.cancel();
            self.0.tasks.close();
            self.0.tasks.wait().await;
        })
    }

    fn stop_jobs(&self, until: CommandWait) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            let running: Vec<_> = self.0.state.borrow().running.values().cloned().collect();
            // A command whose device's runner is away ends as lost: its stop
            // could only be reported by that runner, which stops the job when
            // it is back, and nothing here waits for a device that may never
            // return.
            for running in &running {
                running.loses_if_away.withdraw(LEFT_AWAY);
                running.stop.cancel();
            }
            for running in &running {
                self.wait_or_let_go(running, until).await;
            }
        })
    }

    fn owns_command(&self, command: &CommandId) -> bool {
        self.0.state.borrow().records.contains_key(command)
    }

    /// An environment for jobs without declared commands stays so.
    fn replace_commands(&self, commands: &Rc<CommandSet>) -> Result<(), DeviceError> {
        let mut held = self.0.commands.borrow_mut();
        let Some(selection) = held.as_ref() else {
            return Ok(());
        };
        let replaced = selection
            .of(commands)
            .map_err(|error| DeviceError::new(DeviceErrorKind::Protocol, error.to_string()))?;
        *held = Some(replaced);
        Ok(())
    }
}

/// The identity the model knows a command by: its number.
fn numbered(number: u64) -> CommandId {
    CommandId::try_from(number.to_string()).expect("a number is a nonempty identity")
}

fn stream_index(stream: StreamKind) -> usize {
    match stream {
        StreamKind::Stdout => 0,
        StreamKind::Stderr => 1,
    }
}

/// How the command record shows `end`. An environment always knows how
/// its commands ended; a command whose end it did not know would read as
/// one that never ran, with exit code 127.
fn ending_of(end: CommandEnd) -> Ending {
    match end {
        CommandEnd::Exited { exit_code } => Ending::Exited(exit_code),
        CommandEnd::Stopped => Ending::Aborted,
        CommandEnd::Lost { reason } => Ending::Lost(reason),
        CommandEnd::Unrecorded => Ending::Exited(127),
    }
}

/// Why a command ends that the environment was ended while its device's runner
/// was away.
const LEFT_AWAY: &str = "its device was away when the work ended";

/// Why the backend does not have what a device held when the connection to it
/// was lost.
const LOST: &str = "lost with the device's connection";

/// A medium the runner announced, with its bytes or why there are none.
fn command_medium(medium: JobMedium, bytes: Result<Bytes, String>) -> CommandMedium {
    CommandMedium {
        number: medium.number,
        media_type: medium.media_type,
        size: medium.size,
        name: medium.name,
        path: medium.path,
        width: medium.width,
        height: medium.height,
        duration_ms: medium.duration_ms,
        bytes,
        attachment: None,
    }
}

/// A changed file whose copies were not stored.
fn unkept(file: &JobFileChange) -> EditedFile {
    edited_file(file, |_| None)
}

/// The record a view lists for a file a job changed: its line counts and,
/// for each edit segment, the copies `copies` answers for its index.
pub fn edited_file(
    file: &JobFileChange,
    mut copies: impl FnMut(usize) -> Option<EditCopies>,
) -> EditedFile {
    EditedFile {
        from: None,
        path: file.path.clone(),
        kind: match file.kind {
            JobEditKind::Added => EditKind::Added,
            JobEditKind::Modified => EditKind::Modified,
        },
        added: u32::try_from(file.added).unwrap_or(u32::MAX),
        removed: u32::try_from(file.removed).unwrap_or(u32::MAX),
        outside: false,
        edits: file
            .edits
            .iter()
            .enumerate()
            .map(|(segment, recorded)| EditSegment {
                copies: copies(segment),
                binary: recorded.binary,
            })
            .collect(),
    }
}

/// A rename or a removal as the view lists it.
fn path_change(change: &wire::JobPathChange) -> PathChange {
    match change {
        wire::JobPathChange::Renamed { from, to } => PathChange::Renamed {
            from: from.clone(),
            to: to.clone(),
        },
        wire::JobPathChange::Removed { path } => PathChange::Removed { path: path.clone() },
    }
}

/// Adds why a command ended without running to its end to its output: a
/// line on stderr, after the output's last line. Returns the text it added.
fn push_reason(output: &mut Vec<OutputRecord>, reason: &str) -> String {
    let last = output.iter().rev().find_map(|record| match record {
        OutputRecord::Output(_, bytes) => bytes.last().copied(),
        OutputRecord::LeftOut(_) => None,
    });
    let separator = if last.is_none_or(|byte| byte == b'\n') {
        ""
    } else {
        "\n"
    };
    let text = format!("{separator}{reason}\n");
    output.push(OutputRecord::Output(
        StreamKind::Stderr,
        Bytes::from(text.clone()),
    ));
    text
}

/// What the backend received of one stream of a job (`crates/runner-jobs/src/tasks.rs`).
#[derive(Default)]
struct Received {
    /// Where the stream's part of the output it holds ends: its first bytes,
    /// within `JOB_VIEW_BYTES`, up to the first it did not receive, such as
    /// bytes the runner printed while no connection served that no read
    /// delivered again. Bytes after such a gap stay out of it, so the
    /// output never joins bytes across it, and the end reads the kept
    /// output.
    head: u64,
    /// The stream's length on the device, as its messages told it.
    device: u64,
    /// Where the pages' view of the stream's next bytes starts.
    next: u64,
    text: Utf8Stream,
    /// The stream's newest bytes beyond its first `JOB_VIEW_BYTES`.
    newest: Newest,
}

impl Received {
    /// Adds one message of the job's output: a stream's first bytes to both
    /// views of `record` and to the `received` output, its newest bytes
    /// beyond them to the pages' view, and a message without bytes as
    /// growth alone. True when the pages' view changed.
    fn receive(
        &mut self,
        record: &RefCell<CommandRecord>,
        chunk: JobOutput,
        received: &RefCell<Vec<OutputRecord>>,
    ) -> bool {
        let end = chunk.offset + chunk.bytes.len() as u64;
        self.device = self.device.max(end);
        if chunk.offset < wire::JOB_VIEW_BYTES as u64 {
            // The device's jobs deliver a stream's first bytes without
            // overlap (`JobEntry::deliver`), so a message that does not
            // start where the held output ends lies past a gap.
            if chunk.offset == self.head {
                self.head = end;
                if !chunk.bytes.is_empty() {
                    received
                        .borrow_mut()
                        .push(OutputRecord::Output(chunk.stream, chunk.bytes.clone()));
                }
            }
            self.next = end;
            let text = self.text.decode(&chunk.bytes);
            return record.borrow_mut().append_output(chunk.stream, &text);
        }
        record.borrow_mut().grew(chunk.stream, end);
        if chunk.bytes.is_empty() {
            return false;
        }
        self.newest.keep(chunk.offset, &chunk.bytes);
        record.borrow_mut().set_newest(
            chunk.stream,
            self.newest.offset(),
            self.newest.offset().saturating_sub(self.head),
            whole_characters(self.newest.bytes()),
        );
        // The pages' view takes only the bytes it does not hold yet: a job
        // nobody follows sends its newest bytes again with each message.
        let held = usize::try_from(self.next.saturating_sub(chunk.offset)).unwrap_or(usize::MAX);
        let Some(fresh) = chunk.bytes.get(held..).filter(|fresh| !fresh.is_empty()) else {
            return false;
        };
        let mut text = String::new();
        // The runner left out what lies between the previous bytes and these.
        let left_out = chunk.offset.saturating_sub(self.next);
        if left_out > 0 {
            text.push_str(&self.text.finish());
            text.push_str(&left_out_note(chunk.stream, left_out));
        }
        text.push_str(&self.text.decode(fresh));
        self.next = end;
        record.borrow_mut().append_page_output(&text)
    }

    /// The bytes of the stream in the output the backend holds.
    fn received(&self) -> u64 {
        self.head
    }

    /// Each stream's newest bytes beyond its start, with the bytes left out
    /// between the start and them.
    fn newest_bytes(streams: &[Received]) -> Vec<(u64, StreamKind, Bytes)> {
        [StreamKind::Stdout, StreamKind::Stderr]
            .into_iter()
            .zip(streams)
            .filter(|(_, stream)| !stream.newest.is_empty())
            .map(|(kind, stream)| {
                (
                    stream.newest.offset().saturating_sub(stream.head),
                    kind,
                    Bytes::copy_from_slice(stream.newest.bytes()),
                )
            })
            .collect()
    }

    /// The bytes of the stream the device held beyond those, as far as its
    /// messages told.
    fn unreceived(&self) -> u64 {
        self.device.saturating_sub(self.head)
    }
}

/// The text of a stream's newest bytes: a character cut at their start or
/// their end is left out, and other bytes that are not UTF-8 read as U+FFFD.
fn whole_characters(bytes: &[u8]) -> String {
    // A character's continuation bytes, which no character starts with.
    let start = bytes
        .iter()
        .take(3)
        .take_while(|byte| (**byte & 0b1100_0000) == 0b1000_0000)
        .count();
    let bytes = &bytes[start..];
    let end = match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => bytes.len(),
    };
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// The pages' note where the runner left out `bytes` of a stream.
fn left_out_note(stream: StreamKind, bytes: u64) -> String {
    format!("\n[... {bytes} bytes of {stream} not shown ...]\n")
}

/// Decodes one stream's bytes as they arrive: a character split across
/// chunks waits for its rest, and bytes that are not UTF-8 read as U+FFFD,
/// as a lossy decode of the whole stream would. The standard library decodes
/// only whole buffers.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn decode(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut text = String::new();
        let mut rest = self.pending.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let (valid, after) = rest.split_at(error.valid_up_to());
                    text.push_str(&String::from_utf8_lossy(valid));
                    match error.error_len() {
                        Some(length) => {
                            text.push(char::REPLACEMENT_CHARACTER);
                            rest = &after[length..];
                        }
                        // An incomplete character at the end waits for the
                        // next chunk.
                        None => {
                            rest = after;
                            break;
                        }
                    }
                }
            }
        }
        self.pending = rest.to_vec();
        text
    }

    /// The end of the bytes: a character they split reads as U+FFFD.
    fn finish(&mut self) -> String {
        let rest = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        rest
    }
}

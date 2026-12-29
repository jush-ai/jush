//! Job management

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::Display;

use futures::FutureExt;

use crate::error;
use crate::{ExecutionExitCode, ExecutionResult};
use crate::processes;
use crate::sys;
use crate::tasks;
use crate::trace_categories;
use crate::traps;

pub(crate) type JobResult = (Job, Result<ExecutionResult, error::Error>);

/// Manages the jobs that are currently managed by the shell.
#[derive(Default)]
pub struct JobManager {
    /// The jobs that are currently managed by the shell.
    pub jobs: Vec<Job>,

    /// The jobs of the shell this one is a subshell of, as they were when it started. `jobs`
    /// lists them beside the subshell's own; they aren't the subshell's to wait for.
    parent_jobs: Vec<Job>,

    /// The process ID of the last job started in the background, which `$!` names after the job
    /// is gone too.
    last_background_pid: Option<sys::process::ProcessId>,
}

/// Represents a task that is part of a job.
pub enum JobTask {
    /// An external process.
    External(processes::ChildProcess),
    /// An internal asynchronous task.
    Internal(tasks::TaskHandle<Result<ExecutionResult, error::Error>>),
}

/// Represents the result of waiting on a job task.
pub enum JobTaskWaitResult {
    /// The task has completed.
    Completed(ExecutionResult),
    /// The task was stopped.
    Stopped,
}

impl JobTask {
    /// Returns whether the task is an external process.
    pub const fn is_external(&self) -> bool {
        matches!(self, Self::External(_))
    }

    /// Waits for the task to complete. Returns the result of the wait.
    pub async fn wait(&mut self) -> Result<JobTaskWaitResult, error::Error> {
        match self {
            Self::External(process) => {
                let wait_result = process.wait().await?;
                match wait_result {
                    processes::ProcessWaitResult::Completed(result) => {
                        Ok(JobTaskWaitResult::Completed(result))
                    }
                    processes::ProcessWaitResult::Stopped => Ok(JobTaskWaitResult::Stopped),
                }
            }
            Self::Internal(handle) => Ok(JobTaskWaitResult::Completed(handle.await??)),
        }
    }

    /// Polls the task for completion. Returns `Some(result)` if the task has completed,
    /// or `None` if it is still running. The result is the execution result of the task.
    /// Behaves in a best-effort manner; if an internal error occurs during polling,
    /// it will return `None`.
    fn poll(&mut self) -> Option<Result<ExecutionResult, error::Error>> {
        match self {
            Self::External(process) => process.poll(),
            Self::Internal(handle) => {
                let checkable_handle = handle;
                checkable_handle.now_or_never().and_then(|r| r.ok())
            }
        }
    }
}

impl JobManager {
    /// Returns a new job manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// The job manager of a subshell: no jobs, and the parent's `$!`.
    pub(crate) fn for_subshell(&self) -> Self {
        Self {
            last_background_pid: self.last_background_pid,
            ..Self::default()
        }
    }

    /// Has this subshell list the jobs of `parent` too. As in bash, a command or process
    /// substitution does, and a pipeline's stage that is a simple command, so that
    /// `kill $(jobs -p)` and `jobs -p | xargs kill` find them; other subshells list only their
    /// own.
    pub(crate) fn list_jobs_of(&mut self, parent: &mut Self) {
        parent.refresh();
        self.parent_jobs = parent.listed().map(Job::listing).collect();
    }

    /// The jobs `jobs` lists: all but those that ended and that it listed as ended before.
    pub fn listed(&self) -> impl Iterator<Item = &Job> {
        self.parent_jobs
            .iter()
            .chain(self.jobs.iter().filter(|job| !job.reported))
    }

    /// The job a job specification names among those `jobs` lists.
    ///
    /// # Arguments
    ///
    /// * `job_spec` - The job specification to resolve.
    pub fn listed_job(&self, job_spec: &str) -> Option<&Job> {
        let name = job_spec.strip_prefix('%')?;
        self.listed().find(|job| job.is_named(name))
    }

    /// Learns which jobs have ended. They stay in the table with their results, for `wait`.
    pub fn refresh(&mut self) {
        for job in &mut self.jobs {
            job.refresh();
        }
    }

    /// Notes that `jobs` listed the jobs `ids`: those that have ended aren't listed again.
    ///
    /// # Arguments
    ///
    /// * `ids` - The shell-internal IDs of the jobs.
    pub fn report(&mut self, ids: &[usize]) {
        for job in &mut self.jobs {
            job.reported |= matches!(job.state, JobState::Done) && ids.contains(&job.id);
        }
    }

    /// The process ID of the last job started in the background, which `$!` names.
    pub const fn last_background_pid(&self) -> Option<sys::process::ProcessId> {
        self.last_background_pid
    }

    /// Adds a job to the job manager and marks it as the current job;
    /// returns an immutable reference to the job.
    ///
    /// # Arguments
    ///
    /// * `job` - The job to add.
    #[allow(
        clippy::missing_panics_doc,
        reason = "push() guarantees the vector length is >= 1"
    )]
    pub fn add_as_current(&mut self, mut job: Job) -> &Job {
        let mut last_id = 0;
        for j in self.parent_jobs.iter_mut().chain(&mut self.jobs) {
            j.annotation = match j.annotation {
                JobAnnotation::Current => JobAnnotation::Previous,
                _ => JobAnnotation::None,
            };
            last_id = last_id.max(j.id);
        }

        job.id = last_id + 1;
        job.annotation = JobAnnotation::Current;
        self.last_background_pid = job.representative_pid();
        self.jobs.push(job);

        #[allow(clippy::unwrap_used, reason = "we just pushed an element")]
        self.jobs.last().unwrap()
    }

    /// Returns the current job, if there is one.
    pub fn current_job(&self) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|j| matches!(j.annotation, JobAnnotation::Current))
    }

    /// Returns a mutable reference to the current job, if there is one.
    pub fn current_job_mut(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| matches!(j.annotation, JobAnnotation::Current))
    }

    /// Returns the previous job, if there is one.
    pub fn prev_job(&self) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|j| matches!(j.annotation, JobAnnotation::Previous))
    }

    /// Returns a mutable reference to the previous job, if there is one.
    pub fn prev_job_mut(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| matches!(j.annotation, JobAnnotation::Previous))
    }

    /// Tries to resolve the given job specification to a job.
    ///
    /// # Arguments
    ///
    /// * `job_spec` - The job specification to resolve.
    pub fn resolve_job_spec(&mut self, job_spec: &str) -> Option<&mut Job> {
        let name = job_spec.strip_prefix('%')?;
        self.jobs.iter_mut().find(|job| job.is_named(name))
    }

    /// Waits for all managed jobs to complete.
    pub async fn wait_all(&mut self) -> Result<Vec<Job>, error::Error> {
        for job in &mut self.jobs {
            // The caller wants the jobs, not their statuses: `wait` with no operands returns 0
            // whatever they were.
            let _ = job.wait().await?;
        }

        Ok(self.sweep_completed_jobs())
    }

    /// Polls all managed jobs for completion.
    pub fn poll(&mut self) -> Result<Vec<JobResult>, error::Error> {
        let mut results = Vec::with_capacity(self.jobs.len());

        let mut i = 0;
        while i != self.jobs.len() {
            if let Some(result) = self.jobs[i].poll_done()? {
                let job = self.jobs.remove(i);
                results.push((job, result));
            } else if matches!(self.jobs[i].state, JobState::Done) {
                // TODO(jobs): This is a workaround to remove jobs that are done but for which we
                // don't know what happened.
                results.push((self.jobs.remove(i), Ok(ExecutionResult::success())));
            } else {
                i += 1;
            }
        }

        Ok(results)
    }

    fn sweep_completed_jobs(&mut self) -> Vec<Job> {
        let mut completed_jobs = vec![];

        let mut i = 0;
        while i != self.jobs.len() {
            if self.jobs[i].tasks.is_empty() {
                completed_jobs.push(self.jobs.remove(i));
            } else {
                i += 1;
            }
        }

        completed_jobs
    }
}

/// Represents the current execution state of a job.
#[derive(Clone)]
pub enum JobState {
    /// Unknown state.
    Unknown,
    /// The job is running.
    Running,
    /// The job is stopped.
    Stopped,
    /// The job has completed.
    Done,
}

impl Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            Self::Unknown => "Unknown",
            Self::Running => "Running",
            Self::Stopped => "Stopped",
            Self::Done => "Done",
        })
    }
}

/// Represents an annotation for a job.
#[derive(Clone)]
pub enum JobAnnotation {
    /// No annotation.
    None,
    /// The job is the current job.
    Current,
    /// The job is the previous job.
    Previous,
}

impl Display for JobAnnotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            Self::None => "",
            Self::Current => "+",
            Self::Previous => "-",
        })
    }
}

/// Encapsulates a set of processes managed by the shell as a single unit.
pub struct Job {
    /// The tasks that make up the job.
    tasks: VecDeque<JobTask>,

    /// The id the embedding host gave the job's background task, if it gave one; it stands for
    /// the job wherever a process ID does.
    task_id: Option<sys::process::ProcessId>,

    /// The annotation of the job (e.g., current, previous).
    annotation: JobAnnotation,

    /// The shell-internal ID of the job.
    pub id: usize,

    /// The command line of the job.
    pub command_line: String,

    /// The current operational state of the job.
    pub state: JobState,

    /// The job's status, once it's known to have ended and until it's waited for.
    ended: Option<ExecutionExitCode>,

    /// Whether `jobs` has listed the job as ended.
    reported: bool,
}

impl Display for Job {
    /// Writes the job as bash's `jobs` lists it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}]{:<3}", self.id, self.annotation)?;
        match self.ended.map(u8::from) {
            Some(status) if status != 0 => write!(f, "{:<27}", std::format!("Exit {status}"))?,
            _ => write!(f, "{:<27}", self.state)?,
        }
        f.write_str(&self.command_line)?;
        if matches!(self.state, JobState::Running) {
            f.write_str(" &")?;
        }
        Ok(())
    }
}

impl Job {
    /// Returns a new job object.
    ///
    /// # Arguments
    ///
    /// * `children` - The job's known child processes.
    /// * `command_line` - The command line of the job.
    /// * `state` - The current operational state of the job.
    pub(crate) fn new<I>(tasks: I, command_line: String, state: JobState) -> Self
    where
        I: IntoIterator<Item = JobTask>,
    {
        Self {
            id: 0,
            tasks: tasks.into_iter().collect(),
            task_id: None,
            annotation: JobAnnotation::None,
            command_line,
            state,
            ended: None,
            reported: false,
        }
    }

    /// The job as a subshell lists it, without its tasks.
    fn listing(&self) -> Self {
        Self {
            id: self.id,
            tasks: VecDeque::new(),
            task_id: self.representative_pid(),
            annotation: self.annotation.clone(),
            command_line: self.command_line.clone(),
            state: self.state.clone(),
            ended: self.ended,
            reported: false,
        }
    }

    /// Whether `name`, a job specification without its `%`, names the job.
    fn is_named(&self, name: &str) -> bool {
        match name {
            "" | "%" | "+" => self.is_current(),
            "-" => self.is_prev(),
            _ => name.parse() == Ok(self.id),
        }
    }

    /// Learns whether the job has ended, keeping its result for `wait`.
    fn refresh(&mut self) {
        if let Ok(Some(result)) = self.poll_done() {
            self.ended = Some(result.map_or_else(
                |error| ExecutionExitCode::from(&error),
                |result| result.exit_code,
            ));
        }
    }

    /// The job with the id its background task's host gave it.
    pub(crate) const fn with_task_id(mut self, task_id: Option<sys::process::ProcessId>) -> Self {
        self.task_id = task_id;
        self
    }

    /// The id the embedding host gave the job's background task, if it gave one.
    pub const fn task_id(&self) -> Option<sys::process::ProcessId> {
        self.task_id
    }

    /// Returns a pid-style string for the job.
    pub fn to_pid_style_string(&self) -> String {
        let display_pid = self
            .representative_pid()
            .map_or(Cow::Borrowed("<pid unknown>"), |pid| {
                Cow::Owned(pid.to_string())
            });
        std::format!("[{}]{}\t{}", self.id, self.annotation, display_pid)
    }

    /// Whether `jobs` has listed the job as ended.
    pub const fn is_reported(&self) -> bool {
        self.reported
    }

    /// Returns the annotation of the job.
    pub fn annotation(&self) -> JobAnnotation {
        self.annotation.clone()
    }

    /// Returns the command name of the job.
    pub fn command_name(&self) -> &str {
        self.command_line
            .split_ascii_whitespace()
            .next()
            .unwrap_or_default()
    }

    /// Returns whether the job is the current job.
    pub const fn is_current(&self) -> bool {
        matches!(self.annotation, JobAnnotation::Current)
    }

    /// Returns whether the job is the previous job.
    pub const fn is_prev(&self) -> bool {
        matches!(self.annotation, JobAnnotation::Previous)
    }

    /// Polls whether the job has completed.
    pub fn poll_done(
        &mut self,
    ) -> Result<Option<Result<ExecutionResult, error::Error>>, error::Error> {
        let mut result = self.ended.take().map(|status| Ok(status.into()));

        tracing::debug!(target: trace_categories::JOBS, "Polling job {} for completion...", self.id);

        while !self.tasks.is_empty() {
            let task = &mut self.tasks[0];
            match task.poll() {
                Some(r) => {
                    self.tasks.remove(0);
                    result = Some(r);
                }
                None => {
                    return Ok(None);
                }
            }
        }

        tracing::debug!(target: trace_categories::JOBS, "Job {} has completed.", self.id);

        self.state = JobState::Done;

        Ok(result)
    }

    /// Waits for the job to complete.
    pub async fn wait(&mut self) -> Result<ExecutionResult, error::Error> {
        let mut result = self.ended.take().unwrap_or_default().into();

        while let Some(task) = self.tasks.back_mut() {
            match task.wait().await? {
                JobTaskWaitResult::Completed(execution_result) => {
                    result = execution_result;
                    self.tasks.pop_back();
                }
                JobTaskWaitResult::Stopped => {
                    self.state = JobState::Stopped;
                    return Ok(ExecutionResult::stopped());
                }
            }
        }

        self.state = JobState::Done;

        Ok(result)
    }

    /// Moves the job to execute in the background.
    pub fn move_to_background(&mut self) -> Result<(), error::Error> {
        self.continue_job()
    }

    /// Moves the job to execute in the foreground.
    pub fn move_to_foreground(&mut self) -> Result<(), error::Error> {
        // The job gets the terminal before it's continued, so that it doesn't find itself in the
        // background and stop again on reading from the terminal. (Without a terminal, as in a
        // script that enables job control, there's none to give it, and it's continued anyway.)
        if let Some(pgid) = self.own_process_group()
            && let Err(err) = sys::terminal::move_to_foreground(pgid)
        {
            tracing::debug!(target: trace_categories::JOBS, "not giving job {} the terminal: {err}", self.id);
        }

        self.continue_job()
    }

    /// Continues the job, and records it running.
    fn continue_job(&mut self) -> Result<(), error::Error> {
        if matches!(self.state, JobState::Stopped) {
            self.continue_processes()?;
            self.state = JobState::Running;
        } else {
            // As bash does for `fg`, continue it anyway: it may have been stopped without the
            // shell noticing yet (e.g., by reading from the terminal in the background).
            let _ = self.continue_processes();
        }

        Ok(())
    }

    /// Continues the job's stopped processes: all of its process group, if it has one.
    fn continue_processes(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::continue_process_group(pgid)
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::continue_process(pid)
        } else {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }
    }

    /// Checks whether the job can be signaled.
    pub fn check_signalable(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::check_process_group_signalable(pgid)
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::check_signalable(pid)
        } else {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }
    }

    /// Kills the job: sends the signal to all of its process group, if it has one. A job sent
    /// SIGTERM or SIGHUP is also continued, so that it acts on it if it's stopped.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal to send to the job.
    pub fn kill(&mut self, signal: traps::TrapSignal) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::kill_process_group(pgid, signal)?;
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::kill_process(pid, signal)?;
        } else {
            return Err(error::ErrorKind::FailedToSendSignal.into());
        }

        // As bash does, continue a stopped job sent SIGTERM or SIGHUP, so that it acts on it;
        // and one not known to be stopped, which may have stopped without the shell's noticing.
        if sys::signal::continue_stopped_on(signal) {
            self.continue_job()?;
        }

        Ok(())
    }

    /// Tries to retrieve a "representative" pid for the job: its first process's, or else the
    /// id of its background task.
    pub fn representative_pid(&self) -> Option<sys::process::ProcessId> {
        for task in &self.tasks {
            match task {
                JobTask::External(p) => {
                    if let Some(pid) = p.pid() {
                        return Some(pid);
                    }
                }
                JobTask::Internal(_) => (),
            }
        }
        self.task_id
    }

    /// Tries to retrieve the process group ID (PGID) of the job: that of its own process group,
    /// if it has one, or else its representative pid; a background task's id is none.
    pub fn process_group_id(&self) -> Option<sys::process::ProcessId> {
        self.own_process_group().or_else(|| {
            self.representative_pid()
                .filter(|pid| self.task_id != Some(*pid))
        })
    }

    /// Returns the job's own process group, if it has one: under job control, its processes
    /// run in a group of their own, which needn't be led by the first of them.
    fn own_process_group(&self) -> Option<sys::process::ProcessId> {
        self.tasks.iter().find_map(|task| match task {
            JobTask::External(child) => child.pgid(),
            JobTask::Internal(_) => None,
        })
    }
}

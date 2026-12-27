//! The conversations' tasks on this device.
//!
//! ```text
//! run, send ----> Open::tell --> Connection --> session::run
//! page's send --/     |              ^               |
//!                     v              |               v
//!                 the task's lines   +-- offer, answer <--> the plugin
//! ```
//!
//! A task is what its files hold, `sd1.json` and `sd1.png` in the
//! conversation's `skydive` directory: it outlasts its connections and this
//! program. A connection works on it from a text it is told until Skydive
//! stops, and the next one goes on from the memory the last one left.
//!
//! A command of the agent follows each connection the agent begins, and its
//! end wakes the agent. None follows one the user begins in the window, whose
//! end leaves a notice, which the plugin tells the agent.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::{
    sync::{Notify, oneshot, watch},
    task::JoinSet,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use jush_command_package_skydive_protocol::skydive::{
    Answer, Notice, Offer, SkydiveMessage, Speaker, Task, TaskId, TaskLine, TaskState,
};
use jush_command_protocol::ResidentSequence;
use jush_command_sdk::{Announcer, Messages, Numbers};
use jush_live_view_coding::Picture;
use jush_live_view_protocol::{LiveActivity, Platform};
use jush_shared_openh264::Codec;

use crate::{
    error::SkydiveError,
    memory::Memory,
    pictures::{self, Pictures},
    program::Program,
    session,
    surface::Surface,
    terms::Terms,
    text,
};

/// The conversation's directory of its tasks' files, in its scratch directory.
const DIRECTORY: &str = "skydive";
/// Why a task that worked when this program ended has failed.
const CUT_OFF: &str = "Jush restarted on this device while it worked";

/// A task's file.
#[derive(Serialize, Deserialize, garde::Validate)]
#[serde(deny_unknown_fields)]
struct Record {
    #[garde(dive)]
    task: Task,
    /// Its surface; its address alone before a program could be one.
    #[serde(alias = "address")]
    #[garde(skip)]
    screen: Named,
    #[serde(default)]
    #[garde(skip)]
    terms: Terms,
    /// How many windows it had.
    #[garde(skip)]
    windows: u32,
    #[garde(skip)]
    memory: Memory,
    #[garde(skip)]
    unheard: Vec<String>,
    #[garde(skip)]
    unfollowed: Unfollowed,
}

/// The surface a task works on, as the agent named it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Named {
    /// One that listens at this address.
    Address(String),
    /// The program to start, and the directory it runs in.
    Program { command: String, cwd: PathBuf },
}

/// A task's surface, for each of its connections to take.
struct Screen {
    named: Named,
    /// The program that is the surface; none for an address.
    program: Option<Program>,
}

impl Screen {
    fn new(named: Named) -> Self {
        let program = match &named {
            Named::Address(_) => None,
            Named::Program { command, cwd } => Some(Program::new(command.clone(), cwd.clone())),
        };
        Self { named, program }
    }

    /// Its program gets the environment of the agent's command.
    fn set_env(&self, env: Option<BTreeMap<String, String>>) {
        if let (Some(program), Some(env)) = (&self.program, env) {
            program.set_env(env);
        }
    }
}

/// The connections of a task the user began, which no command of the agent
/// follows.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unfollowed {
    /// The line the running one started with; none while the task does not
    /// work or a command follows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<usize>,
    /// How those before ended, until the agent was told.
    notices: Vec<Notice>,
}

impl Unfollowed {
    /// `task` stopped working: a connection the user began leaves a notice.
    ///
    /// None is left when the agent stopped it, who knows, nor when the user
    /// did, unless the agent told it something meanwhile and so waits for its
    /// end.
    fn ended(&mut self, task: &Task) {
        let Some(since) = self.since.take() else { return };
        let told = match task.stopped_by {
            Some(Speaker::Agent) => false,
            Some(Speaker::User) => task.lines[since..].iter().any(|line| line.by == Speaker::Agent),
            Some(Speaker::Skydive) | None => true,
        };
        if told {
            self.notices.push(Notice {
                id: Uuid::new_v4().to_string(),
                at: task.ended_at.unwrap_or_else(now),
                surface: task.surface.clone(),
                text: text::went_on(task, since),
            });
        }
    }
}

/// A task of a conversation on this device.
pub struct Open {
    pub conversation: String,
    pub id: TaskId,
    directory: PathBuf,
    screen: Screen,
    pub terms: Terms,
    task: watch::Sender<Task>,
    /// The screen's last picture: all the while the task works, and then for
    /// as long as a window shows it.
    picture: Shown,
    activity: watch::Sender<LiveActivity>,
    memory: Mutex<Memory>,
    /// What the task was told and its memory does not hold yet. A connection
    /// that fails may leave some, which the next one says first.
    unheard: Mutex<Vec<String>>,
    /// Changes with the task, in its lock.
    unfollowed: Mutex<Unfollowed>,
    windows: Mutex<u32>,
    connection: Mutex<Option<Arc<Connection>>>,
    /// Held while a connection starts, so two texts at once start one.
    starting: tokio::sync::Mutex<()>,
    /// Held while one of its files is written.
    saving: tokio::sync::Mutex<()>,
    /// Cancelled once the conversation let the task go.
    pub released: CancellationToken,
}

/// A task's connection, as those outside it reach it.
#[derive(Default)]
pub struct Connection {
    line: Mutex<Line>,
    /// Wakes the session for what it is told.
    pub told: Notify,
    pub stop: CancellationToken,
    /// Who cancelled `stop`, or why it was cut off.
    stopped: OnceLock<Result<Speaker, &'static str>>,
}

#[derive(Default)]
struct Line {
    /// What Skydive is to be told and was not yet.
    said: VecDeque<String>,
    /// Nothing more is taken: Skydive stopped.
    closing: bool,
    /// The offer that waits for its answer.
    offer: Option<(Offer, oneshot::Sender<Answer>)>,
}

impl Connection {
    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().expect("the connection's state is intact")
    }

    /// The next text to tell Skydive.
    pub fn said(&self) -> Option<String> {
        self.line().said.pop_front()
    }

    /// Takes nothing more, unless a text waits already: false then.
    pub fn close(&self) -> bool {
        let mut line = self.line();
        line.closing = line.said.is_empty();
        line.closing
    }

    /// Takes nothing more, whatever waits.
    pub fn end(&self) {
        let mut line = self.line();
        line.closing = true;
        line.offer = None;
    }
}

/// Now, in milliseconds since the Unix epoch.
pub fn now() -> u64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(unix.as_millis()).unwrap_or(u64::MAX)
}

impl Open {
    fn new(conversation: &str, directory: PathBuf, record: Record, screen: Screen, picture: Shown) -> Self {
        Self {
            conversation: conversation.to_owned(),
            id: record.task.id.clone(),
            directory,
            screen,
            terms: record.terms,
            task: watch::Sender::new(record.task),
            picture,
            activity: watch::Sender::new(LiveActivity { active: false, point: None }),
            memory: Mutex::new(record.memory),
            unheard: Mutex::new(record.unheard),
            unfollowed: Mutex::new(record.unfollowed),
            windows: Mutex::new(record.windows),
            connection: Mutex::default(),
            starting: tokio::sync::Mutex::default(),
            saving: tokio::sync::Mutex::default(),
            released: CancellationToken::new(),
        }
    }

    /// The task as it is, and as it changes.
    pub fn task(&self) -> watch::Receiver<Task> {
        self.task.subscribe()
    }

    pub fn picture(&self) -> watch::Receiver<Option<Arc<Picture>>> {
        self.picture.subscribe()
    }

    /// Where Skydive last acted, in the picture's own pixels.
    pub fn activity(&self) -> &watch::Sender<LiveActivity> {
        &self.activity
    }

    pub fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().expect("the task's memory is intact")
    }

    fn unheard(&self) -> MutexGuard<'_, Vec<String>> {
        self.unheard.lock().expect("what the task was told is intact")
    }

    fn unfollowed(&self) -> MutexGuard<'_, Unfollowed> {
        self.unfollowed.lock().expect("what the agent is to hear of is intact")
    }

    /// Whether the user began the running connection, so that its end leaves
    /// a notice.
    pub fn is_unfollowed(&self) -> bool {
        self.unfollowed().since.is_some()
    }

    /// Whether there is something the agent was not told yet.
    fn is_notifying(&self) -> bool {
        !self.unfollowed().notices.is_empty()
    }

    /// What the agent was not told yet, once the task's file holds it: told
    /// again after this program ended, each has the same id.
    pub async fn notices(&self) -> Vec<Notice> {
        let notices = self.unfollowed().notices.clone();
        self.save().await;
        notices
    }

    /// The agent was told the notice `id`.
    pub async fn notified(&self, id: &str) {
        self.unfollowed().notices.retain(|notice| notice.id != id);
        self.save().await;
    }

    /// The task's memory holds `text`, which it was told.
    pub fn heard(&self, text: &str) {
        let mut unheard = self.unheard();
        if let Some(at) = unheard.iter().position(|told| told == text) {
            unheard.remove(at);
        }
    }

    fn connection(&self) -> Option<Arc<Connection>> {
        self.connection.lock().expect("the task's connection is intact").clone()
    }

    /// Adds a text to the task. Skydive plans anew on every picture, so it may
    /// write what it just wrote once more: that is the same text.
    pub fn wrote(&self, by: Speaker, text: &str) {
        self.task.send_if_modified(|task| {
            let again = by == Speaker::Skydive && task.lines.last().is_some_and(|last| last.by == by && last.text == text);
            if !again {
                task.lines.push(TaskLine { by, text: text.to_owned() });
            }
            !again
        });
    }

    /// Tells the running connection `text`; false when none takes it.
    fn tell(&self, by: Speaker, text: &str) -> bool {
        let Some(connection) = self.connection() else { return false };
        {
            let mut line = connection.line();
            if line.closing {
                return false;
            }
            line.said.push_back(text.to_owned());
            // In the lock, so the texts stand in the order Skydive hears
            // them in.
            self.unheard().push(text.to_owned());
            self.wrote(by, text);
        }
        connection.told.notify_one();
        true
    }

    /// Resolves once the task does not work.
    pub async fn ended(&self) {
        let mut task = self.task.subscribe();
        // The sender lives as long as the task.
        let _task = task.wait_for(|task| task.state != TaskState::Working).await;
    }

    /// Its conversation let the task go, and with it its screen's program,
    /// which is gone once this answers.
    async fn let_go(&self) {
        self.released.cancel();
        if let Some(program) = &self.screen.program {
            program.end().await;
        }
    }

    /// Ends the task's connection, if it has one.
    pub async fn stop(&self, by: Speaker) {
        self.end_connection(Ok(by)).await;
    }

    async fn end_connection(&self, stopped: Result<Speaker, &'static str>) {
        if let Some(connection) = self.connection() {
            let _first = connection.stopped.set(stopped);
            connection.stop.cancel();
        }
        self.ended().await;
    }

    /// What its connection offers OpenAI, until it is answered.
    pub fn offer(&self) -> Option<Offer> {
        self.connection()?.line().offer.as_ref().map(|(offer, _)| offer.clone())
    }

    /// Hands `answer` to the connection `attempt`; one that is over hears
    /// nothing.
    pub fn answer(&self, attempt: &str, answer: Answer) {
        let Some(connection) = self.connection() else { return };
        let taken = connection.line().offer.take_if(|(offer, _)| offer.attempt == attempt);
        if let Some((_, answered)) = taken {
            let _ended = answered.send(answer);
        }
    }

    /// The user closed window `number`: the task stops. A window that opened
    /// since stays.
    pub async fn close(&self, number: u32) {
        let closed = self.task.send_if_modified(|task| task.window.take_if(|window| *window == number).is_some());
        if closed {
            self.stop(Speaker::User).await;
            self.save().await;
        }
    }

    /// Closes the window unless the task works; answers whether it did.
    async fn put_away(&self) -> bool {
        let closed =
            self.task.send_if_modified(|task| task.state != TaskState::Working && task.window.take().is_some());
        if closed {
            self.save().await;
        }
        closed
    }

    fn picture_file(&self) -> PathBuf {
        self.directory.join(format!("{}.png", self.id.as_str()))
    }

    pub fn log_file(&self) -> PathBuf {
        self.directory.join(format!("{}.jsonl", self.id.as_str()))
    }

    /// Writes the screen as it is to the task's picture file, which the task
    /// then names.
    pub async fn save_picture(&self) {
        let _turn = self.saving.lock().await;
        let Some(picture) = self.picture.borrow().clone() else { return };
        let file = self.picture_file();
        let path = file.clone();
        let written = tokio::task::spawn_blocking(move || {
            if let Some(directory) = path.parent() {
                std::fs::create_dir_all(directory)?;
            }
            pictures::save(&picture, &path)
        });
        match written.await.map_err(io::Error::other).flatten() {
            Ok(()) => {
                let file = file.to_string_lossy().into_owned();
                self.task.send_if_modified(|task| task.picture.replace(file.clone()).as_ref() != Some(&file));
            }
            Err(error) => {
                tracing::error!(event = "skydive_task.failed", op = "save_picture", task = self.id.as_str(), %error, "a task's picture was not saved");
            }
        }
    }

    /// Shows the task's last picture to a window that opens on a task no
    /// connection works on.
    pub async fn show_picture(&self) {
        if self.picture.borrow().is_some() || self.task.borrow().picture.is_none() {
            return;
        }
        let file = self.picture_file();
        match tokio::task::spawn_blocking(move || pictures::load(&file)).await.map_err(io::Error::other).flatten() {
            Ok(picture) => {
                self.picture.send_if_modified(|shown| {
                    let absent = shown.is_none();
                    if absent {
                        *shown = Some(Arc::new(picture));
                    }
                    absent
                });
            }
            // Its files were cleaned up.
            Err(error) => {
                tracing::info!(event = "skydive_task.no_picture", task = self.id.as_str(), %error, "a task's last picture is not there");
            }
        }
    }

    /// Lets the picture go when neither a connection nor a window needs it.
    pub fn rest(&self) {
        if self.connection().is_none() && self.picture.receiver_count() == 0 {
            self.picture.send_replace(None);
        }
    }

    /// Writes the task's file as the task is now.
    pub async fn save(&self) {
        let _turn = self.saving.lock().await;
        let record = Record {
            task: self.task.borrow().clone(),
            screen: self.screen.named.clone(),
            terms: self.terms.clone(),
            windows: *self.windows.lock().expect("the count of windows is intact"),
            memory: self.memory().clone(),
            unheard: self.unheard().clone(),
            unfollowed: self.unfollowed().clone(),
        };
        let path = self.directory.join(format!("{}.json", self.id.as_str()));
        if let Err(error) = write(&path, &record).await {
            tracing::error!(event = "skydive_task.failed", op = "save", task = self.id.as_str(), %error, "a task was not saved");
        }
    }

    /// The task works from now, told `text`.
    fn begin(&self, by: Speaker, text: &str) -> Arc<Connection> {
        let connection = Arc::new(Connection::default());
        {
            let mut unheard = self.unheard();
            unheard.push(text.to_owned());
            connection.line().said.extend(unheard.iter().cloned());
        }
        // Held until the task works, so what the connection is told comes
        // after what it began with.
        let mut running = self.connection.lock().expect("the task's connection is intact");
        self.task.send_modify(|task| {
            task.state = TaskState::Working;
            task.started_at = now();
            task.ended_at = None;
            task.stopped_by = None;
            task.failure = None;
            task.log = Some(self.log_file().to_string_lossy().into_owned());
            self.unfollowed().since = (by == Speaker::User).then_some(task.lines.len());
            task.lines.push(TaskLine { by, text: text.to_owned() });
            if task.window.is_none() {
                let mut windows = self.windows.lock().expect("the count of windows is intact");
                *windows += 1;
                task.window = Some(*windows);
            }
        });
        *running = Some(connection.clone());
        drop(running);
        self.activity.send_modify(|activity| activity.active = true);
        connection
    }

    /// The connection ended, for this reason when it failed.
    async fn end(&self, connection: &Connection, result: Result<(), String>) {
        connection.end();
        self.save_picture().await;
        *self.connection.lock().expect("the task's connection is intact") = None;
        self.activity.send_replace(LiveActivity { active: false, point: None });
        let stopped = result.and_then(|()| {
            connection.stopped.get().copied().unwrap_or(Ok(Speaker::Skydive)).map_err(str::to_owned)
        });
        self.task.send_modify(|task| {
            task.ended_at = Some(now());
            task.stopped_by = stopped.as_ref().ok().copied();
            task.failure = stopped.err();
            task.state = if task.failure.is_some() { TaskState::Failed } else { TaskState::Stopped };
            // In the lock: the next connection may begin once this shows.
            self.unfollowed().ended(task);
        });
        self.save().await;
        self.rest();
    }
}

async fn write(path: &Path, record: &Record) -> io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    if let Some(directory) = path.parent() {
        tokio::fs::create_dir_all(directory).await?;
    }
    let partial = path.with_extension("json.partial");
    tokio::fs::write(&partial, bytes).await?;
    tokio::fs::rename(&partial, path).await
}

type Opened = BTreeMap<u64, Arc<Open>>;

/// Every conversation's tasks on this device.
pub struct Tasks {
    /// Read from their files as a conversation is first heard of.
    conversations: Mutex<HashMap<String, Opened>>,
    /// The runner's scratch root, whose directories are the conversations';
    /// none for a program without an installation.
    scratch_root: Option<PathBuf>,
    codec: Arc<dyn Codec>,
    numbers: OnceLock<Numbers>,
    announcer: Announcer,
    running: TaskTracker,
    stopping: CancellationToken,
}

impl Tasks {
    pub fn new(scratch_root: Option<PathBuf>, codec: Arc<dyn Codec>) -> Arc<Self> {
        let running = TaskTracker::new();
        let stopping = CancellationToken::new();
        Arc::new_cyclic(|tasks: &Weak<Self>| {
            let tasks = tasks.clone();
            let message = move |conversation: &str| {
                let tasks = tasks.upgrade().map(|tasks| tasks.of(conversation)).unwrap_or_default();
                let message = SkydiveMessage {
                    offering: tasks.iter().filter(|task| task.offer().is_some()).map(|task| task.id.clone()).collect(),
                    notifying: tasks.iter().filter(|task| task.is_notifying()).map(|task| task.id.clone()).collect(),
                };
                serde_json::to_value(message).expect("the message serializes")
            };
            Self {
                conversations: Mutex::default(),
                scratch_root,
                codec,
                numbers: OnceLock::new(),
                announcer: Announcer::start(&running, stopping.clone(), message),
                running,
                stopping,
            }
        })
    }

    pub fn attach_numbers(&self, numbers: Numbers) {
        // The SDK gives the source once per connection, before any call.
        let _first = self.numbers.set(numbers);
    }

    pub fn attach_messages(&self, messages: Messages) {
        self.announcer.attach(messages);
    }

    pub fn codec(&self) -> &Arc<dyn Codec> {
        &self.codec
    }

    /// The conversations that have a task at work, which this program waits
    /// for before it makes room for a newer one. A stopped task's screen's
    /// program does not hold it: the newer one starts its own when the task
    /// goes on, and two would work on one screen.
    pub fn working(&self) -> Vec<String> {
        let conversations = self.conversations.lock().expect("the registry is intact");
        let mut names: Vec<String> = conversations
            .iter()
            .filter(|(_, tasks)| tasks.values().any(|task| task.connection().is_some()))
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    fn directory(&self, conversation: &str) -> PathBuf {
        jush_command_protocol::scratch_directory(self.scratch_root.as_deref(), conversation).join(DIRECTORY)
    }

    /// `conversation`'s tasks, by number.
    pub fn of(&self, conversation: &str) -> Vec<Arc<Open>> {
        self.with(conversation, |tasks| tasks.values().cloned().collect())
    }

    pub fn get(&self, conversation: &str, id: &TaskId) -> Result<Arc<Open>, SkydiveError> {
        self.with(conversation, |tasks| tasks.get(&id.number()).cloned())
            .ok_or_else(|| SkydiveError::NotFound(id.clone()))
    }

    fn with<T>(&self, conversation: &str, look: impl FnOnce(&mut Opened) -> T) -> T {
        let mut conversations = self.conversations.lock().expect("the registry is intact");
        let tasks = conversations.entry(conversation.to_owned()).or_insert_with(|| {
            let tasks = read(conversation, &self.directory(conversation));
            // What the last program left untold, or left by ending.
            if tasks.values().any(|open| open.is_notifying()) {
                self.announcer.announce(conversation);
            }
            tasks
        });
        look(tasks)
    }

    /// Closes the window of each of `conversation`'s tasks that does not work
    /// and is not `looked` at, and answers the tasks whose window stays. What
    /// the agent could not be told before is announced again.
    pub async fn tidy(&self, conversation: &str, looked: impl Fn(&Open) -> bool + Send + Sync) -> Vec<TaskId> {
        let mut left = Vec::new();
        let mut changed = false;
        for open in self.of(conversation) {
            changed |= open.is_notifying();
            if open.task.borrow().window.is_none() {
                continue;
            }
            if !looked(&open) && open.put_away().await {
                changed = true;
            } else {
                left.push(open.id.clone());
            }
        }
        if changed {
            self.announcer.announce(conversation);
        }
        left
    }

    /// Hands a new task to Skydive on the surface `named`, whose program gets
    /// the environment `env`, on `terms`; answers it and how many lines it
    /// starts with.
    pub async fn run(
        self: &Arc<Self>,
        conversation: &str,
        text: &str,
        named: Named,
        terms: Terms,
        env: BTreeMap<String, String>,
        cancel: &CancellationToken,
    ) -> Result<(Arc<Open>, usize), SkydiveError> {
        let picture = Shown::new(None);
        let screen = Screen::new(named.clone());
        screen.set_env(Some(env));
        let connected = self.connect(&screen, terms.platform(), &picture, cancel).await?;
        let numbers = self
            .numbers
            .get()
            .ok_or_else(|| SkydiveError::Io(io::Error::other("the numbers stream is not open")))?;
        let number = cancel
            .run_until_cancelled(numbers.draw(conversation, ResidentSequence::Skydive, 1))
            .await
            .ok_or(SkydiveError::Cancelled)?
            .map_err(|error| SkydiveError::Io(io::Error::other(error)))?;
        let task = Task {
            id: TaskId::numbered(number),
            surface: connected.surface.name.clone(),
            state: TaskState::Stopped,
            started_at: now(),
            ended_at: None,
            lines: Vec::new(),
            stopped_by: None,
            failure: None,
            picture: None,
            log: None,
            window: None,
        };
        let record = Record {
            task,
            screen: named,
            terms,
            windows: 0,
            memory: Memory::default(),
            unheard: Vec::new(),
            unfollowed: Unfollowed::default(),
        };
        let open = Arc::new(Open::new(conversation, self.directory(conversation), record, screen, picture));
        self.with(conversation, |tasks| tasks.insert(number, open.clone()));
        let lines = self.start(&open, connected, Speaker::Agent, text);
        Ok((open, lines))
    }

    /// Tells `open` something: a connection that works on it hears it, and
    /// else one starts, which answers how many lines the task has then. A
    /// screen's program that has to start gets the environment `env`, or the
    /// one it had.
    pub async fn send(
        self: &Arc<Self>,
        open: &Arc<Open>,
        by: Speaker,
        text: &str,
        env: Option<BTreeMap<String, String>>,
        cancel: &CancellationToken,
    ) -> Result<Option<usize>, SkydiveError> {
        loop {
            if open.tell(by, text) {
                open.save().await;
                return Ok(None);
            }
            tokio::select! {
                () = cancel.cancelled() => return Err(SkydiveError::Cancelled),
                () = open.ended() => {}
            }
            let _starting = cancel.run_until_cancelled(open.starting.lock()).await.ok_or(SkydiveError::Cancelled)?;
            if open.connection().is_some() {
                continue;
            }
            open.screen.set_env(env);
            let connected = self.connect(&open.screen, open.terms.platform(), &open.picture, cancel).await?;
            // Nothing would end a connection of a task its conversation let go.
            if open.released.is_cancelled() {
                return Err(SkydiveError::NotFound(open.id.clone()));
            }
            return Ok(Some(self.start(open, connected, by, text)));
        }
    }

    /// Takes the surface `screen`, which shows at `picture`, with the keys of
    /// `platform`.
    async fn connect(
        &self,
        screen: &Screen,
        platform: Platform,
        picture: &Shown,
        cancel: &CancellationToken,
    ) -> Result<Connected, SkydiveError> {
        let load = cancel
            .run_until_cancelled(self.codec.library())
            .await
            .ok_or(SkydiveError::Cancelled)?
            .map_err(|error| SkydiveError::Io(io::Error::other(error)))?;
        // Hears of the pictures from here on, not of the one an earlier
        // connection left.
        let shown = picture.subscribe();
        let (seen, pictures) = pictures::start(load, picture.clone());
        let connect = async {
            let stream = match (&screen.program, &screen.named) {
                (Some(program), _) => program.connect(&self.running).await?,
                (None, Named::Address(address)) => jush_shared_local_socket::connect(address, cancel).await?,
                (None, Named::Program { .. }) => unreachable!("a named program is there"),
            };
            Surface::connect(stream, platform, seen, cancel).await
        };
        let surface = connect.await.map_err(|error| {
            if cancel.is_cancelled() {
                return SkydiveError::Cancelled;
            }
            let (Named::Address(name) | Named::Program { command: name, .. }) = &screen.named;
            SkydiveError::SurfaceGone { screen: name.clone(), reason: error.to_string() }
        })?;
        Ok(Connected { surface, pictures, shown })
    }

    fn start(self: &Arc<Self>, open: &Arc<Open>, connected: Connected, by: Speaker, text: &str) -> usize {
        // A program that started again may show another screen.
        open.task.send_modify(|task| task.surface.clone_from(&connected.surface.name));
        let connection = open.begin(by, text);
        let lines = open.task.borrow().lines.len();
        let tasks = self.clone();
        let open = open.clone();
        self.announcer.announce(&open.conversation);
        self.running.spawn(async move {
            open.save().await;
            let result = session::run(&tasks, &open, &connection, connected).await;
            if let Err(reason) = &result {
                tracing::warn!(event = "skydive_task.failed", op = "session", task = open.id.as_str(), reason, "a task's connection failed");
            }
            open.end(&connection, result).await;
            if open.is_notifying() {
                tasks.announcer.announce(&open.conversation);
            }
        });
        lines
    }

    /// Asks the plugin to have `offer` answered.
    pub fn offer(&self, open: &Open, connection: &Connection, offer: Offer) -> oneshot::Receiver<Answer> {
        let (answered, answer) = oneshot::channel();
        connection.line().offer = Some((offer, answered));
        self.announcer.announce(&open.conversation);
        answer
    }

    /// `conversation` lets this device go: its tasks end. Their files go
    /// with its scratch directory.
    pub async fn release(&self, conversation: &str) {
        let tasks = self.conversations.lock().expect("the registry is intact").remove(conversation);
        for task in tasks.into_iter().flat_map(Opened::into_values) {
            task.stop(Speaker::Agent).await;
            task.let_go().await;
        }
    }

    /// This program ends, and with it the connections, which are cut off.
    pub async fn close_all(&self) {
        let tasks: Vec<Arc<Open>> =
            self.conversations.lock().expect("the registry is intact").values().flat_map(Opened::values).cloned().collect();
        // Together: this program has little time to end.
        let mut ending = JoinSet::new();
        for task in tasks {
            ending.spawn(async move {
                task.end_connection(Err(CUT_OFF)).await;
                task.let_go().await;
            });
        }
        ending.join_all().await;
        self.stopping.cancel();
        self.running.close();
        self.running.wait().await;
    }
}

/// Where a screen's last picture shows.
type Shown = watch::Sender<Option<Arc<Picture>>>;

/// A surface this program took, for a connection to work on.
pub struct Connected {
    pub surface: Surface,
    pub pictures: Pictures,
    /// Changes with each picture of the surface.
    pub shown: watch::Receiver<Option<Arc<Picture>>>,
}

/// The tasks `directory` holds. A file that does not read is reported and
/// left as it is.
fn read(conversation: &str, directory: &Path) -> Opened {
    let failed = |path: &Path, error: &dyn std::fmt::Display| {
        tracing::error!(event = "skydive_task.failed", op = "read", path = %path.display(), %error, "a task was not read");
    };
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Opened::new(),
        Err(error) => {
            failed(directory, &error);
            return Opened::new();
        }
    };
    let mut tasks = Opened::new();
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let record = std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| jush_shared_types::decode_slice::<Record>(&bytes).map_err(|error| error.to_string()));
        match record {
            Ok(mut record) => {
                // The program that worked on it is gone.
                if record.task.state == TaskState::Working {
                    record.task.state = TaskState::Failed;
                    record.task.failure = Some(CUT_OFF.to_owned());
                    record.task.ended_at = Some(now());
                    record.unfollowed.ended(&record.task);
                }
                let number = record.task.id.number();
                let screen = Screen::new(record.screen.clone());
                tasks.insert(number, Arc::new(Open::new(conversation, directory.to_owned(), record, screen, Shown::new(None))));
            }
            Err(error) => failed(&path, &error),
        }
    }
    tasks
}

//! A program that is a surface over its stdin and stdout
//! (`jush skydive run --via`), such as one that shows a remote desktop.
//!
//! ```text
//! session --> Surface <== a connection ==> serve <-- stdout -- the program
//!                                   |                           ^
//!                                   +---------- stdin ----------+
//! ```
//!
//! The program outlasts the connections of its task: Skydive stops with a
//! question, and the answer goes on with the screen as it was left. Each
//! connection says hello, and the program answers with its screen anew. What
//! it wrote before that answer is of the time nobody looked, and is dropped.
//!
//! A program that ended starts again with the next connection.

use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use jush_live_view::frames;
use jush_live_view_protocol::{CONTROL_FRAME, FrameError, FrameSplitter, raw_kind, surface::SurfaceMessage};
use jush_shared_local_socket::Stream;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, DuplexStream},
    process::{ChildStdin, Command},
    sync::mpsc,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::{
    sync::{CancellationToken, DropGuard},
    task::{AbortOnDropHandle, TaskTracker},
};

/// What a connection holds of the program's bytes before the program waits.
const HELD: usize = 1024 * 1024;
/// How long the program runs on after its last connection, as a browser keeps
/// its agent's tabs: a question may wait for the user, and a program nobody
/// comes back to must not run until the conversation ends.
const KEPT: Duration = Duration::from_secs(30 * 60);
/// How long the program may take to end once its stdin does, before it is
/// killed. This program itself has five seconds to end, of which a task's
/// connection may take four.
const ENDS: Duration = Duration::from_millis(500);
/// How long the program's last words are still read once it ended: a program of
/// its own may hold its pipes open.
const LAST_WORDS: Duration = Duration::from_millis(250);
/// The end of the program's stderr that a failure shows, in bytes: a few
/// lines of a traceback.
const SHOWN: usize = 2000;
/// Marks a job's processes, which a stop of the job ends
/// (`crates/runner-process/src/process.rs`). The program is the task's, not
/// the job's that started it.
const JOB_ID_ENV: &str = "JUSH_JOB_ID";

/// A program that is a surface; dropping it ends the program.
pub struct Program {
    command: String,
    cwd: PathBuf,
    /// The environment of the agent's last command for the task; none before
    /// one, as for a task read from its file, whose program gets this one's.
    env: Mutex<Option<BTreeMap<String, String>>>,
    /// Takes the running program's next connection.
    running: tokio::sync::Mutex<Option<mpsc::Sender<DuplexStream>>>,
    stop: CancellationToken,
    /// What serves it, until the program is gone.
    serving: TaskTracker,
    _ends: DropGuard,
}

impl Program {
    /// The program `command`, words as a shell splits them, which runs in
    /// `cwd`.
    pub fn new(command: String, cwd: PathBuf) -> Self {
        let stop = CancellationToken::new();
        Self {
            command,
            cwd,
            env: Mutex::default(),
            running: tokio::sync::Mutex::default(),
            serving: TaskTracker::new(),
            _ends: stop.clone().drop_guard(),
            stop,
        }
    }

    /// Gives the program the environment `env` when it next starts.
    pub fn set_env(&self, mut env: BTreeMap<String, String>) {
        env.remove(JOB_ID_ENV);
        *self.env.lock().expect("the program's environment is intact") = Some(env);
    }

    /// Ends it for good, and answers once it is gone.
    pub async fn end(&self) {
        self.stop.cancel();
        self.serving.close();
        self.serving.wait().await;
    }

    /// Connects to it, and starts it if it does not run; it is served on
    /// `tasks`.
    pub async fn connect(&self, tasks: &TaskTracker) -> io::Result<Stream> {
        let (ours, theirs) = tokio::io::duplex(HELD);
        let mut running = self.running.lock().await;
        let ours = match &*running {
            Some(connections) => match connections.send(ours).await {
                Ok(()) => return Ok(Box::new(theirs)),
                Err(mpsc::error::SendError(ours)) => ours,
            },
            None => ours,
        };
        let child = self.start()?;
        let (connections, connecting) = mpsc::channel(1);
        connections.try_send(ours).expect("a new channel takes one");
        *running = Some(connections);
        tasks.spawn(self.serving.track_future(serve(child, connecting, self.stop.child_token())));
        Ok(Box::new(theirs))
    }

    fn start(&self) -> io::Result<Box<dyn ChildWrapper>> {
        let words = shlex::split(&self.command).filter(|words| !words.is_empty());
        let words = words.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "it is no command: a quote is open, or it is empty"))?;
        let mut command = Command::new(&words[0]);
        command.args(&words[1..]).current_dir(&self.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(env) = &*self.env.lock().expect("the program's environment is intact") {
            command.env_clear().envs(env);
        }
        let mut command = CommandWrap::from(command);
        command.wrap(KillOnDrop);
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        command.wrap(process_wrap::tokio::JobObject);
        command.spawn().map_err(|error| io::Error::new(error.kind(), format!("{} did not start: {error}", words[0])))
    }
}

/// A connection to the running program.
struct Connection {
    stream: DuplexStream,
    /// Whether the program answered its hello.
    greeted: bool,
}

impl Connection {
    fn new(stream: DuplexStream) -> Self {
        Self { stream, greeted: false }
    }

    /// Reads what the operator says next into `said`; false once it left.
    async fn hear(&mut self, said: &mut BytesMut) -> bool {
        self.stream.read_buf(said).await.is_ok_and(|count| count > 0)
    }

    /// Hands on a frame of the program; one from before its answer goes
    /// nowhere. An operator that left takes none, which `hear` tells.
    async fn give(&mut self, frame: Bytes) {
        self.greeted = self.greeted || is_greeting(&frame);
        if self.greeted {
            let _left = self.stream.write_all(&frame).await;
        }
    }

    /// Tells the operator why the program is gone.
    async fn gone(mut self, reason: &str) {
        let message = frames::control(&SurfaceMessage::Gone { reason: reason.to_owned() });
        let _left = timeout(LAST_WORDS, async {
            self.stream.write_all(&message).await?;
            self.stream.shutdown().await
        })
        .await;
    }
}

/// Whether the whole frame `frame` is a screen's greeting, or says why there
/// is none.
fn is_greeting(frame: &[u8]) -> bool {
    raw_kind(frame) == CONTROL_FRAME
        && matches!(
            jush_shared_types::decode_slice(&frame[5..]),
            // What reads as no message is the operator's to refuse.
            Err(_) | Ok(SurfaceMessage::Screen { .. } | SurfaceMessage::Gone { .. })
        )
}

/// Why the program is no longer served.
enum End {
    /// The task let it go, or nobody came back to it.
    Asked,
    Exited,
    /// It closed its stdout.
    Silent,
    /// It wrote what is no frame.
    Garbled,
}

/// Serves the program's connections, one at a time, until it ends, `stop` is
/// cancelled or nobody came back to it. No process of its group is left then.
async fn serve(mut child: Box<dyn ChildWrapper>, mut connecting: mpsc::Receiver<DuplexStream>, stop: CancellationToken) {
    // Unbounded: an operator gives its next input once the last was taken, so
    // little waits for a program that does not read.
    let (say, said) = mpsc::unbounded_channel();
    let _writing = AbortOnDropHandle::new(tokio::spawn(write(child.stdin().take().expect("stdin is piped"), said)));
    let mut stdout = child.stdout().take().expect("stdout is piped");
    let words = Arc::new(Mutex::new(Vec::new()));
    let mut listening = tokio::spawn(listen(child.stderr().take().expect("stderr is piped"), words.clone()));
    let mut program = FrameSplitter::default();
    let mut connection: Option<Connection> = None;
    let mut left = Instant::now();
    let mut buffer = vec![0; 64 * 1024];
    let mut heard = BytesMut::new();
    let end = loop {
        tokio::select! {
            () = stop.cancelled() => break End::Asked,
            () = sleep_until(left + KEPT), if connection.is_none() => break End::Asked,
            Some(stream) = connecting.recv() => {
                // The operator before left, and its last words, such as to let
                // go of a key, go first.
                if let Some(mut before) = connection.replace(Connection::new(stream)) {
                    let rest = async { while before.hear(&mut heard).await {} };
                    if stop.run_until_cancelled(rest).await.is_none() {
                        break End::Asked;
                    }
                    let _ended = say.send(heard.split().freeze());
                }
            }
            hears = async { connection.as_mut().expect("one is connected").hear(&mut heard).await }, if connection.is_some() => {
                if hears {
                    // A program that reads no more ends, or its marks stay
                    // unanswered.
                    let _ended = say.send(heard.split().freeze());
                } else {
                    connection = None;
                    left = Instant::now();
                }
            }
            read = stdout.read(&mut buffer) => match read {
                Ok(count @ 1..) => match stop.run_until_cancelled(hand_on(&mut program, &buffer[..count], &mut connection)).await {
                    Some(Ok(())) => {}
                    Some(Err(_)) => break End::Garbled,
                    None => break End::Asked,
                },
                _ => break End::Silent,
            },
            _status = child.wait() => break End::Exited,
        }
    };
    if matches!(end, End::Exited) {
        let _held_open = timeout(LAST_WORDS, async {
            while let Ok(count @ 1..) = stdout.read(&mut buffer).await {
                if hand_on(&mut program, &buffer[..count], &mut connection).await.is_err() {
                    break;
                }
            }
        })
        .await;
    }
    connecting.close();
    let mut waiting: Vec<Connection> = connection.into_iter().collect();
    while let Ok(stream) = connecting.try_recv() {
        waiting.push(Connection::new(stream));
    }
    // Its stdin ends, which asks it to end.
    drop(say);
    let status = timeout(ENDS, child.wait()).await;
    // Whatever it started and left goes too.
    let _none_left = child.start_kill();
    let _reaped = child.wait().await;
    if timeout(LAST_WORDS, &mut listening).await.is_err() {
        listening.abort();
    }
    let mut reason = match (end, status) {
        (End::Asked, _) => return,
        (End::Garbled, _) => "it wrote something that is no frame to its stdout; what it logs belongs on stderr".to_owned(),
        (End::Exited | End::Silent, Ok(Ok(status))) => format!("its program ended with {status}"),
        (End::Exited | End::Silent, _) => "its program closed its stdout".to_owned(),
    };
    let words = String::from_utf8_lossy(&words.lock().expect("the program's words are intact")).trim().to_owned();
    if !words.is_empty() {
        reason = format!("{reason}\n{words}");
    }
    tracing::info!(event = "skydive_program.ended", reason, "a screen's program ended by itself");
    for connection in waiting {
        connection.gone(&reason).await;
    }
}

/// Hands on the whole frames of the program once `bytes` came.
async fn hand_on(program: &mut FrameSplitter, bytes: &[u8], connection: &mut Option<Connection>) -> Result<(), FrameError> {
    program.push(bytes);
    while let Some(frame) = program.next_raw()? {
        if let Some(connection) = connection {
            connection.give(frame).await;
        }
    }
    Ok(())
}

/// Writes what the operators say to the program's stdin, which ends with them.
async fn write(mut stdin: ChildStdin, mut said: mpsc::UnboundedReceiver<Bytes>) {
    while let Some(bytes) = said.recv().await {
        if stdin.write_all(&bytes).await.is_err() {
            return;
        }
    }
}

/// Keeps the end of what the program writes to its stderr.
async fn listen(mut stderr: impl AsyncRead + Unpin, words: Arc<Mutex<Vec<u8>>>) {
    let mut buffer = vec![0; 8 * 1024];
    while let Ok(count @ 1..) = stderr.read(&mut buffer).await {
        let mut words = words.lock().expect("the program's words are intact");
        words.extend_from_slice(&buffer[..count]);
        let before = words.len().saturating_sub(SHOWN);
        words.drain(..before);
    }
}

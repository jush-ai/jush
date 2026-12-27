//! One screen of a phone, shown and operated through scrcpy's server
//! (`crates/plugin-mobile/command/src/android/phone.rs`): the phone's own, or a
//! virtual display the server makes, which lasts as long as the session.
//!
//! The server is a program Jush copies to the phone and runs with
//! `app_process` as a shell process, not an installed app. It listens on a
//! local socket of the phone, which adb reaches, over the network as over USB:
//!
//! ```text
//! phone: scrcpy server                    this program
//!   video socket   --H.264--> reader --> thread: decode --> Told::Picture
//!   control socket <--events-- writer <-- Control::send
//!                  --answers-> reader --> Control::paste
//!   standard output ---------> reader --> the virtual display's id
//! ```
//!
//! # Rules
//!
//! - The protocol is the server's own and changes with its version, so the
//!   version is the one the build carries (`build.rs`).
//! - The server listens once for each socket, video first; the byte it sends on
//!   the first says it was listening, not adb.
//! - A touch names the video's size it was made on, and the server drops one
//!   made on another, as after a turn.
//! - Every session has a socket and a server of its own, so one phone shows
//!   several screens at once. Dropping the session closes the sockets, which
//!   ends the server and the virtual display with what runs on it.

use std::{
    collections::VecDeque,
    hash::{BuildHasher as _, Hasher as _},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use openh264::{
    decoder::{Decoder, DecoderConfig},
    formats::YUVSource as _,
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, watch},
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

use jush_live_view_coding::Picture;
use jush_shared_h264::parameters::decodable;
use jush_shared_openh264::Load;

use super::adb::Adb;
use crate::driver::{DriverError, Result};

/// The server's version, which it takes no client of another than.
const VERSION: &str = "5.2";

#[cfg(jush_scrcpy_server)]
const SERVER: Option<(&[u8], &str)> =
    Some((include_bytes!(concat!(env!("OUT_DIR"), "/scrcpy-server")), env!("JUSH_SCRCPY_SERVER_SHA256")));
#[cfg(not(jush_scrcpy_server))]
const SERVER: Option<(&[u8], &str)> = None;

/// How long the server takes to start and to show its screen's size: a phone
/// starts `app_process` in a second or two, a slow one under load in several.
const STARTING: Duration = Duration::from_secs(30);
/// How often a server that starts is asked whether it listens yet.
const LISTENING_POLL: Duration = Duration::from_millis(100);
/// How long a phone may take to say it took a clipboard text.
const CLIPBOARD: Duration = Duration::from_secs(5);
/// How many packets may wait for the decoder. The phone holds back what does
/// not fit, so a slow decoder delays the screen and loses nothing.
const WAITING: usize = 64;
/// From how many waiting packets on the pictures are decoded, as the next
/// ones need them, but not told, so the screen catches up.
const BEHIND: usize = 8;
/// How many pictures in a row may fail to decode, each answered by asking for
/// a whole one, before the stream counts as one this decoder cannot read.
const UNDECODED: u32 = 5;
/// How many of the server's last lines an error of its start quotes.
const QUOTED: usize = 8;

/// Which screen a session shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shows {
    /// The phone's own screen.
    Main,
    /// A new virtual display of the phone's own size and density.
    Virtual,
}

/// What a session tells of its screen, in order, on a thread of its own.
pub enum Told {
    /// The video's size, before its first picture and at each turn.
    Size(u32, u32),
    /// A picture, with its time in microseconds on the phone's clock.
    Picture(Picture, u64),
    /// This many pictures were drawn and not told.
    Missed(u32),
    /// The session ended, and why; the last it tells.
    Ended(String),
}

/// The display a session shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    /// Android's number of it, 0 for the phone's own.
    pub id: u32,
    /// Its natural size in pixels and its pixels per inch, for a virtual one
    /// as the server made it.
    pub made: Option<((u32, u32), u32)>,
}

/// A finger's action, as Android numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finger {
    Down = 0,
    Up = 1,
    Move = 2,
}

/// A clipboard text the phone took.
#[derive(Clone, Default)]
struct Taken {
    /// Its number.
    sequence: i64,
    /// What the clipboard held before, if it held a text.
    before: Option<String>,
}

/// What a session's screen is operated with. Events are queued in the order
/// they are sent and never wait, so one sent as a gesture is dropped still
/// goes out.
#[derive(Clone)]
pub struct Control {
    events: mpsc::UnboundedSender<Vec<u8>>,
    /// The last clipboard text the phone took.
    taken: watch::Receiver<Taken>,
    sequence: Arc<AtomicI64>,
}

impl Control {
    fn send(&self, event: Vec<u8>) -> Result<()> {
        self.events.send(event).map_err(|_| DriverError::Lost("the phone's screen is gone".into()))
    }

    /// A key of Android's number `code` goes down or up with the modifiers
    /// `meta` held.
    pub fn key(&self, code: i32, down: bool, meta: i32) -> Result<()> {
        let mut event = vec![0, u8::from(!down)];
        event.extend(code.to_be_bytes());
        event.extend(0i32.to_be_bytes()); // repeat
        event.extend(meta.to_be_bytes());
        self.send(event)
    }

    /// The finger's `action` at the pixel `at` of the video of `size`.
    pub fn touch(&self, action: Finger, at: (i32, i32), size: (u32, u32)) -> Result<()> {
        // A finger the server makes up a pointer for: -1 is its mouse.
        const FINGER: i64 = -2;
        let side = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX);
        let mut event = vec![2, action as u8];
        event.extend(FINGER.to_be_bytes());
        event.extend(at.0.to_be_bytes());
        event.extend(at.1.to_be_bytes());
        event.extend(side(size.0).to_be_bytes());
        event.extend(side(size.1).to_be_bytes());
        let pressure = if action == Finger::Up { 0 } else { u16::MAX };
        event.extend(pressure.to_be_bytes());
        event.extend(0i32.to_be_bytes()); // the button that changed
        event.extend(0i32.to_be_bytes()); // the buttons held
        self.send(event)
    }

    /// Asks for the screen as it is, whole.
    pub fn reset_video(&self) -> Result<()> {
        self.send(vec![17])
    }

    /// Puts `text` on the phone's clipboard, its number `sequence` when the
    /// phone is to say that it took it, and pastes it on this screen if
    /// `paste`.
    fn clip(&self, text: &str, paste: bool, sequence: i64) -> Result<()> {
        let length = u32::try_from(text.len()).map_err(|_| DriverError::Failed("the text is too long to paste".into()))?;
        let mut event = vec![9];
        event.extend(sequence.to_be_bytes());
        event.push(u8::from(paste));
        event.extend(length.to_be_bytes());
        event.extend(text.as_bytes());
        self.send(event)
    }

    /// Puts `text` on the phone's clipboard.
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.clip(text, false, 0)
    }

    /// Puts `text` on the phone's clipboard and pastes it on this screen.
    /// Returns once the phone holds it, before the app took the paste, with
    /// the text the clipboard held before.
    pub async fn paste(&self, text: &str) -> Result<Option<String>> {
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let mut taken = self.taken.clone();
        // The server answers in order, and says nothing of a clipboard
        // without a text: what it held comes before the text is taken.
        self.send(vec![8, 0])?;
        self.clip(text, true, sequence)?;
        match tokio::time::timeout(CLIPBOARD, taken.wait_for(|taken| taken.sequence >= sequence)).await {
            Ok(Ok(taken)) => Ok(taken.before.clone()),
            Ok(Err(_)) => Err(DriverError::Lost("the phone's screen is gone".into())),
            Err(_) => Err(DriverError::Failed("the phone's clipboard did not take the text".into())),
        }
    }
}

/// What the server printed: its last lines, and the display it made.
#[derive(Default)]
struct Printed {
    last: Mutex<VecDeque<String>>,
}

impl Printed {
    fn quoted(&self) -> String {
        let last = self.last.lock().expect("the server's lines are intact");
        if last.is_empty() {
            return "it printed nothing".into();
        }
        last.iter().map(String::as_str).collect::<Vec<_>>().join(" / ")
    }
}

/// A running session; dropping it ends it.
pub struct Session {
    pub control: Control,
    pub display: Display,
    /// The tasks that hold the session's connections.
    _tasks: Vec<AbortOnDropHandle<()>>,
}

impl Session {
    /// Starts showing `shows` of the phone adb names `serial`, telling `tell`
    /// of its screen, whose pictures the library `load` reaches decodes.
    pub async fn start(
        adb: Adb,
        serial: &str,
        shows: Shows,
        load: Load,
        tell: impl Fn(Told) + Send + 'static,
    ) -> Result<Self> {
        let started = tokio::time::timeout(STARTING, Self::starting(adb, serial, shows, load, tell));
        started
            .await
            .map_err(|_| DriverError::Failed(format!("the phone's screen did not start in {} s", STARTING.as_secs())))?
    }

    async fn starting(adb: Adb, serial: &str, shows: Shows, load: Load, tell: impl Fn(Told) + Send + 'static) -> Result<Self> {
        let remote = carry(adb, serial).await?;
        // 31 bits, as the server reads it.
        let id = std::hash::RandomState::new().build_hasher().finish() as u32 & 0x7fff_ffff;
        // The keyboard shows on the virtual display itself, not on the phone's
        // own; the phone's own screen is turned on as it opens. An idle phone
        // stays awake meanwhile, or its virtual displays would sleep with it.
        let screen = match shows {
            Shows::Main => "display_id=0 power_on=true",
            Shows::Virtual => "new_display= display_ime_policy=local power_on=false",
        };
        let printed = adb
            .open(
                serial,
                &format!(
                    "shell:CLASSPATH={remote} exec app_process / com.genymobile.scrcpy.Server {VERSION} scid={id:08x} \
                     log_level=info audio=false tunnel_forward=true cleanup=false clipboard_autosync=false \
                     send_device_meta=false keep_active=true max_fps=60 {screen} 2>&1"
                ),
            )
            .await?;
        let lines = Arc::new(Printed::default());
        let (made, mut display) = watch::channel(None::<Display>);
        let server_ended = CancellationToken::new();
        let output = AbortOnDropHandle::new(tokio::spawn(follow(printed, lines.clone(), made, server_ended.clone())));

        let socket = format!("localabstract:scrcpy_{id:08x}");
        let video = tokio::select! {
            biased;
            () = server_ended.cancelled() => return Err(refused(&lines)),
            video = listening(adb, serial, &socket) => video,
        };
        let control = adb.open(serial, &socket).await?;
        // Input is small and must not wait for more of it.
        let _unset = control.set_nodelay(true);

        let display = match shows {
            Shows::Main => Display { id: 0, made: None },
            Shows::Virtual => {
                let found = tokio::select! {
                    biased;
                    found = display.wait_for(Option::is_some) => found.ok().and_then(|found| *found),
                    () = server_ended.cancelled() => None,
                };
                found.ok_or_else(|| refused(&lines))?
            }
        };

        let (events, queued) = mpsc::unbounded_channel();
        let (took, taken) = watch::channel(Taken::default());
        let control_sockets = control.into_split();
        let control = Control {
            events,
            taken,
            sequence: Arc::default(),
        };
        let (packets, inbox) = mpsc::channel(WAITING);
        let asking = control.clone();
        std::thread::Builder::new()
            .name("jush-phone-decode".into())
            .spawn(move || {
                let mut screen = Decoding { load, asking, tell };
                let why = screen.run(inbox);
                (screen.tell)(Told::Ended(why));
            })
            .map_err(|error| DriverError::Failed(format!("the phone's screen has no thread: {error}")))?;
        Ok(Self {
            control,
            display,
            _tasks: vec![
                output,
                AbortOnDropHandle::new(tokio::spawn(write(control_sockets.1, queued))),
                AbortOnDropHandle::new(tokio::spawn(acknowledged(control_sockets.0, took))),
                AbortOnDropHandle::new(tokio::spawn(async move {
                    let ended = read(video, &packets).await;
                    // The thread ends with the last packet, and says this.
                    let _gone = packets.send(Packet::Ended(ended)).await;
                })),
            ],
        })
    }
}

fn refused(printed: &Printed) -> DriverError {
    DriverError::Failed(format!("the phone did not show its screen: {}", printed.quoted()))
}

/// The server on the phone, copied there when it is not yet.
async fn carry(adb: Adb, serial: &str) -> Result<String> {
    let (server, digest) =
        SERVER.ok_or_else(|| DriverError::Failed("this build of jush-mobile carries no scrcpy server".into()))?;
    let remote = format!("/data/local/tmp/jush-scrcpy-{}.jar", &digest[..12]);
    let size = adb.shell(serial, &format!("stat -c %s {remote} 2>/dev/null")).await?;
    // A copy cut short, as when the network went away, is copied again.
    if size.trim() != server.len().to_string() {
        adb.push(serial, server, &remote, 0o644).await?;
    }
    Ok(remote)
}

/// Follows what the server prints until it ends.
async fn follow(output: TcpStream, printed: Arc<Printed>, made: watch::Sender<Option<Display>>, ended: CancellationToken) {
    let mut lines = BufReader::new(output).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!(event = "android_scrcpy.printed", line, "scrcpy's server printed a line");
        if let Some(display) = new_display(&line) {
            made.send_replace(Some(display));
        }
        let mut last = printed.last.lock().expect("the server's lines are intact");
        if last.len() == QUOTED {
            last.pop_front();
        }
        last.push_back(line);
    }
    ended.cancel();
}

/// The display `[server] INFO: New display: 1080x2400/420 (id=2)` says the
/// server made.
fn new_display(line: &str) -> Option<Display> {
    let (_, said) = line.split_once("New display: ")?;
    let (size, id) = said.split_once(" (id=")?;
    let (size, density) = size.split_once('/')?;
    let (width, height) = size.split_once('x')?;
    Some(Display {
        id: id.trim_end().strip_suffix(')')?.parse().ok()?,
        made: Some(((width.parse().ok()?, height.parse().ok()?), density.parse().ok()?)),
    })
}

/// The first connection to the server's `socket`, once it listens. adb takes a
/// connection to a socket nobody listens on too, and closes it.
async fn listening(adb: Adb, serial: &str, socket: &str) -> TcpStream {
    loop {
        if let Ok(mut stream) = adb.open(serial, socket).await
            && stream.read_u8().await.is_ok()
        {
            return stream;
        }
        tokio::time::sleep(LISTENING_POLL).await;
    }
}

/// Sends the queued events until the phone or the last sender is gone.
async fn write(mut socket: OwnedWriteHalf, mut queued: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(event) = queued.recv().await {
        if let Err(error) = socket.write_all(&event).await {
            tracing::info!(event = "android_scrcpy.input_ended", %error, "a phone's screen takes no more input");
            return;
        }
    }
}

/// Follows what the server answers on the control socket: which clipboard
/// texts the phone took, and what its clipboard held before each.
async fn acknowledged(socket: OwnedReadHalf, took: watch::Sender<Taken>) {
    let mut socket = BufReader::new(socket);
    let mut before = None;
    let ended = async {
        loop {
            match socket.read_u8().await? {
                // The clipboard's text.
                0 => {
                    let length = u64::from(socket.read_u32().await?);
                    let mut text = Vec::new();
                    (&mut socket).take(length).read_to_end(&mut text).await?;
                    before = Some(String::from_utf8_lossy(&text).into_owned());
                }
                1 => {
                    let sequence = socket.read_i64().await?;
                    took.send_replace(Taken {
                        sequence,
                        before: before.take(),
                    });
                }
                kind => return Err(std::io::Error::other(format!("a message of the unknown kind {kind}"))),
            }
        }
    };
    let ended: std::io::Result<std::convert::Infallible> = ended.await;
    if let Err(error) = ended
        && error.kind() != std::io::ErrorKind::UnexpectedEof
    {
        tracing::warn!(event = "android_scrcpy.answers_ended", %error, "a phone's answers no longer read");
    }
}

/// A piece of the video.
enum Packet {
    /// The video starts anew at this size.
    Size(u32, u32),
    /// The parameters the next picture is coded with.
    Parameters(Vec<u8>),
    Picture { data: Vec<u8>, key: bool, at: u64 },
    /// The video ended, and why.
    Ended(String),
}

/// Hands on the video's packets until it ends; answers why it did.
async fn read(video: TcpStream, packets: &mpsc::Sender<Packet>) -> String {
    let mut video = BufReader::with_capacity(256 * 1024, video);
    let reading = async {
        // `h264` in ASCII, or why there is no video.
        match video.read_u32().await? {
            0x6832_3634 => {}
            0 => return Err(std::io::Error::other("the phone cannot show its screen")),
            1 => return Err(std::io::Error::other("the phone has no H.264 encoder that takes its screen")),
            codec => return Err(std::io::Error::other(format!("the phone sent the unknown codec {codec:#x}"))),
        }
        const SIZE: u64 = 1 << 63;
        const PARAMETERS: u64 = 1 << 62;
        const KEY: u64 = 1 << 61;
        loop {
            let head = video.read_u64().await?;
            let tail = video.read_u32().await?;
            let packet = if head & SIZE != 0 {
                // Flags and the width, then the height.
                Packet::Size(head as u32, tail)
            } else {
                let mut data = Vec::new();
                let read = (&mut video).take(u64::from(tail)).read_to_end(&mut data).await?;
                if read < tail as usize {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                if head & PARAMETERS != 0 {
                    Packet::Parameters(data)
                } else {
                    Packet::Picture {
                        data,
                        key: head & KEY != 0,
                        at: head & (KEY - 1),
                    }
                }
            };
            if packets.send(packet).await.is_err() {
                return Ok(());
            }
        }
    };
    match reading.await {
        Ok(()) => "its pictures are no longer read".into(),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => "the phone stopped sending its screen".into(),
        Err(error) => format!("the phone's screen: {error}"),
    }
}

/// The thread that decodes the video.
struct Decoding<T> {
    load: Load,
    asking: Control,
    tell: T,
}

impl<T: Fn(Told)> Decoding<T> {
    /// Decodes until the video ends; answers why it did.
    fn run(&mut self, mut packets: mpsc::Receiver<Packet>) -> String {
        let mut decoder = None::<Decoder>;
        let mut parameters = Vec::new();
        let mut failures = 0;
        while let Some(packet) = packets.blocking_recv() {
            let (data, key, at) = match packet {
                Packet::Ended(why) => return why,
                Packet::Size(width, height) => {
                    // The encoder started anew, with a whole picture.
                    decoder = None;
                    (self.tell)(Told::Size(width, height));
                    continue;
                }
                Packet::Parameters(data) => {
                    parameters = data;
                    continue;
                }
                Packet::Picture { data, key, at } => (data, key, at),
            };
            let mut unit = std::mem::take(&mut parameters);
            unit.extend(data);
            let decoding = match &mut decoder {
                Some(decoder) => decoder,
                // Nothing before a whole picture decodes.
                None if !key => continue,
                None => match self.decoder() {
                    Ok(made) => decoder.insert(made),
                    Err(why) => return why,
                },
            };
            let behind = packets.len() >= BEHIND;
            match decoding.decode(&decodable(&unit)) {
                Ok(None) => {}
                Ok(Some(_)) if behind => (self.tell)(Told::Missed(1)),
                Ok(Some(decoded)) => {
                    failures = 0;
                    let (width, height) = decoded.dimensions();
                    let mut rgba = vec![0; width * height * 4];
                    decoded.write_rgba8(&mut rgba);
                    let picture = Picture {
                        rgba,
                        width: width as u32,
                        height: height as u32,
                    };
                    (self.tell)(Told::Picture(picture, at));
                }
                Err(error) => {
                    failures += 1;
                    if failures == UNDECODED {
                        return format!("the phone's screen does not decode: {error}");
                    }
                    tracing::warn!(event = "android_scrcpy.undecoded", %error, failures, "a picture of a phone's screen did not decode");
                    decoder = None;
                    (self.tell)(Told::Missed(1));
                    // A phone that is gone ends the video too.
                    let _gone = self.asking.reset_video();
                }
            }
        }
        "its pictures are no longer read".into()
    }

    fn decoder(&self) -> std::result::Result<Decoder, String> {
        let failed = |error: &dyn std::fmt::Display| format!("the phone's screen has no decoder: {error}");
        let library = (self.load)().map_err(|error| failed(&error))?;
        Decoder::with_api_config(library, DecoderConfig::new()).map_err(|error| failed(&error))
    }
}

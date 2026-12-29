//! The Android phones adb knows, over the network or USB, and their screens
//! (`crates/plugin-mobile/command/src/android/mod.rs`).
//!
//! ```text
//! phone 192.0.2.10:5555 ── one helper (u2.jar), one clipboard
//!   ├ 192.0.2.10:5555             its own screen      scrcpy session
//!   ├ 192.0.2.10:5555/virtual-1   a virtual display   scrcpy session
//!   └ 192.0.2.10:5555/virtual-2   a virtual display   scrcpy session
//! ```
//!
//! # Rules
//!
//! - Each screen is a device of its own to the commands, so several
//!   conversations share a phone, each on its screen. What the phone has once,
//!   its apps, clipboard, appearance and volume, they share too.
//! - A virtual display is as large as the phone's own screen. It is made as it
//!   opens and goes, with what runs on it, as it closes or as its connection
//!   ends: there is nothing to take it back from.
//! - adb keeps the list of phones, whoever connected each (`connect.rs`). One
//!   that it lists and cannot reach yet counts as booting, so a screen open on
//!   it is taken back once adb reached it again.
//! - The phone's settings stay as they are, but for the rotation of its own
//!   screen, which `rotate` locks and letting go of the screen puts back.
//!
//! - A screenshot is the video's newest picture, and a phone that codes slower
//!   than it draws, as one busy starting an app, sends its pictures late. Each
//!   says when it was drawn, so a screenshot waits for the video to catch up.
//!
//! # Coordinates
//!
//! The video, the tree and the touches all show a display as it is turned, so
//! nothing here turns a point; the video may be smaller than the display where
//! the phone's encoder takes no more.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use futures_util::future::{BoxFuture, join_all};
use tokio::{sync::watch, time::Instant};
use tokio_util::sync::CancellationToken;

use jush_command_package_mobile_protocol::{
    live::LiveCorners,
    mobile::{
        Appearance, DefaultName, DeviceKind, FoldDisplay, Orientation, PhoneLink, PhoneTrouble, PowerState, SCREENSHOT_LONG_SIDE,
    },
};
use jush_shared_h264::{PixelFormat, Raw};
use jush_shared_openh264::Codec;
use jush_shared_recording::Sink;

use super::{
    BASE_DENSITY, PASTING, SWIPE_REST, Sdk, TURN,
    adb::{Adb, Attached},
    capture, connect, follow_log, follow_power,
    guest::{self, Guest},
    install_apk, orientation, pasted, record,
    scrcpy::{Control, Finger, Session, Shows, Told},
    screen::{Picture, Screen as Pictures},
    turns,
};
use crate::{
    driver::{
        Button, Device, DeviceCapture, DriverError, Frame, FrameArea, Framed, InstalledApp, KeyPress, LONG_PRESS, Launched, Lifts, Png,
        Points, RawElement, Rect, Result, SWIPE_STEP, Screen, Simulator, TouchPhase, swiped,
    },
    keys,
    log::{AppEntries, Log},
    scale::fitted,
};

/// How long a phone may take to say what it is, before the list goes on
/// without it: one whose network went away answers nothing.
const ANSWERING: Duration = Duration::from_secs(5);
/// How long an opened screen waits for its first picture. A virtual display
/// with nothing on it draws none, and is open all the same.
const FIRST_PICTURE: Duration = Duration::from_secs(5);
/// How long a field that was tapped may take to get the focus.
const FOCUSING: Duration = Duration::from_secs(2);
/// How often the tree, or a display's rotation, is read again while something
/// is waited for.
const READ_AGAIN: Duration = Duration::from_millis(50);
/// The first Android whose shell may make a virtual display, by API level.
const VIRTUAL_DISPLAYS: u32 = 29;
/// How far a color may be off and still count as unchanged, of 255: the
/// video's coding shades a still picture a little differently each time it
/// repeats it, which is no drawing of the phone's.
const CODING_NOISE: u8 = 8;

/// How late a picture may come and still count as the screen as it is: more
/// than a wireless network's jitter, less than a person notices.
const LATE: Duration = Duration::from_millis(200);
/// A late video from which nothing came for this long has nothing more to
/// come. Longer than a busy phone takes to code one picture.
const NOTHING_MORE: Duration = Duration::from_secs(1);
/// How long a screenshot waits for the video at most: a phone that never
/// catches up shows what it can.
const CATCHING_UP: Duration = Duration::from_secs(5);
/// How far back the quickest picture is looked for, twice at most, which the
/// others' lateness is measured from: the phone's clock and this device's run
/// apart, and the phone's stops while it sleeps.
const QUICKEST: Duration = Duration::from_secs(30);

/// Android's numbers of the keys that are no keyboard's.
const HOME: i32 = 3;
const BACK: i32 = 4;
const VOLUME_UP: i32 = 24;
const VOLUME_DOWN: i32 = 25;
const A: i32 = 29;
const DELETE: i32 = 67;
/// Android's masks of the modifiers held: either Shift with the left one, and
/// either Control with the left one.
const LEFT_SHIFT: i32 = 0x1 | 0x40;
const LEFT_CONTROL: i32 = 0x1000 | 0x2000;

/// What a phone says of itself.
#[derive(Debug, Clone)]
struct About {
    name: String,
    model: String,
    os: String,
    api: u32,
}

impl About {
    /// What [`Self::ASKED`] printed.
    fn read(said: &str, serial: &str) -> Self {
        let mut lines = said.lines().map(str::trim);
        let mut next = || lines.next().unwrap_or_default().to_owned();
        let (maker, product, release, api, given) = (next(), next(), next(), next(), next());
        let model = if product.to_lowercase().starts_with(&maker.to_lowercase()) {
            product
        } else {
            format!("{maker} {product}")
        };
        // The name its user gave it.
        let name = Some(given).filter(|name| !name.is_empty() && name != "null").unwrap_or_else(|| model.clone());
        Self {
            name: if name.is_empty() { serial.to_owned() } else { name },
            model,
            os: format!("Android {release}").trim_end().to_owned(),
            api: api.parse().unwrap_or(0),
        }
    }

    const ASKED: &str = "getprop ro.product.manufacturer; getprop ro.product.model; getprop ro.build.version.release; \
                         getprop ro.build.version.sdk; settings get global device_name";
}

/// A virtual display's place at its phone.
#[derive(Debug, Clone)]
struct Virtual {
    serial: String,
    number: u32,
    /// What it was opened as; none for one called after its phone.
    name: Option<String>,
    /// What its phone said of itself.
    about: About,
    /// When it was made; none until it is.
    made: Option<u64>,
}

impl Virtual {
    fn simulator(&self, native_id: &str) -> Simulator {
        Simulator {
            native_id: native_id.to_owned(),
            name: match &self.name {
                Some(name) => name.clone(),
                None => format!("{} · virtual {}", self.about.name, self.number),
            },
            default_name: self.name.is_none().then(|| DefaultName {
                phone: self.about.name.clone(),
                number: self.number,
            }),
            kind: DeviceKind::VirtualDisplay,
            link: None,
            model: self.about.model.clone(),
            os: self.about.os.clone(),
            state: if self.made.is_some() { PowerState::Booted } else { PowerState::ShutDown },
            boot: self.made,
        }
    }
}

#[derive(Default)]
struct State {
    /// What each phone said of itself, by its serial and its connection's
    /// number: another phone may come to the same address.
    about: HashMap<(String, String), About>,
    /// The serial of every phone adb listed, which tells a phone's native id
    /// from an AVD's.
    seen: HashSet<String>,
    /// The virtual displays, by native id.
    virtuals: BTreeMap<String, Virtual>,
}

/// What a phone has once, for every screen open on it.
struct Shared {
    guest: Arc<dyn Guest>,
    /// Held while the clipboard carries typed text.
    clipboard: tokio::sync::Mutex<()>,
}

/// The phones adb knows.
pub struct Phones {
    sdk: Arc<dyn Sdk>,
    codec: Arc<dyn Codec>,
    state: Mutex<State>,
    /// Each phone with an open screen, and how many it has.
    open: tokio::sync::Mutex<HashMap<String, (usize, Arc<Shared>)>>,
}

impl Phones {
    pub fn new(sdk: Arc<dyn Sdk>, codec: Arc<dyn Codec>) -> Arc<Self> {
        Arc::new(Self {
            sdk,
            codec,
            state: Mutex::default(),
            open: tokio::sync::Mutex::default(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("the phones are intact")
    }

    /// Whether `native_id` names a phone's screen, not an AVD.
    pub fn holds(&self, native_id: &str) -> bool {
        let state = self.state();
        state.seen.contains(native_id) || state.virtuals.contains_key(native_id)
    }

    pub(super) async fn adb(&self) -> Result<Adb> {
        self.sdk.adb().await?.ok_or_else(|| {
            DriverError::Failed("no adb; install the Android SDK's platform tools (sdkmanager \"platform-tools\")".into())
        })
    }

    /// The phones adb lists; its emulators are the SDK's to list.
    async fn attached(&self) -> Result<Vec<Attached>> {
        let Some(adb) = self.sdk.adb().await? else { return Ok(Vec::new()) };
        let mut listed = adb.devices().await?;
        listed.retain(|each| !each.serial.starts_with("emulator-"));
        Ok(listed)
    }

    /// Every phone's own screen, and the virtual displays.
    pub async fn list(&self) -> Result<Vec<Simulator>> {
        let attached = match self.attached().await {
            Ok(attached) => attached,
            // An open screen's phone is not gone because adb does not answer.
            Err(error) if !self.open.lock().await.is_empty() => return Err(error),
            Err(error) => {
                tracing::info!(event = "android_phones.list_failed", %error, "adb's devices were not listed");
                Vec::new()
            }
        };
        let mut listed = join_all(attached.iter().map(|each| self.own_screen(each))).await;
        let state = self.state();
        listed.extend(
            state
                .virtuals
                .iter()
                .filter(|(_, each)| each.made.is_some())
                .map(|(native_id, each)| each.simulator(native_id)),
        );
        Ok(listed)
    }

    async fn own_screen(&self, attached: &Attached) -> Simulator {
        self.state().seen.insert(attached.serial.clone());
        let link = |trouble| Some(PhoneLink { network: connect::over_network(attached), trouble });
        match self.about(attached).await {
            Ok(about) => Simulator {
                native_id: attached.serial.clone(),
                name: about.name,
                default_name: None,
                kind: DeviceKind::Phone,
                link: link(None),
                model: about.model,
                os: about.os,
                state: PowerState::Booted,
                // Jush boots no phone.
                boot: None,
            },
            // The name says why, since the phone cannot.
            Err(why) => Simulator {
                native_id: attached.serial.clone(),
                name: format!("{} ({why})", attached.serial),
                default_name: None,
                kind: DeviceKind::Phone,
                link: link(Some(match attached.state.as_str() {
                    "unauthorized" | "authorizing" => PhoneTrouble::Unauthorized,
                    "offline" => PhoneTrouble::Offline,
                    _ => PhoneTrouble::NotAnswering,
                })),
                model: String::new(),
                os: "Android".into(),
                state: PowerState::Booting,
                boot: None,
            },
        }
    }

    /// What the phone says of itself, asked once for each connection, or why
    /// it says nothing.
    async fn about(&self, attached: &Attached) -> std::result::Result<About, String> {
        if attached.state != "device" {
            return Err(attached.state.clone());
        }
        let connection = (attached.serial.clone(), attached.transport.clone());
        if let Some(about) = self.state().about.get(&connection) {
            return Ok(about.clone());
        }
        let asked = async {
            let adb = self.adb().await?;
            adb.shell(&attached.serial, About::ASKED).await
        };
        let said = match tokio::time::timeout(ANSWERING, asked).await {
            Ok(Ok(said)) if !said.trim().is_empty() => said,
            Ok(Ok(_)) => return Err("starting".into()),
            Ok(Err(error)) => return Err(error.to_string()),
            Err(_) => return Err("not answering".into()),
        };
        let about = About::read(&said, &attached.serial);
        let mut state = self.state();
        state.about.retain(|(serial, _), _| *serial != attached.serial);
        state.about.insert(connection, about.clone());
        Ok(about)
    }

    /// A place for a new virtual display of the phone whose screen
    /// `native_id` names, called `name` or after the phone, shut down until
    /// it is booted.
    pub async fn reserve(&self, native_id: &str, name: Option<&str>) -> Result<Simulator> {
        let serial = self.serial(native_id);
        let attached = self
            .attached()
            .await?
            .into_iter()
            .find(|each| each.serial == serial)
            .ok_or_else(|| DriverError::Failed(format!("adb does not list {serial}")))?;
        let about = self.about(&attached).await.map_err(|why| unreachable(&serial, &why))?;
        if about.api < VIRTUAL_DISPLAYS {
            return Err(DriverError::Failed(format!(
                "a virtual display needs Android 10 or later, and {} runs {}",
                about.name, about.os
            )));
        }
        let mut state = self.state();
        let number = (1..)
            .find(|number| !state.virtuals.contains_key(&virtual_id(&serial, *number)))
            .expect("the numbers do not run out");
        let native_id = virtual_id(&serial, number);
        let made = Virtual {
            serial,
            number,
            name: name.map(str::to_owned),
            about,
            made: None,
        };
        let simulator = made.simulator(&native_id);
        state.virtuals.insert(native_id, made);
        Ok(simulator)
    }

    /// The serial of the phone whose screen `native_id` names.
    fn serial(&self, native_id: &str) -> String {
        self.state().virtuals.get(native_id).map_or_else(|| native_id.to_owned(), |each| each.serial.clone())
    }

    /// Marks a virtual display as made, which attaching it does; a phone's
    /// own screen has nothing to boot, only a connection that is missing.
    pub async fn boot(&self, native_id: &str) -> Result<()> {
        {
            let mut state = self.state();
            if let Some(each) = state.virtuals.get_mut(native_id) {
                each.made = Some(now());
                return Ok(());
            }
        }
        let attached = self.attached().await?.into_iter().find(|each| each.serial == native_id);
        match attached {
            None => Err(DriverError::Failed(format!("adb no longer lists {native_id}; jush mobile connect {native_id} connects it"))),
            Some(attached) => match self.about(&attached).await {
                Ok(_) => Ok(()),
                Err(why) => Err(unreachable(native_id, &why)),
            },
        }
    }

    /// Forgets a virtual display, which went with its session.
    pub fn shutdown(&self, native_id: &str) {
        self.state().virtuals.remove(native_id);
    }

    /// The phone of `serial`, for one more screen.
    async fn enter(&self, serial: &str) -> Result<Arc<Shared>> {
        let mut open = self.open.lock().await;
        if let Some((screens, shared)) = open.get_mut(serial) {
            *screens += 1;
            return Ok(shared.clone());
        }
        let guest = tokio::time::timeout(ANSWERING, self.sdk.guest(serial))
            .await
            .map_err(|_| unreachable(serial, "not answering"))??;
        let shared = Arc::new(Shared {
            guest,
            clipboard: tokio::sync::Mutex::default(),
        });
        open.insert(serial.to_owned(), (1, shared.clone()));
        Ok(shared)
    }

    /// A screen of the phone was let go; the last one stops the helper.
    async fn leave(&self, serial: &str) {
        let mut open = self.open.lock().await;
        let Some((screens, _)) = open.get_mut(serial) else { return };
        *screens -= 1;
        if *screens == 0
            && let Some((_, shared)) = open.remove(serial)
        {
            shared.guest.close().await;
        }
    }

    /// Shows the screen `native_id` names, following the phone's log into
    /// `log`.
    pub async fn attach(self: &Arc<Self>, native_id: &str, log: Arc<Log>) -> Result<Arc<dyn Device>> {
        let serial = self.serial(native_id);
        let shows = if serial == native_id { Shows::Main } else { Shows::Virtual };
        let shared = self.enter(&serial).await?;
        match self.show(native_id, &serial, shows, shared, log).await {
            Ok(device) => Ok(device),
            Err(error) => {
                self.leave(&serial).await;
                Err(error)
            }
        }
    }

    async fn show(
        self: &Arc<Self>,
        native_id: &str,
        serial: &str,
        shows: Shows,
        shared: Arc<Shared>,
        log: Arc<Log>,
    ) -> Result<Arc<dyn Device>> {
        let adb = self.adb().await?;
        let library = self.codec.library().await.map_err(|error| DriverError::Failed(error.to_string()))?;
        let (natural, density) = own_display(adb, serial).await?;
        let picture = Shown {
            natural,
            density: f64::from(density) / BASE_DENSITY,
            screen: watch::Sender::new(None),
            asked: Mutex::new(None),
            pictures: Pictures::pushed(),
            drawn: watch::Sender::new(0),
            newest: watch::Sender::new(None),
            ended: CancellationToken::new(),
        };
        let picture = Arc::new(picture);
        let told = picture.clone();
        let phones = Arc::downgrade(self);
        let gone = native_id.to_owned();
        let last = Mutex::new((None::<Arc<Picture>>, Lateness::new()));
        let session = Session::start(adb, serial, shows, library, move |event| match event {
            Told::Size(width, height) => told.sized((width, height)),
            Told::Picture(picture, at) => {
                let mut last = last.lock().expect("the last picture is intact");
                let (last, lateness) = &mut *last;
                let newest = lateness.of(at);
                told.newest.send_replace(Some(newest));
                if last.as_ref().is_some_and(|last| repeats(&picture, last)) {
                    return;
                }
                let picture = Arc::new(picture);
                *last = Some(picture.clone());
                told.pictures.push(picture, at, newest.late);
                told.drawn.send_modify(|count| *count += 1);
            }
            Told::Missed(count) => told.pictures.missed(count),
            Told::Ended(why) => {
                tracing::info!(event = "android_phone.screen_ended", native_id = gone, why, "a phone's screen ended");
                // A virtual display ended with its session: it is gone before
                // anyone asks why.
                if shows == Shows::Virtual
                    && let Some(phones) = phones.upgrade()
                {
                    phones.shutdown(&gone);
                }
                told.pictures.end(&why);
                told.ended.cancel();
            }
        })
        .await?;
        let mut screen = picture.screen.subscribe();
        let first = tokio::select! {
            biased;
            sized = tokio::time::timeout(FIRST_PICTURE, screen.wait_for(Option::is_some)) => match sized {
                Ok(Ok(sized)) => *sized,
                _ => None,
            },
            () = picture.ended.cancelled() => None,
        };
        if first.is_none() {
            return Err(DriverError::Failed(format!("{native_id} did not say how large its screen is")));
        }
        let mut drawn = picture.drawn.subscribe();
        if tokio::time::timeout(FIRST_PICTURE, drawn.wait_for(|count| *count > 0)).await.is_err() {
            tracing::info!(event = "android_phone.blank", native_id, "a phone's screen opened before it drew anything");
        }
        let (screen, shown) = watch::channel(first.expect("the size was told"));
        let device = Arc::new(PhoneDevice {
            phones: self.clone(),
            serial: serial.to_owned(),
            adb,
            display: session.display.id,
            shows,
            shared,
            control: session.control.clone(),
            session: Mutex::new(Some(session)),
            codec: self.codec.clone(),
            picture,
            screen: shown,
            awake: watch::Sender::new(true),
            held: Mutex::default(),
            rotation_before: tokio::sync::Mutex::new(None),
            watching: CancellationToken::new(),
            left: AtomicBool::new(false),
        });
        if shows == Shows::Main
            && let Err(error) =
                follow_power(&device.shared.guest, &device.awake, &device.watching, &device.picture.ended).await
        {
            device.let_go();
            return Err(error);
        }
        tokio::spawn(follow_turns(device.clone(), screen, device.watching.clone()));
        tokio::spawn(follow_log(device.shared.guest.clone(), log, device.watching.clone()));
        Ok(device)
    }
}

/// The native id of the phone's virtual display `number`.
fn virtual_id(serial: &str, number: u32) -> String {
    format!("{serial}/virtual-{number}")
}

/// Why nothing opens on a phone adb lists as `why`.
fn unreachable(serial: &str, why: &str) -> DriverError {
    let how = match why {
        "unauthorized" => "; allow USB debugging in the dialog on the phone",
        "offline" => "; jush mobile disconnect and jush mobile connect reach it again",
        _ => "",
    };
    DriverError::Failed(format!("adb does not reach {serial}: {why}{how}"))
}

/// Seconds since the epoch.
fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The size of the phone's own display as it is built, which its virtual ones
/// take too, and its pixels per inch.
async fn own_display(adb: Adb, serial: &str) -> Result<((u32, u32), u32)> {
    let said = adb.shell(serial, "wm size; wm density").await?;
    // What the user set, where they did, follows what the panel has.
    let last = |what: &str| {
        said.lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| name.trim_end().ends_with(what))
            .map(|(_, value)| value.trim())
            .next_back()
    };
    let size = last("size").and_then(|size| {
        let (width, height) = size.split_once('x')?;
        Some((width.parse().ok()?, height.parse().ok()?))
    });
    let density = last("density").and_then(|density| density.parse().ok());
    size.zip(density)
        .ok_or_else(|| DriverError::Failed(format!("{serial} does not say how large its screen is: {}", said.trim())))
}

/// Whether `picture` shows what `last` does, but for its coding.
fn repeats(picture: &Picture, last: &Picture) -> bool {
    fn raw(picture: &Picture) -> Raw<'_> {
        Raw {
            width: picture.width,
            height: picture.height,
            format: PixelFormat::Rgba,
            pixels: &picture.rgba,
        }
    }
    jush_shared_recording::alike(&raw(picture), &raw(last), CODING_NOISE)
}

/// How late the video's newest picture came.
#[derive(Clone, Copy)]
struct Newest {
    late: Duration,
    came: Instant,
}

/// Tells how late each picture came, by the phone's time it was drawn at: a
/// picture's way here took as much longer than the quickest one's.
struct Lateness {
    since: Instant,
    /// Which stretch of [`QUICKEST`] the last picture came in.
    stretch: u64,
    /// The shortest way of a picture, in microseconds between the two clocks,
    /// in the stretch before and in this one.
    quickest: [Option<i64>; 2],
}

impl Lateness {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            stretch: 0,
            quickest: [None; 2],
        }
    }

    fn of(&mut self, drawn: u64) -> Newest {
        let came = Instant::now();
        let running = came - self.since;
        let stretch = running.as_secs() / QUICKEST.as_secs();
        if stretch != self.stretch {
            let before = self.quickest[1].filter(|_| stretch == self.stretch + 1);
            self.quickest = [before, None];
            self.stretch = stretch;
        }
        let way = running.as_micros() as i64 - drawn as i64;
        self.quickest[1] = Some(self.quickest[1].map_or(way, |quickest| quickest.min(way)));
        let quickest = self.quickest.into_iter().flatten().min().unwrap_or(way);
        Newest {
            late: Duration::from_micros((way - quickest).unsigned_abs()),
            came,
        }
    }
}

/// What a session told of its screen.
struct Shown {
    /// The display's size as it is built.
    natural: (u32, u32),
    /// Its pixels per point.
    density: f64,
    /// The screen as the video shows it; none before the first size.
    screen: watch::Sender<Option<Screen>>,
    /// The orientation last asked for, which a turned video is taken to show.
    asked: Mutex<Option<Orientation>>,
    pictures: Arc<Pictures>,
    drawn: watch::Sender<u64>,
    /// None before the first picture.
    newest: watch::Sender<Option<Newest>>,
    ended: CancellationToken,
}

impl Shown {
    /// Waits until the newest picture shows the screen as it is.
    async fn caught_up(&self, control: &Control) {
        let mut newest = self.newest.subscribe();
        let mut asked = false;
        let catching = async {
            loop {
                let Some(picture) = *newest.borrow_and_update() else { return };
                let waited = picture.came.elapsed();
                if picture.late <= LATE || waited >= NOTHING_MORE {
                    return;
                }
                if !std::mem::replace(&mut asked, true) {
                    // The video starts anew with the screen as it is, which
                    // codes sooner than every picture still waiting. A phone
                    // that is gone ends the video, and the wait with it.
                    let _gone = control.reset_video();
                }
                tokio::select! {
                    changed = newest.changed() => if changed.is_err() { return },
                    () = tokio::time::sleep(NOTHING_MORE - waited) => return,
                }
            }
        };
        if tokio::time::timeout(CATCHING_UP, catching).await.is_err() {
            tracing::warn!(event = "android_phone.late", "a phone's video did not catch up with its screen");
        }
    }

    /// The video is `size` from now on.
    fn sized(&self, size: (u32, u32)) {
        let landscape = size.0 > size.1;
        let asked = *self.asked.lock().expect("the asked orientation is intact");
        // The video does not say which way it is turned, only that it is;
        // `follow_turns` asks the phone.
        let orientation = match asked {
            Some(asked) if asked.landscape() == landscape => asked,
            _ if landscape => Orientation::LandscapeLeft,
            _ => Orientation::Portrait,
        };
        self.screen.send_replace(Some(self.screen_of(size, orientation)));
    }

    fn screen_of(&self, size: (u32, u32), orientation: Orientation) -> Screen {
        // Pixels of the video per point.
        let across = self.density * self.shrunk(size);
        Screen {
            orientation,
            // Nobody holds the display another way than it shows.
            held: orientation,
            points: Points {
                x: f64::from(size.0) / across,
                y: f64::from(size.1) / across,
            },
            pixels: size,
            screenshot: fitted(size, SCREENSHOT_LONG_SIDE),
            fold: None,
        }
    }

    /// The video's pixels per pixel of the display.
    fn shrunk(&self, size: (u32, u32)) -> f64 {
        f64::from(size.0.max(size.1)) / f64::from(self.natural.0.max(self.natural.1).max(1))
    }

    /// The orientation of a display Android turned `rotation` quarters from
    /// how it is built, which for most tablets is landscape.
    fn orientation(&self, rotation: u8) -> Orientation {
        orientation(rotation + u8::from(self.natural.0 > self.natural.1))
    }

    /// Android's rotation of the display for `orientation`.
    fn rotation(&self, orientation: Orientation) -> u8 {
        (turns(orientation) + if self.natural.0 > self.natural.1 { 3 } else { 0 }) % 4
    }
}

/// Follows the screen the session shows into `screen`, each turn with the way
/// the phone says it went.
async fn follow_turns(device: Arc<PhoneDevice>, screen: watch::Sender<Screen>, stop: CancellationToken) {
    let mut shown = device.picture.screen.subscribe();
    let following = async {
        loop {
            let now = *shown.borrow_and_update();
            if let Some(now) = now {
                let tell = |to: Screen| screen.send_if_modified(|current| std::mem::replace(current, to) != to);
                tell(now);
                if let Ok(Some(rotation)) = device.rotation(device.display).await {
                    let orientation = device.picture.orientation(rotation);
                    // A turn meanwhile is told next.
                    if orientation.landscape() == now.orientation.landscape() {
                        tell(device.picture.screen_of(now.pixels, orientation));
                    }
                }
            }
            if shown.changed().await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = stop.cancelled() => {}
        () = following => {}
    }
}

/// An open screen of a phone.
struct PhoneDevice {
    phones: Arc<Phones>,
    serial: String,
    adb: Adb,
    /// Android's number of the display.
    display: u32,
    shows: Shows,
    shared: Arc<Shared>,
    control: Control,
    /// Dropped as the screen is let go, which ends it on the phone.
    session: Mutex<Option<Session>>,
    codec: Arc<dyn Codec>,
    picture: Arc<Shown>,
    screen: watch::Receiver<Screen>,
    /// Whether the phone's own screen is on; a virtual display always is.
    awake: watch::Sender<bool>,
    /// The modifiers the user's keyboard holds down, by usage.
    held: Mutex<HashSet<u32>>,
    /// How the phone's own screen was set to turn before a rotation locked it.
    rotation_before: tokio::sync::Mutex<Option<String>>,
    /// Stops following the phone as the screen is let go.
    watching: CancellationToken,
    /// Whether the screen left its phone.
    left: AtomicBool,
}

/// A finger that is down, lifted as it is dropped: a gesture that is
/// cancelled leaves none on the screen.
struct Pressed<'a> {
    device: &'a PhoneDevice,
    at: Points,
    down: bool,
}

impl Pressed<'_> {
    fn moved(&mut self, at: Points) -> Result<()> {
        self.at = at;
        self.device.finger(Finger::Move, at)
    }

    fn release(mut self) -> Result<()> {
        self.down = false;
        self.device.finger(Finger::Up, self.at)
    }
}

impl Drop for Pressed<'_> {
    fn drop(&mut self) {
        if self.down {
            // A phone that is gone holds no finger.
            let _gone = self.device.finger(Finger::Up, self.at);
        }
    }
}

/// What the clipboard held before typed text took its place, put back as it is
/// dropped, also when the typing is cancelled or fails.
struct Restored<'a> {
    control: &'a Control,
    text: String,
}

impl Drop for Restored<'_> {
    fn drop(&mut self) {
        // A phone that is gone has no clipboard to put back.
        let _gone = self.control.set_clipboard(&self.text);
    }
}

impl PhoneDevice {
    fn finger(&self, action: Finger, at: Points) -> Result<()> {
        let screen = *self.screen.borrow();
        let pixel = |at: f64, points: f64, pixels: u32| (at / points.max(1.0) * f64::from(pixels)).round() as i32;
        let pixels = (
            pixel(at.x, screen.points.x, screen.pixels.0),
            pixel(at.y, screen.points.y, screen.pixels.1),
        );
        self.control.touch(action, pixels, screen.pixels)
    }

    fn press_finger(&self, at: Points) -> Result<Pressed<'_>> {
        self.finger(Finger::Down, at)?;
        Ok(Pressed {
            device: self,
            at,
            down: true,
        })
    }

    fn press_key(&self, code: i32, meta: i32) -> Result<()> {
        self.control.key(code, true, meta)?;
        self.control.key(code, false, meta)
    }

    fn sh<'a>(&'a self, command: &'a str) -> impl Future<Output = Result<String>> + 'a {
        self.adb.shell(&self.serial, command)
    }

    /// How many quarters Android turned `display` from how it is built; none
    /// when it does not say.
    async fn rotation(&self, display: u32) -> Result<Option<u8>> {
        let said = self.sh("dumpsys window displays").await?;
        Ok(rotation_of(&said, display))
    }

    /// Locks the display's rotation, or answers as `how` says.
    async fn set_rotation(&self, how: &str) -> Result<()> {
        let said = self.sh(&format!("cmd window user-rotation -d {} {how}", self.display)).await?;
        if !said.contains("Unknown command") {
            return match said.trim() {
                said if said.contains("Error") || said.contains("Exception") => {
                    Err(DriverError::Failed(format!("the phone did not turn: {said}")))
                }
                _ => Ok(()),
            };
        }
        // Its name before Android 13.
        let (mode, rotation) = how.split_once(' ').unwrap_or((how, ""));
        self.sh(&format!("cmd window set-user-rotation {mode} -d {} {rotation}", self.display)).await.map(drop)
    }

    /// The tree of every display as XML, this one's elements whole.
    async fn hierarchy(&self) -> Result<String> {
        // The helper cuts the elements at the edges of the phone's own
        // display, so it reads a virtual one that is turned as that is.
        // Android's own tool cuts none, and takes two seconds longer.
        if self.shows == Shows::Virtual {
            let screen = *self.screen.borrow();
            let turned = (screen.pixels.0 > screen.pixels.1) != (self.picture.natural.0 > self.picture.natural.1);
            let own_turned = self.rotation(0).await?.unwrap_or(0) % 2 == 1;
            if turned != own_turned {
                return self.shared.guest.windows().await;
            }
        }
        self.shared.guest.hierarchy().await
    }

    async fn focused_text(&self) -> Result<Option<String>> {
        guest::focused_text(&self.hierarchy().await?, Some(self.display))
    }

    /// Pastes `text` at the cursor through the phone's clipboard, which is
    /// put back as it was; returns once the app took it.
    async fn paste(&self, text: &str) -> Result<()> {
        let _turn = self.shared.clipboard.lock().await;
        let before = self.focused_text().await?;
        let _restored = Restored {
            control: &self.control,
            // A clipboard without a text gets an empty one: the typed text is
            // not what its user copied.
            text: self.control.paste(text).await?.unwrap_or_default(),
        };
        // Nothing says when the app took it, so the field is read until it
        // holds it. One whose text the tree withholds, as a password's, is
        // waited for no longer than this.
        let taken = async {
            while !pasted(before.as_deref(), self.focused_text().await?.as_deref(), text) {
                tokio::time::sleep(READ_AGAIN).await;
            }
            Ok::<(), DriverError>(())
        };
        if let Ok(read) = tokio::time::timeout(PASTING, taken).await {
            read?;
        }
        Ok(())
    }

    /// Ends the session and what follows the phone.
    fn let_go(&self) {
        self.watching.cancel();
        self.session.lock().expect("the session is intact").take();
    }

    /// Each element of this display, in points.
    async fn elements(&self) -> Result<Vec<RawElement>> {
        fn place(elements: &mut [RawElement], density: f64) {
            for element in elements {
                let Rect { x, y, width, height } = element.frame;
                element.frame = Rect {
                    x: x / density,
                    y: y / density,
                    width: width / density,
                    height: height / density,
                };
                place(&mut element.children, density);
            }
        }
        let xml = self.hierarchy().await?;
        let keyboard = self.shared.guest.keyboard().await;
        let (_, mut elements) = guest::tree(&xml, keyboard.as_deref(), Some(self.display))?;
        place(&mut elements, self.picture.density);
        Ok(elements)
    }
}

/// The rotation `dumpsys window displays` gives `display`.
fn rotation_of(said: &str, display: u32) -> Option<u8> {
    let head = format!("Display: mDisplayId={display}");
    said.lines()
        .map(str::trim)
        .skip_while(|line| !line.strip_prefix(&head).is_some_and(|rest| !rest.starts_with(|next: char| next.is_ascii_digit())))
        .skip(1)
        .take_while(|line| !line.starts_with("Display: mDisplayId="))
        // In quarters; `mCurrentRotation` follows on the phone's own display
        // alone.
        .find_map(|line| line.strip_prefix("mRotation=")?.split_whitespace().next()?.parse().ok())
}

/// Whether `elements` hold a focused text field around `at`.
fn focused_at(elements: &[RawElement], at: &Points) -> bool {
    elements.iter().any(|element| {
        (element.focused == Some(true) && element.role == "text field" && element.frame.contains(at))
            || focused_at(&element.children, at)
    })
}

/// Android's number of the key of USB HID usage `usage`; none for a key
/// Android has none for.
fn code(usage: u32) -> Option<i32> {
    Some(match usage {
        0x04..=0x1d => A + (usage - 0x04) as i32,
        // 1 to 9, then 0.
        0x1e..=0x26 => 8 + (usage - 0x1e) as i32,
        0x27 => 7,
        0x28 => 66,            // Enter
        0x29 => 111,           // Escape
        0x2a => DELETE,        // Backspace
        0x2b => 61,            // Tab
        0x2c => 62,            // Space
        0x2d => 69,            // Minus
        0x2e => 70,            // Equals
        0x2f => 71,            // Left bracket
        0x30 => 72,            // Right bracket
        0x31 => 73,            // Backslash
        0x33 => 74,            // Semicolon
        0x34 => 75,            // Apostrophe
        0x35 => 68,            // Grave
        0x36 => 55,            // Comma
        0x37 => 56,            // Period
        0x38 => 76,            // Slash
        0x39 => 115,           // Caps Lock
        0x4a => 122,           // Home of the line
        0x4b => 92,            // Page up
        0x4c => 112,           // Delete forward
        0x4d => 123,           // End of the line
        0x4e => 93,            // Page down
        0x4f => 22,            // Right
        0x50 => 21,            // Left
        0x51 => 20,            // Down
        0x52 => 19,            // Up
        0xe0 => 113,           // Left Control
        0xe1 => 59,            // Left Shift
        0xe2 => 57,            // Left Alt
        0xe3 => 117,           // Left Meta
        0xe4 => 114,           // Right Control
        0xe5 => 60,            // Right Shift
        0xe6 => 58,            // Right Alt
        0xe7 => 118,           // Right Meta
        _ => return None,
    })
}

/// Android's mask of the modifier of usage `usage`; 0 for another key.
fn mask(usage: u32) -> i32 {
    match usage {
        0xe0 => LEFT_CONTROL,
        0xe1 => LEFT_SHIFT,
        0xe2 => 0x2 | 0x10,
        0xe3 => 0x1_0000 | 0x2_0000,
        0xe4 => 0x1000 | 0x4000,
        0xe5 => 0x1 | 0x80,
        0xe6 => 0x2 | 0x20,
        0xe7 => 0x1_0000 | 0x4_0000,
        _ => 0,
    }
}

impl Device for PhoneDevice {
    fn screen(&self) -> watch::Receiver<Screen> {
        self.screen.clone()
    }

    fn drawn(&self) -> watch::Receiver<u64> {
        self.picture.drawn.subscribe()
    }

    fn ended(&self) -> CancellationToken {
        self.picture.ended.clone()
    }

    fn awake(&self) -> watch::Receiver<bool> {
        self.awake.subscribe()
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Png>> {
        Box::pin(async move {
            self.picture.caught_up(&self.control).await;
            let picture = self.picture.pictures.latest().ok_or_else(|| {
                DriverError::Failed("the screen has drawn nothing yet; launch an app on it".into())
            })?;
            tokio::task::spawn_blocking(move || png(&picture))
                .await
                .map_err(|error| DriverError::Failed(format!("the screenshot was not drawn: {error}")))?
        })
    }

    fn tree(&self) -> BoxFuture<'_, Result<Vec<RawElement>>> {
        Box::pin(self.elements())
    }

    fn touch(&self, phase: TouchPhase, at: Points) -> BoxFuture<'_, Result<()>> {
        let action = match phase {
            TouchPhase::Down => Finger::Down,
            TouchPhase::Move => Finger::Move,
            TouchPhase::Up => Finger::Up,
        };
        Box::pin(async move { self.finger(action, at) })
    }

    fn tap(&self, at: Points, seconds: f64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let finger = self.press_finger(at)?;
            if seconds > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            }
            finger.release()
        })
    }

    fn swipe(&self, from: Points, to: Points, lifts: Lifts) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut finger = self.press_finger(from)?;
            for at in swiped(from, to) {
                tokio::time::sleep(SWIPE_STEP).await;
                finger.moved(at)?;
            }
            if lifts == Lifts::Rested {
                tokio::time::sleep(SWIPE_REST).await;
            }
            finger.release()
        })
    }

    fn long_press(&self) -> BoxFuture<'_, Result<Duration>> {
        Box::pin(async move {
            // Its user may have set another; `null` when nobody did.
            let set = self.sh("settings get secure long_press_timeout").await?;
            Ok(set.trim().parse().map_or(LONG_PRESS, Duration::from_millis))
        })
    }

    fn press(&self, button: Button) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match button {
                Button::Home => self.press_key(HOME, 0),
                Button::Back => self.press_key(BACK, 0),
                Button::VolumeUp => self.press_key(VOLUME_UP, 0),
                Button::VolumeDown => self.press_key(VOLUME_DOWN, 0),
                Button::Lock if self.shows == Shows::Main => self.shared.guest.power().await,
                Button::Lock => Err(DriverError::Failed(
                    "a virtual display has no lock button: it would lock the phone's own screen".into(),
                )),
            }
        })
    }

    fn wake(&self) -> BoxFuture<'_, Result<()>> {
        match self.shows {
            Shows::Main => self.shared.guest.wake(),
            Shows::Virtual => Box::pin(async { Ok(()) }),
        }
    }

    fn key(&self, key: KeyPress) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            // A key Android has no number for does nothing, as a keyboard's.
            let Some(code) = code(key.usage) else { return Ok(()) };
            let meta = {
                let mut held = self.held.lock().expect("the held modifiers are intact");
                if mask(key.usage) != 0 {
                    if key.down { held.insert(key.usage) } else { held.remove(&key.usage) };
                }
                held.iter().fold(0, |meta, usage| meta | mask(*usage))
            };
            self.control.key(code, key.down, meta)
        })
    }

    fn type_keys<'a>(&'a self, typed: &'a [keys::Typed]) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            for &(usage, shift) in typed {
                if let Some(code) = code(usage) {
                    self.press_key(code, if shift { LEFT_SHIFT } else { 0 })?;
                }
            }
            Ok(())
        })
    }

    fn insert<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.paste(text))
    }

    fn set_value<'a>(&'a self, at: Points, text: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.tap(at, 0.0).await?;
            // The keys go to the field that has the focus, so they wait for
            // this one to have it.
            let deadline = Instant::now() + FOCUSING;
            while !focused_at(&self.elements().await?, &at) {
                if Instant::now() > deadline {
                    return Err(DriverError::Failed("the text field did not take the focus".into()));
                }
                tokio::time::sleep(READ_AGAIN).await;
            }
            // Everything it holds is selected and replaced, as a person does.
            self.press_key(A, LEFT_CONTROL)?;
            if text.is_empty() {
                return self.press_key(DELETE, 0);
            }
            self.paste(text).await
        })
    }

    fn orient(&self, orientation: Orientation) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let rotation = self.picture.rotation(orientation);
            let from = self.screen.borrow().orientation;
            let started = std::time::Instant::now();
            if self.shows == Shows::Main {
                let mut before = self.rotation_before.lock().await;
                if before.is_none() {
                    // `free`, or `lock` and the rotation; an Android that
                    // does not say turned freely.
                    let said = self.sh("cmd window user-rotation").await?;
                    let said = said.trim();
                    *before = Some(if said.starts_with("lock") { said.to_owned() } else { "free".into() });
                }
            }
            *self.picture.asked.lock().expect("the asked orientation is intact") = Some(orientation);
            self.set_rotation(&format!("lock {rotation}")).await?;
            // Android turns the display at once, unless the app in front
            // refuses it; the video shows it when it does.
            let turning = async {
                while self.rotation(self.display).await? != Some(rotation) {
                    tokio::time::sleep(READ_AGAIN).await;
                }
                Ok::<(), DriverError>(())
            };
            let turned = tokio::time::timeout(TURN, turning).await;
            if let Ok(Ok(())) = turned {
                // A half turn leaves the video's size, and tells nothing.
                let size = self.screen.borrow().pixels;
                if (size.0 > size.1) == orientation.landscape() {
                    self.picture.sized(size);
                }
                let mut screen = self.screen.clone();
                let shown = screen.wait_for(|screen| screen.orientation == orientation);
                // One that never shows it says so by its screen.
                let _late = tokio::time::timeout(CATCHING_UP, shown).await;
            }
            let outcome = match &turned {
                Ok(Ok(())) => "turned",
                Ok(Err(_)) => "failed",
                Err(_) => "refused",
            };
            tracing::info!(
                event = "mobile_rotation.ended",
                serial = %self.serial,
                display = self.display,
                from = %from,
                to = %orientation,
                ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                outcome,
                "a rotation ended"
            );
            turned.unwrap_or(Ok(()))
        })
    }

    fn appearance(&self) -> BoxFuture<'_, Result<Appearance>> {
        Box::pin(async move {
            Ok(if self.shared.guest.night().await? { Appearance::Dark } else { Appearance::Light })
        })
    }

    fn set_appearance(&self, appearance: Appearance) -> BoxFuture<'_, Result<()>> {
        self.shared.guest.set_night(appearance == Appearance::Dark)
    }

    fn record(&self, sink: Sink) -> BoxFuture<'_, Result<Box<dyn Send>>> {
        Box::pin(async move {
            let load = self.codec.library().await.map_err(|error| DriverError::Failed(error.to_string()))?;
            Ok(Box::new(record::start(&self.picture.pictures, load, sink)) as Box<dyn Send>)
        })
    }

    fn frame(&self, _area: FrameArea) -> BoxFuture<'_, Result<Option<Framed>>> {
        // The picture holds the whole display, corners included, so the frame
        // drawn around it cuts none.
        let screen = *self.screen.borrow();
        Box::pin(async move {
            Ok(Some(Framed {
                frame: Frame::Drawn {
                    corners: LiveCorners::round(0.0),
                },
                screen,
            }))
        })
    }

    fn capture(
        &self,
        size: (u32, u32),
        fps: u32,
        bitrate: u32,
        display: Option<FoldDisplay>,
    ) -> BoxFuture<'_, Result<Box<dyn DeviceCapture>>> {
        Box::pin(async move {
            if display.is_some() {
                return Err(DriverError::Failed("the device does not fold on a hinge".into()));
            }
            let load = self.codec.library().await.map_err(|error| DriverError::Failed(error.to_string()))?;
            let capture = capture::AndroidCapture::start(&self.picture.pictures, load, size, fps, bitrate);
            Ok(Box::new(capture) as Box<dyn DeviceCapture>)
        })
    }

    fn install<'a>(&'a self, file: &'a std::path::Path) -> BoxFuture<'a, Result<InstalledApp>> {
        Box::pin(install_apk(&*self.shared.guest, file))
    }

    fn launch<'a>(&'a self, app: &'a str, restart: bool) -> BoxFuture<'a, Result<Launched>> {
        Box::pin(async move {
            let started = self.shared.guest.launch(app, restart, Some(self.display)).await?;
            Ok(Launched {
                started,
                console: true,
                shown: true,
            })
        })
    }

    fn app_entries<'a>(&'a self, app: &'a str) -> BoxFuture<'a, Result<AppEntries>> {
        Box::pin(async move { Ok(AppEntries::Uid(self.shared.guest.uid(app).await?)) })
    }

    fn detach(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if self.left.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            let before = self.rotation_before.lock().await.take();
            let restored = match before {
                Some(before) => tokio::time::timeout(ANSWERING, self.set_rotation(&before))
                    .await
                    .unwrap_or_else(|_| Err(unreachable(&self.serial, "not answering"))),
                None => Ok(()),
            };
            self.let_go();
            self.phones.leave(&self.serial).await;
            restored
        })
    }

    fn serial(&self) -> Option<String> {
        Some(self.serial.clone())
    }

    fn virtual_display(&self) -> Option<u32> {
        (self.shows == Shows::Virtual).then_some(self.display)
    }
}

/// `picture` as a PNG of the size its screen's screenshots have.
fn png(picture: &Picture) -> Result<Png> {
    let (width, height) = fitted((picture.width, picture.height), SCREENSHOT_LONG_SIDE);
    let pixels = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(picture.width, picture.height, picture.rgba.as_slice())
        .ok_or_else(|| DriverError::Failed("the screen's picture is not as large as it says".into()))?;
    let scaled = image::imageops::resize(&pixels, width, height, image::imageops::FilterType::CatmullRom);
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(scaled)
        .into_rgb8()
        .write_to(&mut encoded, image::ImageFormat::Png)
        .map_err(|error| DriverError::Failed(format!("the screenshot did not encode: {error}")))?;
    Ok(Png {
        bytes: encoded.into_inner().into(),
        width,
        height,
    })
}

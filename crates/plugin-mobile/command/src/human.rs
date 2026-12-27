//! Input as a person gives it, which the user turns on in Settings ›
//! Simulators: on a device opened while it is on, the agent's taps, swipes and
//! typing, its commands' and those of a program that operates the device's
//! surface, go in with a person's timing and ways. The user's own input in the
//! window has them already.
//!
//! ```text
//!   tap      down -- holds -- up            somewhere in the element
//!   flick    down -- speeds up ------ up    lifts as it moves
//!   swipe    down -- fast -- slows -- rests -- up
//!   typing   key -- a gap --- key -- a gap ----- key
//! ```
//!
//! The ranges are those of many people, not of one, and leave out what makes
//! a test fail by chance: nothing misses its element, ends elsewhere than
//! asked, or types a wrong key to take it back.
//!
//! - A key is held for about 100 ms (Kim et al. 2018). Taps on a phone's keys
//!   spread 1.2 to 1.5 mm around a point 0.7 to 1.5 mm below the middle
//!   (Henze et al. 2012), a millimetre being 6.3 points.
//! - People type 36 words a minute on a phone, with a deviation of 13 (Palin
//!   et al. 2019); the rhythm here makes about 55, a quick typist's.
//! - The shapes of the swipes were seen on one person's recordings, whose
//!   ranges are widened here.
//!
//! Every value is drawn from the device's seed, which `open` prints, an
//! action's from a seed of its own: the same actions in the same order after
//! the same seed get the same values again.

use std::{
    f64::consts::{PI, TAU},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    driver::{Device, DriverError, KeyPress, Lifts, Points, Result, TouchPhase},
    keys,
    refs::Listed,
};

/// How often a moving finger says where it is. Screens tell 120 to 270 times a
/// second; a network's jitter leaves no more than this of it.
const STEP: Duration = Duration::from_millis(8);
/// How far from the middle of its element a tap lands at most, as a share of
/// the element's side.
const REACH: f64 = 0.32;

tokio::task_local! {
    /// The human input of the device that the agent's text goes into, while
    /// it does; none while it is off.
    pub static TYPING: Option<Arc<Human>>;
}

/// A device's human input while it is on.
pub struct Human {
    seed: u32,
    actions: Mutex<Draws>,
    /// When the last finger lifted.
    lifted: Mutex<Option<Instant>>,
    /// When the last key went down, or the last phrase in.
    typed: Mutex<Option<Instant>>,
}

impl Human {
    pub fn new(seed: u32) -> Self {
        Self {
            seed,
            actions: Mutex::new(Draws(u64::from(seed))),
            lifted: Mutex::default(),
            typed: Mutex::default(),
        }
    }

    pub fn seed(&self) -> u32 {
        self.seed
    }

    /// The draws of the next action.
    fn action(&self) -> Draws {
        Draws(self.actions.lock().expect("the draws are intact").next())
    }

    /// Where a tap on `listed` lands on a screen of `screen` points: around
    /// its middle, a little below it, and on no other control inside it, such
    /// as a row's switch.
    pub fn landing(&self, listed: &Listed, screen: Points) -> Points {
        let mut draws = self.action();
        let (frame, centre) = (&listed.frame, listed.frame.centre());
        let mut off = |side: f64, lower: f64| {
            let reach = side * REACH;
            (lower + draws.normal() * (side * 0.15).min(8.0)).clamp(-reach, reach)
        };
        for _try in 0..20 {
            let at = Points {
                x: centre.x + off(frame.width, 0.0),
                y: centre.y + off(frame.height, (frame.height * 0.06).min(3.0)),
            };
            let shown = (0.0..screen.x).contains(&at.x) && (0.0..screen.y).contains(&at.y);
            if shown && !listed.controls.iter().any(|control| control.contains(&at)) {
                return at;
            }
        }
        centre
    }

    /// Puts a finger down at `at` and holds it as long as a tap does, no
    /// sooner after the one before than a double tap's second; answers when it
    /// went down.
    pub async fn down(&self, device: &Arc<dyn Device>, at: Points) -> Result<Instant> {
        let mut draws = self.action();
        let last = *self.lifted.lock().expect("the last touch is intact");
        if let Some(last) = last {
            until(last + draws.spread(85.0, 0.25, 60.0, 140.0)).await;
        }
        device.touch(TouchPhase::Down, at).await?;
        let down = Instant::now();
        until(down + draws.spread(75.0, 0.3, 40.0, 130.0)).await;
        Ok(down)
    }

    pub async fn up(&self, device: &Arc<dyn Device>, at: Points) -> Result<()> {
        let lifted = device.touch(TouchPhase::Up, at).await;
        *self.lifted.lock().expect("the last touch is intact") = Some(Instant::now());
        lifted
    }

    /// Taps `at`, or presses it for longer than the device takes for a long
    /// press.
    pub async fn tap(self: &Arc<Self>, device: &Arc<dyn Device>, at: Points, long: bool) -> Result<()> {
        let holds = match long {
            true => Some(device.long_press().await? + self.action().between(80.0, 300.0)),
            false => None,
        };
        let (human, device) = (self.clone(), device.clone());
        whole(async move {
            let held = async {
                let down = human.down(&device, at).await?;
                if let Some(holds) = holds {
                    until(down + holds).await;
                }
                Ok(())
            };
            let held = held.await;
            held.and(human.up(&device, at).await)
        })
        .await
    }

    /// Swipes from `from` to `to`: a flick, which lifts as it moves, or one
    /// that slows down to where it ends and rests there.
    pub async fn swipe(self: &Arc<Self>, device: &Arc<dyn Device>, from: Points, to: Points, lifts: Lifts) -> Result<()> {
        let (human, device) = (self.clone(), device.clone());
        whole(async move {
            let last = *human.lifted.lock().expect("the last touch is intact");
            if let Some(last) = last {
                until(last + human.action().between(60.0, 140.0)).await;
            }
            let moved = async {
                device.touch(TouchPhase::Down, from).await?;
                match lifts {
                    Lifts::Moving => human.moves(&device, Way::flick(from, to, human.action())).await,
                    Lifts::Rested => human.drag(&device, from, to).await,
                }
            };
            let moved = moved.await;
            moved.and(human.up(&device, to).await)
        })
        .await
    }

    /// Moves the finger that is down at `from` to `to` with care, and rests
    /// there, so that what it moved stays when it lifts.
    pub async fn drag(&self, device: &Arc<dyn Device>, from: Points, to: Points) -> Result<()> {
        let mut draws = self.action();
        let rests = draws.between(50.0, 150.0);
        self.moves(device, Way::careful(from, to, draws)).await?;
        until(Instant::now() + rests).await;
        Ok(())
    }

    async fn moves(&self, device: &Arc<dyn Device>, way: Way) -> Result<()> {
        let size = device.screen().borrow().points;
        let started = Instant::now();
        let ends = started + way.takes;
        loop {
            // The last step is a whole one: a short one looks like slowing down.
            let next = Instant::now() + STEP;
            until(if next + STEP / 2 > ends { ends } else { next }).await;
            // Where it is by now, however late the step came.
            let time = started.elapsed().as_secs_f64() / way.takes.as_secs_f64();
            if time >= 1.0 {
                return device.touch(TouchPhase::Move, way.to).await;
            }
            let at = way.at(time);
            let inside = Points { x: at.x.clamp(0.0, size.x - 1.0), y: at.y.clamp(0.0, size.y - 1.0) };
            device.touch(TouchPhase::Move, inside).await?;
        }
    }

    /// Types `keys`, each held for a moment and a gap after the one before.
    pub async fn type_keys(&self, device: &Arc<dyn Device>, keys: &[keys::Typed]) -> Result<()> {
        const SPACE: u32 = 0x2c;
        let mut draws = self.action();
        let mut after_word = false;
        for &(usage, shift) in keys {
            let gap = draws.spread(190.0, 0.4, 80.0, 700.0);
            self.gap(if after_word { gap.mul_f64(1.3) } else { gap }).await;
            after_word = usage == SPACE;
            press(device, usage, shift, draws.between(40.0, 110.0)).await?;
        }
        Ok(())
    }

    /// Presses the key `usage` once.
    pub async fn press_key(&self, device: &Arc<dyn Device>, usage: u32) -> Result<()> {
        press(device, usage, false, self.action().between(40.0, 110.0)).await
    }

    /// How long a key that went down is held.
    pub async fn hold_key(&self) {
        until(Instant::now() + self.action().between(40.0, 110.0)).await;
    }

    /// Enters `text`, which no US keyboard types, a phrase at a time, as an
    /// input method gives it.
    pub async fn insert(&self, device: &Arc<dyn Device>, text: &str) -> Result<()> {
        let mut draws = self.action();
        for phrase in phrases(text, &mut draws) {
            self.gap(draws.spread(500.0, 0.4, 250.0, 1200.0)).await;
            device.insert(phrase).await?;
        }
        Ok(())
    }

    /// Waits until `gap` after what was typed last; what is typed next goes
    /// in now.
    async fn gap(&self, gap: Duration) {
        let last = *self.typed.lock().expect("the last key is intact");
        if let Some(last) = last {
            until(last + gap).await;
        }
        *self.typed.lock().expect("the last key is intact") = Some(Instant::now());
    }
}

/// Presses a key for `holds`.
async fn press(device: &Arc<dyn Device>, usage: u32, shift: bool, holds: Duration) -> Result<()> {
    let device = device.clone();
    whole(async move {
        let key = |usage, down| device.key(KeyPress { usage, down });
        let shifted = if shift { key(keys::SHIFT, true).await } else { Ok(()) };
        let pressed = match shifted {
            Ok(()) => key(usage, true).await,
            failed => failed,
        };
        until(Instant::now() + holds).await;
        let released = key(usage, false).await;
        let unshifted = if shift { key(keys::SHIFT, false).await } else { Ok(()) };
        pressed.and(released).and(unshifted)
    })
    .await
}

/// Runs `action` to its end though the command that asked for it is cancelled:
/// a finger or a key that went down goes up again.
async fn whole(action: impl Future<Output = Result<()>> + Send + 'static) -> Result<()> {
    tokio::spawn(action)
        .await
        .unwrap_or_else(|error| Err(DriverError::Failed(format!("the input did not finish: {error}"))))
}

/// Waits until `at` to the millisecond, which the runtime's own timer is 16 ms
/// off on Windows.
async fn until(at: Instant) {
    let left = at.saturating_duration_since(Instant::now());
    if !left.is_zero() {
        // A sleep that did not run waits for nothing, and hurts nothing.
        let _slept = tokio::task::spawn_blocking(move || std::thread::sleep(left)).await;
    }
}

/// `text` in phrases of two to four characters, cut only before a character
/// that stands alone, so none that is written as several is torn.
fn phrases<'a>(text: &'a str, draws: &mut Draws) -> Vec<&'a str> {
    let alone = |character: char| {
        matches!(character, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}' | '\u{ac00}'..='\u{d7a3}')
    };
    let mut phrases = Vec::new();
    let (mut start, mut held) = (0, 0);
    let mut most = draws.length();
    for (at, character) in text.char_indices() {
        if held >= most && alone(character) {
            phrases.push(&text[start..at]);
            (start, held, most) = (at, 0, draws.length());
        }
        held += 1;
    }
    phrases.push(&text[start..]);
    phrases
}

/// A finger's way from one point to another.
struct Way {
    from: Points,
    to: Points,
    /// How far it bows off the straight line in the middle, in points, to one
    /// side or the other.
    bow: f64,
    takes: Duration,
    speed: Speed,
}

enum Speed {
    /// It speeds up until `peak` of its time, and lifts at `lift` of its
    /// highest speed.
    Flick { peak: f64, lift: f64 },
    /// It is fastest early, and slows down to a stop; the less `early`, the
    /// earlier.
    Careful { early: f64 },
}

impl Way {
    fn flick(from: Points, to: Points, mut draws: Draws) -> Self {
        let distance = (to.x - from.x).hypot(to.y - from.y);
        let takes = ((110.0 + 0.35 * distance) * draws.factor()).clamp(80.0, 500.0);
        let speed = Speed::Flick { peak: draws.number(0.5, 0.85), lift: draws.number(0.6, 0.9) };
        Self { from, to, bow: draws.bow(distance), takes: milliseconds(takes), speed }
    }

    fn careful(from: Points, to: Points, mut draws: Draws) -> Self {
        let distance = (to.x - from.x).hypot(to.y - from.y);
        // Fitts's law, for a target as wide as a finger.
        let takes = ((150.0 + 150.0 * (distance / 28.0 + 1.0).log2()) * draws.factor()).clamp(150.0, 1500.0);
        let speed = Speed::Careful { early: draws.number(0.5, 0.65) };
        Self { from, to, bow: draws.bow(distance), takes: milliseconds(takes), speed }
    }

    /// Where the finger is once `time` of its time has passed.
    fn at(&self, time: f64) -> Points {
        let gone = self.speed.gone(time);
        let (dx, dy) = (self.to.x - self.from.x, self.to.y - self.from.y);
        let distance = dx.hypot(dy).max(f64::EPSILON);
        let off = self.bow * 4.0 * gone * (1.0 - gone);
        Points {
            x: self.from.x + dx * gone - dy / distance * off,
            y: self.from.y + dy * gone + dx / distance * off,
        }
    }
}

impl Speed {
    /// How much of its way the finger has gone once `time` of its time has
    /// passed.
    fn gone(&self, time: f64) -> f64 {
        match *self {
            // The speed is sin² up to the peak and falls to `lift` as cos²:
            // this is what lies under it.
            Self::Flick { peak, lift } => {
                let rest = 1.0 - peak;
                let whole = peak / 2.0 + rest * (1.0 + lift) / 2.0;
                let under = if time < peak {
                    time / 2.0 - peak / TAU * (PI * time / peak).sin()
                } else {
                    let past = time - peak;
                    peak / 2.0 + lift * past + (1.0 - lift) * (past / 2.0 + rest / TAU * (PI * past / rest).sin())
                };
                under / whole
            }
            // The smoothest way from rest to rest, begun faster.
            Self::Careful { early } => {
                let time = time.powf(early);
                time.powi(3) * (10.0 + time * (6.0 * time - 15.0))
            }
        }
    }
}

fn milliseconds(count: f64) -> Duration {
    Duration::from_secs_f64(count / 1000.0)
}

/// Numbers drawn from a seed (SplitMix64), the same ones in every version, so
/// a seed a log names still gives them.
struct Draws(u64);

impl Draws {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    /// Evenly between `low` and `high`.
    fn number(&mut self, low: f64, high: f64) -> f64 {
        low + (self.next() >> 11) as f64 / (1_u64 << 53) as f64 * (high - low)
    }

    /// Around 0 with a deviation of 1 (Box and Muller).
    fn normal(&mut self) -> f64 {
        let (one, other) = (self.number(f64::EPSILON, 1.0), self.number(0.0, 1.0));
        (-2.0 * one.ln()).sqrt() * (TAU * other).cos()
    }

    /// Around `median` as people's times spread, more above it than below, in
    /// milliseconds.
    fn spread(&mut self, median: f64, sigma: f64, low: f64, high: f64) -> Duration {
        milliseconds((median * (sigma * self.normal()).exp()).clamp(low, high))
    }

    /// Evenly between two counts of milliseconds.
    fn between(&mut self, low: f64, high: f64) -> Duration {
        milliseconds(self.number(low, high))
    }

    /// How much longer or shorter than another a movement takes.
    fn factor(&mut self) -> f64 {
        self.number(0.8, 1.2)
    }

    /// How far a way of `distance` bows: 2 to 10 % of it, and no further than
    /// a thumb sways.
    fn bow(&mut self, distance: f64) -> f64 {
        let bow = (distance * (0.045 * (0.5 * self.normal()).exp()).clamp(0.02, 0.1)).min(40.0);
        if self.next() % 2 == 0 { bow } else { -bow }
    }

    /// How many characters a phrase has.
    fn length(&mut self) -> u64 {
        2 + self.next() % 3
    }
}

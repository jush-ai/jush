//! Skydive's commands as the input of a surface: a mouse and a Mac's keyboard,
//! which the surface turns into what its screen takes.

use std::time::{Duration, Instant};

use jush_live_view_protocol::{
    KeyAction, Platform, PointerAction, PointerButton, TEXT_CHARS, ViewerInput, surface::OperatorMessage,
};

use crate::service::{Command, KeyName};

/// How soon a click follows the one before to count as its second, as desktop
/// systems have it by default.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// A key as a page's keyboard event names it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    key: String,
    code: String,
    key_code: u8,
    location: u8,
    /// What it types; none for a key that types nothing.
    text: Option<String>,
    /// The Shift a keyboard types it with.
    shifted: bool,
}

/// The modifier keys by Skydive's names, each with its bit, as CDP numbers
/// them.
const MODIFIERS: [(&str, u8, &str, &str, u8); 6] = [
    ("option", 1, "Alt", "AltLeft", 18),
    ("alt", 1, "Alt", "AltLeft", 18),
    ("ctrl", 2, "Control", "ControlLeft", 17),
    ("cmd", 4, "Meta", "MetaLeft", 91),
    ("win", 4, "Meta", "MetaLeft", 91),
    ("shift", 8, "Shift", "ShiftLeft", 16),
];
/// The names of modifier keys that a keyboard of the other platform has.
const MAC_ONLY: [&str; 2] = ["option", "cmd"];
const WINDOWS_ONLY: [&str; 2] = ["alt", "win"];
const SHIFT: u8 = 8;
/// Control and Command, with which a key types nothing.
const SHORTCUT: u8 = 2 | 4;

/// The keys that type nothing, by Skydive's names.
const NAMED: [(&str, &str, u8); 16] = [
    ("backspace", "Backspace", 8),
    ("tab", "Tab", 9),
    ("enter", "Enter", 13),
    ("return", "Enter", 13),
    ("escape", "Escape", 27),
    ("esc", "Escape", 27),
    ("pageup", "PageUp", 33),
    ("pagedown", "PageDown", 34),
    ("end", "End", 35),
    ("home", "Home", 36),
    ("left", "ArrowLeft", 37),
    ("up", "ArrowUp", 38),
    ("right", "ArrowRight", 39),
    ("down", "ArrowDown", 40),
    ("delete", "Delete", 46),
    ("insert", "Insert", 45),
];

/// The keys of a US keyboard that type a sign: the sign alone, with Shift, the
/// key's code and its number.
const SIGNS: [(char, char, &str, u8); 21] = [
    ('1', '!', "Digit1", 49),
    ('2', '@', "Digit2", 50),
    ('3', '#', "Digit3", 51),
    ('4', '$', "Digit4", 52),
    ('5', '%', "Digit5", 53),
    ('6', '^', "Digit6", 54),
    ('7', '&', "Digit7", 55),
    ('8', '*', "Digit8", 56),
    ('9', '(', "Digit9", 57),
    ('0', ')', "Digit0", 48),
    ('-', '_', "Minus", 189),
    ('=', '+', "Equal", 187),
    ('[', '{', "BracketLeft", 219),
    (']', '}', "BracketRight", 221),
    ('\\', '|', "Backslash", 220),
    (';', ':', "Semicolon", 186),
    ('\'', '"', "Quote", 222),
    (',', '<', "Comma", 188),
    ('.', '>', "Period", 190),
    ('/', '?', "Slash", 191),
    ('`', '~', "Backquote", 192),
];

fn button(name: Option<&str>) -> (PointerButton, u8) {
    match name {
        Some("right") => (PointerButton::Right, 2),
        Some("middle") => (PointerButton::Middle, 4),
        _ => (PointerButton::Left, 1),
    }
}

/// The key that types `character`.
fn typing(character: char) -> Key {
    let key = |code: String, key_code, shifted| Key {
        key: character.to_string(),
        code,
        key_code,
        location: 0,
        text: Some(character.to_string()),
        shifted,
    };
    if character.is_ascii_alphabetic() {
        let upper = character.to_ascii_uppercase();
        return key(format!("Key{upper}"), upper as u8, character.is_ascii_uppercase());
    }
    if character == ' ' {
        return key("Space".into(), 32, false);
    }
    match SIGNS.iter().find(|(plain, shifted, ..)| *plain == character || *shifted == character) {
        Some((plain, _, code, key_code)) => key((*code).to_owned(), *key_code, *plain != character),
        // On no key of the keyboard: it comes as the text it is.
        None => key(String::new(), 0, false),
    }
}

/// The key `name` names; none for one this keyboard lacks.
fn key(name: &KeyName) -> Option<Key> {
    if let Some(character) = name.character.as_deref().and_then(|text| text.chars().next()) {
        return Some(typing(character));
    }
    let name = name.key.as_deref()?;
    let mut characters = name.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        return Some(typing(character));
    }
    let lower = name.to_ascii_lowercase();
    if lower == "space" {
        return Some(typing(' '));
    }
    if let Some((_, _, key, code, key_code)) = MODIFIERS.iter().find(|(modifier, ..)| *modifier == lower) {
        return Some(Key {
            key: (*key).to_owned(),
            code: (*code).to_owned(),
            key_code: *key_code,
            location: 1,
            text: None,
            shifted: false,
        });
    }
    let named = NAMED.iter().find(|(named, ..)| *named == lower);
    let (key, key_code) = match named {
        Some((_, key, key_code)) => ((*key).to_owned(), *key_code),
        None => {
            let number: u8 = lower.strip_prefix('f')?.parse().ok().filter(|number| (1..=12).contains(number))?;
            (format!("F{number}"), 111 + number)
        }
    };
    Some(Key { code: key.clone(), key, key_code, location: 0, text: None, shifted: false })
}

/// The bit of a modifier key; none for another key.
fn modifier(code: &str) -> Option<u8> {
    MODIFIERS.iter().find(|(_, _, _, modifier, _)| *modifier == code).map(|(_, bit, ..)| *bit)
}

/// Where the pointer is before Skydive says: a screen scrolls from there, and
/// a finger from the edge has no way to go.
fn middle(screen: (f64, f64)) -> (f64, f64) {
    (screen.0 / 2.0, screen.1 / 2.0)
}

/// The mouse and the keyboard as Skydive left them, in the screen's
/// coordinates.
pub struct Operator {
    /// The platform whose keyboard it is, as the session names it.
    platform: Platform,
    at: (f64, f64),
    /// The buttons held, as a page's pointer event counts them.
    buttons: u8,
    held: Vec<Key>,
    /// The last click: when, where, with which button and how many in a row.
    clicked: Option<(Instant, (f64, f64), PointerButton, u8)>,
}

impl Operator {
    /// One on a screen of the size `screen` that did nothing yet.
    pub fn new(screen: (f64, f64), platform: Platform) -> Self {
        Self { platform, at: middle(screen), buttons: 0, held: Vec::new(), clicked: None }
    }

    /// The screen has the size `screen` now, where its pointer's place shows
    /// something else, if it is on it at all.
    pub fn resized(&mut self, screen: (f64, f64)) {
        self.at = middle(screen);
    }

    /// The screen refused the last command, before which the pointer was at
    /// `from`: lets go everything held, whatever that command held or let go.
    pub fn refused(&mut self, from: (f64, f64)) -> Vec<OperatorMessage> {
        self.at = from;
        self.clicked = None;
        self.release()
    }

    /// Where its pointer is.
    pub fn at(&self) -> (f64, f64) {
        self.at
    }

    /// The modifier keys it holds, by Skydive's names.
    pub fn held_modifiers(&self) -> Vec<&'static str> {
        let others = if self.platform == Platform::Windows { MAC_ONLY } else { WINDOWS_ONLY };
        MODIFIERS
            .iter()
            .filter(|(name, _, _, code, _)| !others.contains(name) && self.held.iter().any(|key| key.code == *code))
            .map(|(name, ..)| *name)
            .collect()
    }

    fn modifiers(&self) -> u8 {
        self.held.iter().filter_map(|key| modifier(&key.code)).fold(0, |bits, bit| bits | bit)
    }

    /// The input of `command`, which gives places and distances in a picture
    /// of the size `picture`, to a screen of the size `screen`; none for a
    /// command that is no input or that the keyboard has no key for.
    pub fn input(
        &mut self,
        command: &Command,
        picture: (f64, f64),
        screen: (f64, f64),
    ) -> Option<Vec<OperatorMessage>> {
        let across = screen.0 / picture.0;
        let down = screen.1 / picture.1;
        let place = |now: (f64, f64), x: Option<crate::service::Axis>, y: Option<crate::service::Axis>| {
            let x = x.unwrap_or_default().from(now.0 / across) * across;
            let y = y.unwrap_or_default().from(now.1 / down) * down;
            (x.clamp(0.0, screen.0), y.clamp(0.0, screen.1))
        };
        let inputs = match command {
            Command::Move { x, y } => {
                self.at = place(self.at, Some(*x), Some(*y));
                vec![self.pointer(PointerAction::Move, PointerButton::None, 0)]
            }
            Command::Click { button: name, count, x, y } => {
                let mut inputs = Vec::new();
                if x.is_some() || y.is_some() {
                    self.at = place(self.at, *x, *y);
                    inputs.push(self.pointer(PointerAction::Move, PointerButton::None, 0));
                }
                let (button, bit) = button(name.as_deref());
                for _ in 0..count.unwrap_or(1).clamp(1, 3) {
                    let clicks = self.clicks(button);
                    self.buttons |= bit;
                    inputs.push(self.pointer(PointerAction::Down, button, clicks));
                    self.buttons &= !bit;
                    inputs.push(self.pointer(PointerAction::Up, button, clicks));
                }
                inputs
            }
            Command::Drag { button: name } => vec![self.press(name.as_deref())],
            Command::Hold { button: Some(name), .. } => vec![self.press(Some(name))],
            Command::Release { button: Some(name), .. } => vec![self.let_go(Some(name))],
            Command::Hold { button: None, key: name } => {
                let key = key(name)?;
                if self.held.iter().any(|held| held.code == key.code) {
                    return Some(Vec::new());
                }
                self.held.push(key.clone());
                vec![self.key(KeyAction::Down, &key)]
            }
            Command::Release { button: None, key: name } => match key(name) {
                Some(key) => {
                    self.held.retain(|held| held.code != key.code);
                    vec![self.key(KeyAction::Up, &key)]
                }
                None => return Some(self.release()),
            },
            Command::Press(name) => {
                let key = key(name)?;
                vec![self.key(KeyAction::Down, &key), self.key(KeyAction::Up, &key)]
            }
            Command::Text { text } => {
                let characters: Vec<char> = text.chars().collect();
                characters
                    .chunks(TEXT_CHARS)
                    .map(|part| ViewerInput::Text { text: part.iter().collect() })
                    .collect()
            }
            // Skydive counts a wheel turned away from the user as positive,
            // a page the other way round.
            Command::Scroll { dx, dy } => vec![ViewerInput::Wheel {
                x: self.at.0,
                y: self.at.1,
                delta_x: (-dx * across).clamp(-10_000.0, 10_000.0),
                delta_y: (-dy * down).clamp(-10_000.0, 10_000.0),
                modifiers: self.modifiers(),
            }],
            Command::Sleep { .. } | Command::Ink { .. } | Command::Label { .. } | Command::Stop {} | Command::Unknown => {
                return None;
            }
        };
        Some(inputs.into_iter().map(|input| OperatorMessage::Input { input }).collect())
    }

    /// Whether it holds a key or a button.
    pub fn holds(&self) -> bool {
        self.buttons != 0 || !self.held.is_empty()
    }

    /// Lets go everything held.
    pub fn release(&mut self) -> Vec<OperatorMessage> {
        self.held.clear();
        self.buttons = 0;
        vec![OperatorMessage::Release {}]
    }

    /// How many clicks of `button` in a row the next one makes.
    fn clicks(&mut self, button: PointerButton) -> u8 {
        let now = Instant::now();
        let count = match self.clicked {
            Some((when, at, with, count))
                if with == button && at == self.at && now.duration_since(when) < DOUBLE_CLICK && count < 3 =>
            {
                count + 1
            }
            _ => 1,
        };
        self.clicked = Some((now, self.at, button, count));
        count
    }

    fn press(&mut self, name: Option<&str>) -> ViewerInput {
        let (button, bit) = button(name);
        self.buttons |= bit;
        self.pointer(PointerAction::Down, button, 1)
    }

    fn let_go(&mut self, name: Option<&str>) -> ViewerInput {
        let (button, bit) = button(name);
        self.buttons &= !bit;
        self.pointer(PointerAction::Up, button, 1)
    }

    fn pointer(&self, action: PointerAction, button: PointerButton, click_count: u8) -> ViewerInput {
        // A move names the button that drags.
        let button = match action {
            PointerAction::Move if self.buttons & 1 != 0 => PointerButton::Left,
            PointerAction::Move if self.buttons & 2 != 0 => PointerButton::Right,
            _ => button,
        };
        ViewerInput::Pointer {
            action,
            x: self.at.0,
            y: self.at.1,
            button,
            buttons: self.buttons,
            click_count,
            modifiers: self.modifiers(),
        }
    }

    fn key(&self, action: KeyAction, key: &Key) -> ViewerInput {
        let modifiers = self.modifiers() | if key.shifted { SHIFT } else { 0 };
        let types = action == KeyAction::Down && modifiers & SHORTCUT == 0;
        ViewerInput::Key {
            action,
            key: key.key.clone(),
            code: key.code.clone(),
            key_code: key.key_code,
            modifiers,
            repeat: false,
            location: key.location,
            text: key.text.clone().filter(|_| types),
            alt_graph: false,
        }
    }
}

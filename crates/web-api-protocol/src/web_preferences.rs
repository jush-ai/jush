//! The web app's preferences, which Jush's server keeps beside those the core
//! acts on (`settings.rs`): how the pages look and react, what they remember,
//! and what the server does for them. A page reads and changes both as one
//! value ([`PagePreferences`]).
//!
//! As the core's, they hold saved overrides only: whatever is absent uses the
//! web app's defaults.

use garde::Validate;
use jush_command_protocol::COMMAND_LOCALE_LANGUAGES;
use crate::settings::SavedLocale;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::conversations::ModelSettings;
use crate::ids::DeviceId;
use crate::settings::{Language, Preferences, PreferencesPatch};

/// Whether the page follows the system's light or dark scheme or fixes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    System,
    Light,
    Dark,
}

/// The page's neutral tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Ink,
    Warm,
}

/// The page's accent color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    Blue,
    Purple,
    Pink,
    Red,
    Orange,
    Green,
    Teal,
}

/// Appearance overrides. In a patch, each field that is present replaces the
/// saved one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Appearance {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Theme")]
    #[garde(skip)]
    pub theme: Option<Theme>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Tone")]
    #[garde(skip)]
    pub tone: Option<Tone>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Accent")]
    #[garde(skip)]
    pub accent: Option<Accent>,
    /// The text size in pixels.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "u8")]
    #[garde(range(min = 12, max = 18))]
    pub font_size: Option<u8>,
}

/// One set's keyboard shortcut overrides: each a key sequence the web app reads,
/// written in the set's notation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Shortcuts {
    /// A new conversation.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub new: Option<String>,
    /// Showing or hiding the sidebar.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub sidebar: Option<String>,
    /// Opening the settings.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub settings: Option<String>,
    /// Opening the search window.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub search: Option<String>,
    /// Searching the names and the text of the conversation's files, in
    /// Files.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub search_files: Option<String>,
    /// Finding where the user is: Search in Files in Files, the
    /// conversations' search elsewhere.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub find: Option<String>,    /// Switching to the workspace at place 1 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace1: Option<String>,
    /// Switching to the workspace at place 2 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace2: Option<String>,
    /// Switching to the workspace at place 3 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace3: Option<String>,
    /// Switching to the workspace at place 4 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace4: Option<String>,
    /// Switching to the workspace at place 5 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace5: Option<String>,
    /// Switching to the workspace at place 6 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace6: Option<String>,
    /// Switching to the workspace at place 7 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace7: Option<String>,
    /// Switching to the workspace at place 8 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace8: Option<String>,
    /// Switching to the workspace at place 9 of the user's order.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub workspace9: Option<String>,
}

/// A change to one set's shortcut overrides: a key sequence sets one, `null`
/// removes it, and an absent one stays as saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutsPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub new: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub sidebar: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub settings: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub search: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub search_files: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub find: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace1: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace2: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace3: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace4: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace5: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace6: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace7: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace8: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(skip)]
    pub workspace9: Option<Option<String>>,
}

/// The two sets of keyboard shortcuts: a page uses the Mac's on macOS and the
/// PC's on Windows and Linux. A key sequence is written in its set's notation,
/// `⇧⌘O` in the Mac's and `Ctrl+Shift+O` in the PC's, and a change to one set
/// leaves the other as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutSets {
    #[garde(dive)]
    pub mac: Shortcuts,
    #[garde(dive)]
    pub pc: Shortcuts,
}

/// A change to the shortcut sets: each set's change, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutSetsPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ShortcutsPatch")]
    #[garde(dive)]
    pub mac: Option<ShortcutsPatch>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ShortcutsPatch")]
    #[garde(dive)]
    pub pc: Option<ShortcutsPatch>,
}

/// Where a new project lives: the user's Cloud or one of their devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectDeviceKind {
    Cloud,
    Device,
}

/// Where New project starts: the kind the user last chose and the device last
/// chosen in its device menu, kept while the Cloud is chosen. A device the user no
/// longer has stays here; the dialog chooses no device for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectDeviceChoice {
    #[garde(skip)]
    pub kind: ProjectDeviceKind,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "DeviceId")]
    #[garde(skip)]
    pub device_id: Option<DeviceId>,
}

/// What a message the user sends while the agent works does: steer the running
/// turn or wait in the queue. Absent means steer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendWhileRunning {
    Steer,
    Queue,
}

/// What Enter does in a message field on a phone: start a new line or send.
/// Absent means new line. A computer's Enter always sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnterOnPhone {
    NewLine,
    Send,
}

/// The time zone and languages the user's browser last reported, and the
/// language its page resolved for *System*. A command receives the browser's
/// facts alone, as a [`SavedLocale`], whose contract with the runners stays
/// as it is: the page's language is the page's and the backend's mail's, not a
/// command's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BrowserLocale {
    #[garde(length(chars, min = 1, max = 64))]
    pub time_zone: String,
    #[garde(
        length(min = 1, max = COMMAND_LOCALE_LANGUAGES),
        inner(length(chars, min = 1, max = 64))
    )]
    pub languages: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Language")]
    #[garde(skip)]
    pub language: Option<Language>,
}

impl BrowserLocale {
    /// The browser's facts a command receives.
    pub fn command_locale(self) -> SavedLocale {
        SavedLocale {
            time_zone: self.time_zone,
            languages: self.languages,
        }
    }
}

/// The language the user chose in Settings › General: one Jush speaks, or
/// the system's, which follows the browser's languages. Absent means
/// `system`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum LanguageChoice {
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "de")]
    German,
    #[serde(rename = "es-419")]
    LatinAmericanSpanish,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "pt-BR")]
    BrazilianPortuguese,
    #[serde(rename = "zh-Hans")]
    SimplifiedChinese,
    #[serde(rename = "zh-Hant")]
    TraditionalChinese,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "ko")]
    Korean,
}

impl LanguageChoice {
    /// The language the choice speaks: for `system`, the one the user's
    /// page resolved and reported, `page`, or English before any page has.
    pub fn resolve(self, page: Option<Language>) -> Language {
        match self {
            Self::System => page.unwrap_or(Language::English),
            Self::English => Language::English,
            Self::German => Language::German,
            Self::LatinAmericanSpanish => Language::LatinAmericanSpanish,
            Self::French => Language::French,
            Self::BrazilianPortuguese => Language::BrazilianPortuguese,
            Self::SimplifiedChinese => Language::SimplifiedChinese,
            Self::TraditionalChinese => Language::TraditionalChinese,
            Self::Japanese => Language::Japanese,
            Self::Korean => Language::Korean,
        }
    }
}

/// The most windows pinned to the taskbar: bounds what one preference stores,
/// well past the windows the pages have.
pub const TASKBAR_PINS_MAX: usize = 32;

/// The file tree beside a file, as the user left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileTree {
    #[garde(skip)]
    pub shown: bool,
    /// In px, within what its divider allows.
    #[garde(range(min = 120, max = 480))]
    pub width: u16,
}

/// The preferences the server keeps of a user, for the web app alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebPreferences {
    #[garde(dive)]
    pub appearance: Appearance,
    #[garde(dive)]
    pub shortcuts: ShortcutSets,
    /// The model settings a new conversation outside a project starts with,
    /// as the user last chose them there; existing conversations keep their
    /// own.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ModelSettings")]
    #[garde(dive)]
    pub last_model: Option<ModelSettings>,
    /// Where New project starts, as the user last chose it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ProjectDeviceChoice")]
    #[garde(dive)]
    pub last_project_device: Option<ProjectDeviceChoice>,
    /// The language of the user's pages and of the mail the backend sends
    /// them.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "LanguageChoice")]
    #[garde(skip)]
    pub language: Option<LanguageChoice>,
    /// The time zone and languages the user's browser last reported, which
    /// commands receive in their command context: a zone the backend knows,
    /// in its IANA spelling, and each language once as its canonical tag.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "BrowserLocale")]
    #[garde(dive)]
    pub locale: Option<BrowserLocale>,
    /// What Enter does with a message while the agent works.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "SendWhileRunning")]
    #[garde(skip)]
    pub send_while_running: Option<SendWhileRunning>,
    /// What Enter does in a message field on a phone.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "EnterOnPhone")]
    #[garde(skip)]
    pub enter_on_phone: Option<EnterOnPhone>,
    /// Whether the page shows an error of its own that no caller shows, with
    /// an ID that finds its line in the log. The page logs every error
    /// either way. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub show_unexpected_errors: Option<bool>,
    /// Whether the user went on past the dialog about using several
    /// subscription accounts (`crates/provider-registry/src/rotation.rs`), which then
    /// never shows again. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub multi_account_warned: Option<bool>,
    /// Whether a root's answer offers the replies the user is likely to send
    /// next (`crates/backend-user-shard/src/list/suggestion_request.rs`).
    /// Absent means yes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub suggested_replies: Option<bool>,
    /// Whether a conversation shows the model's output over its composer:
    /// the tokens and the speed of the request running, then the last
    /// turn's speed. Absent means yes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub output_speed: Option<bool>,
    /// The windows pinned to a conversation's taskbar, by id, in their
    /// order, the same in every conversation. Absent means none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Vec<String>")]
    #[garde(length(max = TASKBAR_PINS_MAX), inner(length(min = 1, max = 64)))]
    pub taskbar_pins: Option<Vec<String>>,
    /// Whether the file tree beside a file shows, and how wide it is.
    /// Absent means shown, at its default width.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "FileTree")]
    #[garde(dive)]
    pub file_tree: Option<FileTree>,
    /// The rules for what Jush keeps on the user's devices, which `PUT
    /// /storage/rules` sets. Absent means the defaults.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "crate::storage::StorageRules")]
    #[garde(dive)]
    pub storage: Option<crate::storage::StorageRules>,
}

impl WebPreferences {
    /// Whether answers offer suggested replies, Settings › Agent's switch,
    /// on unless the user turned it off.
    pub fn suggests_replies(&self) -> bool {
        self.suggested_replies.unwrap_or(true)
    }

    /// The language of what the server writes to the user: the one they
    /// chose, or with System the one their page last resolved.
    pub fn resolved_language(&self) -> Language {
        self.language
            .unwrap_or(LanguageChoice::System)
            .resolve(self.locale.as_ref().and_then(|locale| locale.language))
    }
}

/// The changes of [`WebPreferences`] in a patch; everything absent stays as
/// saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebPreferencesPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Appearance")]
    #[garde(dive)]
    pub appearance: Option<Appearance>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ShortcutSetsPatch")]
    #[garde(dive)]
    pub shortcuts: Option<ShortcutSetsPatch>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ModelSettings")]
    #[garde(dive)]
    pub last_model: Option<ModelSettings>,
    /// Replaces the saved choice whole.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ProjectDeviceChoice")]
    #[garde(dive)]
    pub last_project_device: Option<ProjectDeviceChoice>,
    /// The language of the user's pages and of the mail the backend sends
    /// them.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "LanguageChoice")]
    #[garde(skip)]
    pub language: Option<LanguageChoice>,
    /// A time zone the backend does not know or a malformed language tag is
    /// refused.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "BrowserLocale")]
    #[garde(dive)]
    pub locale: Option<BrowserLocale>,
    /// What Enter does with a message while the agent works.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "SendWhileRunning")]
    #[garde(skip)]
    pub send_while_running: Option<SendWhileRunning>,
    /// What Enter does in a message field on a phone.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "EnterOnPhone")]
    #[garde(skip)]
    pub enter_on_phone: Option<EnterOnPhone>,
    /// Whether the page shows an error of its own that no caller shows, with
    /// an ID that finds its line in the log. The page logs every error
    /// either way. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub show_unexpected_errors: Option<bool>,
    /// Whether the user went on past the dialog about using several
    /// subscription accounts (`crates/provider-registry/src/rotation.rs`), which then
    /// never shows again. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub multi_account_warned: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub suggested_replies: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub output_speed: Option<bool>,
    /// Replaces the pins whole.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Vec<String>")]
    #[garde(length(max = TASKBAR_PINS_MAX), inner(length(min = 1, max = 64)))]
    pub taskbar_pins: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "FileTree")]
    #[garde(dive)]
    pub file_tree: Option<FileTree>,
}

/// A user's preferences as a page has them: the core's and the web app's own,
/// the fields of both side by side.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PagePreferences {
    #[serde(flatten)]
    pub core: Preferences,
    #[serde(flatten)]
    pub web: WebPreferences,
}

/// `PATCH /settings/preferences` of Jush's server: the overrides to change,
/// the fields of both parts side by side; everything absent stays as saved.
/// It names no `commandLocale`, which the server writes from the `locale` a
/// browser reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields, transform = without_command_locale)]
pub struct PagePreferencesPatch {
    #[serde(flatten)]
    pub core: PreferencesPatch,
    #[serde(flatten)]
    pub web: WebPreferencesPatch,
}

const COMMAND_LOCALE: &str = "commandLocale";

fn without_command_locale(schema: &mut Schema) {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.retain(|name, _| name != COMMAND_LOCALE);
    }
}

/// The web app's fields first, then the core's, which refuse what neither
/// part knows.
impl<'de> Deserialize<'de> for PagePreferencesPatch {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Parts {
            #[serde(flatten)]
            web: WebPreferencesPatch,
            #[serde(flatten)]
            rest: Map<String, Value>,
        }
        let Parts { web, rest } = Parts::deserialize(deserializer)?;
        if rest.contains_key(COMMAND_LOCALE) {
            return Err(serde::de::Error::custom("commandLocale follows the locale a browser reports"));
        }
        let core = PreferencesPatch::deserialize(Value::Object(rest)).map_err(serde::de::Error::custom)?;
        Ok(Self { core, web })
    }
}

/// A refused field is named as the body has it, without its part.
impl Validate for PagePreferencesPatch {
    type Context = ();

    fn validate_into(&self, context: &(), parent: &mut dyn FnMut() -> garde::Path, report: &mut garde::Report) {
        self.core.validate_into(context, parent, report);
        self.web.validate_into(context, parent, report);
    }
}

/// `{ preferences }`: the answer of `GET` and `PATCH /settings/preferences` of
/// Jush's server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserPagePreferences {
    pub preferences: PagePreferences,
}

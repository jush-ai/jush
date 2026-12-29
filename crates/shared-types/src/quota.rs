//! A subscription account's quota snapshot
//! (`crates/provider-common/src/quota.rs`): the vendor's latest report of how
//! much of the account's plan is used.
//!
//! The backend stores it with the account, without the vendor's payload, and
//! reads it back, so it refuses unknown fields.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{MAX_SAFE_INTEGER, Nullable, Timestamp};

/// How old an account's snapshot may be before a choice under Smart, or an
/// agent that asks for it, has it read again.
const SNAPSHOT_FRESH_MS: i64 = 5 * 60 * 1000;

/// Whether a report the vendor made at `read` is older than five minutes at
/// `now`.
pub fn quota_is_old(read: Timestamp, now: Timestamp) -> bool {
    now.as_millisecond() - read.as_millisecond() > SNAPSHOT_FRESH_MS
}

/// The latest report of one account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaSnapshot {
    #[garde(skip)]
    pub observed_at: Timestamp,
    /// Which path filled the snapshot last.
    #[garde(skip)]
    pub source: SnapshotSource,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<QuotaPlan>")]
    #[garde(dive)]
    pub plan: Option<QuotaPlan>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub account_label: Option<String>,
    /// Each window as its own source said last; one the vendor does not
    /// report is absent.
    #[garde(dive)]
    pub windows: Vec<QuotaWindow>,
}

/// How a snapshot was filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotSource {
    /// A request to the vendor's usage endpoint.
    Probe,
    /// The quota a vendor reported beside a live inference response.
    Observation,
}

serde_plain::derive_display_from_serialize!(SnapshotSource);
serde_plain::derive_fromstr_from_deserialize!(SnapshotSource);

/// The account's plan: the vendor's id and the name the user reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaPlan {
    #[garde(length(chars, min = 1))]
    pub id: String,
    #[garde(skip)]
    pub label: String,
}

/// One limit the vendor meters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaWindow {
    /// A stable id, such as `primary`, `five_hour` or `monthly`.
    #[garde(length(chars, min = 1))]
    pub id: String,
    /// What the window meters; the page names the window from it, its
    /// period and its scope.
    #[garde(skip)]
    pub kind: QuotaKind,
    /// The share used, from 0 to 100; null when unknown.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<f64>")]
    #[garde(range(min = 0.0, max = 100.0))]
    pub used_percent: Option<f64>,
    /// The amount used, in the window's unit, when the vendor reports it.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<f64>")]
    #[garde(skip)]
    pub used: Option<f64>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<f64>")]
    #[garde(skip)]
    pub limit: Option<f64>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<QuotaUnit>")]
    #[garde(skip)]
    pub unit: Option<QuotaUnit>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    #[garde(skip)]
    pub resets_at: Option<Timestamp>,
    /// How long one period of the window lasts, in seconds, as the vendor
    /// states it; null when unknown. A snapshot stored before windows
    /// stated it reads as unknown.
    #[serde(default)]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub period_seconds: Option<u64>,
    /// When the request whose response gave this value started, the
    /// probe's or the inference request's
    /// (`crates/provider-common/src/quota.rs`); null when unknown, which any
    /// update replaces. A
    /// snapshot stored before windows kept it reads as unknown.
    #[serde(default)]
    #[schemars(with = "Nullable<Timestamp>")]
    #[garde(skip)]
    pub requested_at: Option<Timestamp>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<QuotaSeverity>")]
    #[garde(skip)]
    pub severity: Option<QuotaSeverity>,
    /// What the window applies to when that is narrower than the account,
    /// such as one model.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<QuotaScope>")]
    #[garde(skip)]
    pub scope: Option<QuotaScope>,
}

/// What a window meters, which with its period and its scope names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaKind {
    /// A share of use over a period, such as a five-hour limit.
    Limit,
    /// Credits of a period.
    Credits,
    /// A rate of requests.
    Requests,
    /// A rate of tokens.
    Tokens,
    /// A ceiling with no period, such as an on-demand cap.
    Cap,
}

/// What names a window: the parts of a
/// [`QuotaWindow`] the page words its name from, in the user's language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaWindowName {
    #[garde(skip)]
    pub kind: QuotaKind,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub period_seconds: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<QuotaScope>")]
    #[garde(skip)]
    pub scope: Option<QuotaScope>,
}

impl QuotaWindow {
    /// The parts that name this window.
    pub fn name(&self) -> QuotaWindowName {
        QuotaWindowName {
            kind: self.kind,
            period_seconds: self.period_seconds,
            scope: self.scope.clone(),
        }
    }

    /// Whether the window's reset has passed at `now`: nothing of it is used
    /// then, and when it next resets is unknown, though the vendor's last
    /// report, made before, says how much was used.
    pub fn has_reset(&self, now: Timestamp) -> bool {
        self.resets_at.is_some_and(|reset| reset <= now)
    }

    /// The window as an image's answer reports it: one of the account's
    /// image windows, apart from its own window of the same name.
    #[must_use]
    pub fn of_images(mut self) -> Self {
        self.id = images_window_id(&self.id);
        self.scope = Some(QuotaScope {
            kind: IMAGES_SCOPE.to_owned(),
            label: None,
            model_ids: Vec::new(),
        });
        self
    }

    /// Whether the window counts for a request that `metered` says: one on
    /// images only for an image.
    pub fn counts_for(&self, metered: Metered) -> bool {
        !self.on_images() || metered == Metered::Images
    }

    /// Whether the window is one of the account's image windows, which only
    /// an image's answer reports.
    pub fn on_images(&self) -> bool {
        self.scope.as_ref().is_some_and(|scope| scope.kind == IMAGES_SCOPE)
    }
}

impl QuotaSnapshot {
    /// When the windows of what `metered` says were last read, the start of
    /// the latest request that reported one: the account's own windows, or
    /// its image windows. None when none of them says, as in a snapshot
    /// stored before windows kept the time.
    pub fn read_at(&self, metered: Metered) -> Option<Timestamp> {
        self.windows
            .iter()
            .filter(|window| window.on_images() == (metered == Metered::Images))
            .filter_map(|window| window.requested_at)
            .max()
    }
}

/// The scope of a window an image's answer reports (`QuotaScope::kind`).
pub const IMAGES_SCOPE: &str = "images";

/// The id of the image window an image's answer reports under the vendor's
/// id `id`.
pub fn images_window_id(id: &str) -> String {
    format!("images:{id}")
}

/// What a request is for, which decides the windows its answer reports and
/// those of an account that count for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metered {
    /// Anything but an image, such as a turn: the account's own windows.
    Account,
    /// An image: the account's own windows and its image windows.
    Images,
}

/// The unit of a window's amounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaUnit {
    Percent,
    Credits,
    /// Hundredths of a dollar.
    UsdMinor,
    Requests,
    Tokens,
}

serde_plain::derive_display_from_serialize!(QuotaUnit);
serde_plain::derive_fromstr_from_deserialize!(QuotaUnit);

/// How close a window is to its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSeverity {
    Normal,
    Warning,
    Critical,
}

serde_plain::derive_display_from_serialize!(QuotaSeverity);
serde_plain::derive_fromstr_from_deserialize!(QuotaSeverity);

/// The part of an account a window meters, such as one model or a group of
/// models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaScope {
    pub kind: String,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub label: Option<String>,
    /// The models a model scope counts for, by their catalog ids, when the
    /// vendor names them, as for a group of models with a name of its own
    /// (`Claude and GPT`); empty when the label names the model, as `Sonnet`
    /// does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_ids: Vec<String>,
}

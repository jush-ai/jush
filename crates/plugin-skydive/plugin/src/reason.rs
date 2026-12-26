//! Why the `skydive` kind's page is told a request failed: one closed set,
//! which the page's types name, so the page says every reason in words of its
//! own.

use jush_command_package_skydive_protocol::skydive::SkydiveErrorCode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Every reason the page's methods and its view's notices give: the package's
/// own codes, the view's notice, the conversation's device access's refusals
/// and the plugin call route's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlReason {
    // The package's own codes (`crates/plugin-skydive/command/src/error.rs`).
    InvalidInput,
    TaskNotFound,
    SurfaceGone,
    TaskFailed,
    IoError,
    Cancelled,
    /// The package's resident did not start on the device.
    SkydiveUnavailable,
    // The view's notice.
    PictureFailed,
    // The conversation's device access (`crates/backend-device-access/src/access.rs`).
    ConversationNotFound,
    ConversationArchived,
    ConversationBusy,
    DeviceStopped,
    DeviceOffline,
    DeviceNotFound,
    CloudUnavailable,
    CloudResetting,
    CloudCapacity,
    CloudCrashLoop,
    DeviceOperationFailed,
    // The plugin call route's own.
    UnknownPluginMethod,
    PluginDisabled,
}

serde_plain::derive_display_from_serialize!(ControlReason);
serde_plain::derive_fromstr_from_deserialize!(ControlReason);

impl From<SkydiveErrorCode> for ControlReason {
    fn from(code: SkydiveErrorCode) -> Self {
        match code {
            SkydiveErrorCode::InvalidInput => Self::InvalidInput,
            SkydiveErrorCode::TaskNotFound => Self::TaskNotFound,
            SkydiveErrorCode::SurfaceGone => Self::SurfaceGone,
            SkydiveErrorCode::TaskFailed => Self::TaskFailed,
            SkydiveErrorCode::IoError => Self::IoError,
            SkydiveErrorCode::Cancelled => Self::Cancelled,
        }
    }
}

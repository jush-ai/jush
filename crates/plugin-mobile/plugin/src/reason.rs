//! Why the `mobile` kind's page is told a request or a tab failed: one
//! closed set, which the page's types name, so the page says every reason
//! in words of its own.

use jush_command_package_mobile_protocol::mobile::MobileErrorCode;
use jush_web_api_protocol::error::ErrorCode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Every reason the page's methods and its view's
/// notices give: the package's own codes, the view's notices, the
/// conversation's device access's refusals and the plugin call route's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlReason {
    // The package's own codes (`crates/plugin-mobile/command/src/operations.rs`).
    InvalidInput,
    DeviceNotFound,
    AmbiguousDevice,
    DeviceBusy,
    StaleRef,
    Timeout,
    Unavailable,
    Recording,
    RecordingNotFound,
    TooManyRecordings,
    OutputExists,
    IoError,
    DriverError,
    DeviceLost,
    AdbMissing,
    PairingFailed,
    PhoneUnreachable,
    Cancelled,
    /// The package's resident did not start on the device.
    MobileUnavailable,
    // The view's notices.
    CaptureFailed,
    CaptureUnavailable,
    InputFailed,
    NoFocusedField,
    // The conversation's device access (`crates/backend-device-access/src/access.rs`).
    ConversationNotFound,
    ConversationArchived,
    ConversationBusy,
    DeviceStopped,
    DeviceOffline,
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

impl From<MobileErrorCode> for ControlReason {
    fn from(code: MobileErrorCode) -> Self {
        match code {
            MobileErrorCode::InvalidInput => Self::InvalidInput,
            MobileErrorCode::DeviceNotFound => Self::DeviceNotFound,
            MobileErrorCode::AmbiguousDevice => Self::AmbiguousDevice,
            MobileErrorCode::DeviceBusy => Self::DeviceBusy,
            MobileErrorCode::StaleRef => Self::StaleRef,
            MobileErrorCode::Timeout => Self::Timeout,
            MobileErrorCode::Unavailable => Self::Unavailable,
            MobileErrorCode::Recording => Self::Recording,
            MobileErrorCode::RecordingNotFound => Self::RecordingNotFound,
            MobileErrorCode::TooManyRecordings => Self::TooManyRecordings,
            MobileErrorCode::OutputExists => Self::OutputExists,
            MobileErrorCode::IoError => Self::IoError,
            MobileErrorCode::DriverError => Self::DriverError,
            MobileErrorCode::DeviceLost => Self::DeviceLost,
            MobileErrorCode::AdbMissing => Self::AdbMissing,
            MobileErrorCode::PairingFailed => Self::PairingFailed,
            MobileErrorCode::PhoneUnreachable => Self::PhoneUnreachable,
            MobileErrorCode::Cancelled => Self::Cancelled,
        }
    }
}

impl ControlReason {
    /// The device access's refusal `code` as a reason; none for one the page
    /// has no words of its own for, which it says by its HTTP status.
    pub fn of_device(code: ErrorCode) -> Option<Self> {
        Some(match code {
            ErrorCode::ConversationNotFound => Self::ConversationNotFound,
            ErrorCode::ConversationArchived => Self::ConversationArchived,
            ErrorCode::ConversationBusy => Self::ConversationBusy,
            ErrorCode::DeviceStopped => Self::DeviceStopped,
            ErrorCode::DeviceOffline => Self::DeviceOffline,
            ErrorCode::DeviceNotFound => Self::DeviceNotFound,
            ErrorCode::CloudUnavailable => Self::CloudUnavailable,
            ErrorCode::CloudResetting => Self::CloudResetting,
            ErrorCode::CloudCapacity => Self::CloudCapacity,
            ErrorCode::CloudCrashLoop => Self::CloudCrashLoop,
            ErrorCode::DeviceOperationFailed => Self::DeviceOperationFailed,
            _ => return None,
        })
    }
}

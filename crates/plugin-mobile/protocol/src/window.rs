//! The controls of an open simulator. In particular the user can save a
//! picture and start and stop a recording, but never name a destination
//! on the device or replace an existing file.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mobile::{
    AppearanceChoice, AppearanceInput, DeviceId, Key, KeyInput, MobileOperation, RecordAction,
    RecordInput, RecordTarget, RotateInput, Rotation, ScreenshotInput,
};
use crate::OperationError;

pub const ROTATE: &str = "mobile.window.rotate";
pub const APPEARANCE: &str = "mobile.window.appearance";
pub const PRESS: &str = "mobile.window.press";
pub const SCREENSHOT: &str = "mobile.window.screenshot";
pub const RECORD: &str = "mobile.window.record";
pub const OPERATIONS: &[&str] = &[ROTATE, APPEARANCE, PRESS, SCREENSHOT, RECORD];

/// `close { device }`, `screenshot { device }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnDevice {
    pub device: DeviceId,
}

/// Which way Rotate Left and Rotate Right turn the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    Left,
    Right,
}

/// `rotate { device, turn }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RotateDevice {
    pub device: DeviceId,
    pub turn: Turn,
}

/// `fold { device, to }`: a posture, or a hinge's angle in degrees.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FoldDevice {
    pub device: DeviceId,
    pub to: String,
}

/// A button the controls press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ControlButton {
    Home,
    Back,
    Lock,
    VolumeUp,
    VolumeDown,
}

impl From<ControlButton> for Key {
    fn from(button: ControlButton) -> Self {
        match button {
            ControlButton::Home => Key::Home,
            ControlButton::Back => Key::Back,
            ControlButton::Lock => Key::Lock,
            ControlButton::VolumeUp => Key::VolumeUp,
            ControlButton::VolumeDown => Key::VolumeDown,
        }
    }
}

/// `press { device, button }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PressButton {
    pub device: DeviceId,
    pub button: ControlButton,
}

/// What the window's Record button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlRecord {
    Start,
    Stop,
}

/// `record { device, action }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordDevice {
    pub device: DeviceId,
    pub action: ControlRecord,
}

/// What Screenshot answers: the file on the device the
/// page saves on the user's computer through the file route.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    pub path: String,
}

pub(super) fn parse(name: &str, args: Value) -> Result<MobileOperation, OperationError> {
    use MobileOperation as Op;
    let decode = |error| OperationError::Invalid(jush_shared_types::DecodeError::from(error));
    Ok(match name {
        ROTATE => {
            let RotateDevice { device, turn } = serde_json::from_value(args).map_err(decode)?;
            let orientation = match turn {
                Turn::Left => Rotation::Left,
                Turn::Right => Rotation::Right,
            };
            Op::Rotate(RotateInput { device, orientation })
        }
        APPEARANCE => {
            let OnDevice { device } = serde_json::from_value(args).map_err(decode)?;
            Op::Appearance(AppearanceInput { device, appearance: AppearanceChoice::Toggle })
        }
        PRESS => {
            let PressButton { device, button } = serde_json::from_value(args).map_err(decode)?;
            Op::Key(KeyInput { device, key: button.into() })
        }
        SCREENSHOT => {
            let OnDevice { device } = serde_json::from_value(args).map_err(decode)?;
            Op::Screenshot(ScreenshotInput { device, output: None, overwrite: None })
        }
        RECORD => {
            let RecordDevice { device, action } = serde_json::from_value(args).map_err(decode)?;
            Op::Record(RecordInput {
                target: RecordTarget::Device(device),
                action: match action {
                    ControlRecord::Start => RecordAction::Start,
                    ControlRecord::Stop => RecordAction::Stop,
                },
                duration: None,
                frames: None,
                whole: None,
                region: None,
                mp4: None,
                plain: None,
                output: None,
                overwrite: None,
                fast_waits: None,
                sheet: None,
                every: None,
                text: None,
                at: None,
            })
        }
        _ => return Err(OperationError::Unknown(name.to_owned())),
    })
}

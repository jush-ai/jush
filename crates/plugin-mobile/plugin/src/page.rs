//! The work's controls (`crates/plugin-mobile/plugin/src/lib.rs`): each control runs
//! the operation the agent's command of the same meaning runs, as a package
//! call for the conversation's user, and holds no simulator logic.
//!
//! The user opens a device from the taskbar's Open, which lists the device's
//! simulators with `list` and opens one with `open`; opening wakes a stopped
//! Cloud, as opening a browser tab does. Every other control operates what
//! runs without waking it.
//!
//! Settings › Simulators is the user's part of the page: its state and methods
//! are of the user, not of a conversation. Those of the phones name the user's
//! device whose adb knows them.

use jush_command_declarations::NativeOperation;
use jush_command_package_mobile_protocol::PACKAGE;
use jush_command_package_mobile_protocol::mobile::{
    AppearanceChoice, AppearanceInput, AppearanceResult, CloseInput, CloseResult, ConnectInput, ConnectedPhone,
    DeviceId, DeviceKind, DisconnectInput, DisconnectResult, FailureDocument, FoldInput, FoldResult, Key, KeyInput, KeyResult,
    ListInput, ListResult, MobileErrorCode,
    MobileOperation, OpenInput, OpenResult, PREFIX, PairInput, PairResult, RecordAction, RecordInput, RecordResult, RecordTarget,
    RotateInput, RotateResult,
    Rotation, ScanInput, ScanResult, ScreenshotInput, ScreenshotResult, Simulator,
};
use jush_plugin_interface::{CallKind, Method, Page, PluginError, PluginPort, PortFailure, PortRefusal, Scope, State};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::reason::ControlReason;
use crate::settings;
use crate::tabs::{KIND, added_id};

/// The operation `name` names, in the mobile package.
pub(crate) fn operation(name: &str) -> NativeOperation {
    NativeOperation {
        package: PACKAGE.into(),
        operation: format!("{PREFIX}{name}"),
    }
}

/// The user's settings of the simulators, as Settings › Simulators shows them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MobileSettings {
    /// Whether the agent's input goes in as a person gives it.
    pub human_input: bool,
}

/// `set_human_input { enabled }`: whether the agent's input goes in as a
/// person gives it, on each device opened from now on.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetHumanInput {
    pub enabled: bool,
}

/// `phones { on }`: the phones the adb of the user's device `on` knows.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PhonesOn {
    pub on: ids::DeviceId,
}

/// The phones of one of the user's devices.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Phones {
    pub phones: Vec<Simulator>,
}

/// `scan_phone { on, name, password }`: waits a while for the phone that read
/// the QR code the page made of the two.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanPhone {
    pub on: ids::DeviceId,
    pub name: String,
    pub password: String,
}

/// `pair_phone { on, address, code }`: pairs with the phone that shows the code.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairPhone {
    pub on: ids::DeviceId,
    pub address: String,
    pub code: String,
}

/// `connect_phone { on, address }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectPhone {
    pub on: ids::DeviceId,
    pub address: String,
}

/// `disconnect_phone { on, phone }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DisconnectPhone {
    pub on: ids::DeviceId,
    pub phone: String,
}

/// `close { device }`, `screenshot { device }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnDevice {
    pub device: String,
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
    pub device: String,
    pub turn: Turn,
}

/// `fold { device, to }`: a posture, or a hinge's angle in degrees.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FoldDevice {
    pub device: String,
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
    pub device: String,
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
    pub device: String,
    pub action: ControlRecord,
}

/// What `open` answers: the device and its tab, which the page selects once
/// it arrives.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    pub device: DeviceId,
    pub tab: String,
}

/// What Screenshot and a stopped Record answer: the file on the device the
/// page saves on the user's computer through the file route.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    pub path: String,
}

/// The page: its controls, each declared with the operations it calls,
/// and its tab kind.
pub(crate) fn page() -> Page {
    Page::new("@jush-agent/plugin-mobile")
        .tab_kind(KIND)
        .user_state(State::new::<MobileSettings>())
        .method(Method::new::<SetHumanInput, ()>("set_human_input", Scope::User))
        .method(Method::new::<PhonesOn, Phones>("phones", Scope::User).calls(operation("list")))
        .method(Method::new::<ScanPhone, ScanResult>("scan_phone", Scope::User).calls(operation("scan")))
        .method(Method::new::<PairPhone, PairResult>("pair_phone", Scope::User).calls(operation("pair")))
        .method(Method::new::<ConnectPhone, ConnectedPhone>("connect_phone", Scope::User).calls(operation("connect")))
        .method(
            Method::new::<DisconnectPhone, DisconnectResult>("disconnect_phone", Scope::User)
                .calls(operation("disconnect")),
        )
        .method(Method::new::<ListInput, ListResult>("list", Scope::Conversation).calls(operation("list")))
        .method(Method::new::<OpenInput, Opened>("open", Scope::Conversation).calls(operation("open")))
        .method(Method::new::<OnDevice, CloseResult>("close", Scope::Conversation).calls(operation("close")))
        .method(Method::new::<RotateDevice, RotateResult>("rotate", Scope::Conversation).calls(operation("rotate")))
        .method(Method::new::<FoldDevice, FoldResult>("fold", Scope::Conversation).calls(operation("fold")))
        .method(
            Method::new::<OnDevice, AppearanceResult>("toggleAppearance", Scope::Conversation)
                .calls(operation("appearance")),
        )
        .method(Method::new::<PressButton, KeyResult>("press", Scope::Conversation).calls(operation("key")))
        .method(Method::new::<OnDevice, Saved>("screenshot", Scope::Conversation).calls(operation("screenshot")))
        .method(Method::new::<RecordDevice, RecordResult>("record", Scope::Conversation).calls(operation("record")))
        .reasons::<ControlReason>()
}

/// The device's simulators, as a look that wakes nothing; none while the
/// conversation's Cloud is stopped, which says nothing of its simulators.
pub(crate) async fn list(port: &PluginPort) -> Result<Option<ListResult>, PluginError> {
    match run::<ListResult, _>(port, MobileOperation::List, ListInput {}, CallKind::Looks).await {
        Ok(listed) => Ok(Some(listed)),
        Err(failure) if stopped(&failure) => Ok(None),
        Err(failure) => Err(refused(failure)),
    }
}

/// Closes the simulator `device`; one the device no longer has, or a stopped
/// Cloud's, is closed already.
pub(crate) async fn close(port: &PluginPort, device: &str) -> Result<(), PluginError> {
    let Ok(device) = DeviceId::try_from(device.to_owned()) else {
        return Ok(());
    };
    let input = CloseInput { device };
    match run::<CloseResult, _>(port, MobileOperation::Close, input, CallKind::Operates).await {
        Ok(_) => Ok(()),
        Err(failure) if stopped(&failure) || code(&failure) == Some(MobileErrorCode::DeviceNotFound) => Ok(()),
        Err(failure) => Err(refused(failure)),
    }
}

/// The user's settings, as the page shows them.
pub(crate) async fn state(port: &PluginPort) -> Result<Value, PluginError> {
    to_value(MobileSettings {
        human_input: settings::read(port).await?.human_input,
    })
}

/// Answers the page call `method` of the user's with `params`.
pub(crate) async fn user_call(
    method: &str,
    params: Map<String, Value>,
    port: &PluginPort,
) -> Result<Value, PluginError> {
    match method {
        "set_human_input" => {
            let SetHumanInput { enabled } = decode(params)?;
            settings::write(port, |settings| settings.human_input = enabled).await?;
            port.changed(Scope::User).await?;
            Ok(Value::Null)
        }
        "phones" => {
            let PhonesOn { on } = decode(params)?;
            let listed: ListResult = run(&port.on(on), MobileOperation::List, ListInput {}, CallKind::Looks)
                .await
                .map_err(refused)?;
            to_value(Phones { phones: listed.devices.into_iter().filter(|each| each.kind == DeviceKind::Phone).collect() })
        }
        "scan_phone" => {
            let ScanPhone { on, name, password } = decode(params)?;
            to_value(operate::<ScanResult, _>(&port.on(on), MobileOperation::Scan, ScanInput { name, password }).await?)
        }
        "pair_phone" => {
            let PairPhone { on, address, code } = decode(params)?;
            to_value(operate::<PairResult, _>(&port.on(on), MobileOperation::Pair, PairInput { address, code }).await?)
        }
        "connect_phone" => {
            let ConnectPhone { on, address } = decode(params)?;
            to_value(operate::<ConnectedPhone, _>(&port.on(on), MobileOperation::Connect, ConnectInput { address }).await?)
        }
        "disconnect_phone" => {
            let DisconnectPhone { on, phone } = decode(params)?;
            to_value(
                operate::<DisconnectResult, _>(&port.on(on), MobileOperation::Disconnect, DisconnectInput { phone }).await?,
            )
        }
        method => Err(PluginError::failed(format!("the simulators have no method {method} of the user's"))),
    }
}

/// Answers the page call `method` with `params` for `conversation`.
pub(crate) async fn call(
    method: &str,
    params: Map<String, Value>,
    port: &PluginPort,
) -> Result<Value, PluginError> {
    match method {
        "list" => {
            let input: ListInput = decode(params)?;
            to_value(run::<ListResult, _>(port, MobileOperation::List, input, CallKind::Looks).await.map_err(refused)?)
        }
        // The plugin's sync adds the device's tab, on the package's word that
        // the conversation's devices changed, as it does for the agent's open.
        "open" => {
            let input: OpenInput = decode(params)?;
            let opened: OpenResult = run(port, MobileOperation::Open, input, CallKind::Starts).await.map_err(refused)?;
            let on = port.device().await?.ok_or(PortFailure::Refused(PortRefusal::NotRunning))?;
            let tab = added_id(&on, opened.device.as_str());
            to_value(Opened { device: opened.device, tab })
        }
        "close" => {
            let OnDevice { device } = decode(params)?;
            let input = CloseInput { device: device_id(device)? };
            to_value(operate::<CloseResult, _>(port, MobileOperation::Close, input).await?)
        }
        "rotate" => {
            let RotateDevice { device, turn } = decode(params)?;
            let orientation = match turn {
                Turn::Left => Rotation::Left,
                Turn::Right => Rotation::Right,
            };
            let input = RotateInput {
                device: device_id(device)?,
                orientation,
            };
            to_value(operate::<RotateResult, _>(port, MobileOperation::Rotate, input).await?)
        }
        "fold" => {
            let FoldDevice { device, to } = decode(params)?;
            let input = FoldInput { device: device_id(device)?, to };
            to_value(operate::<FoldResult, _>(port, MobileOperation::Fold, input).await?)
        }
        "toggleAppearance" => {
            let OnDevice { device } = decode(params)?;
            let input = AppearanceInput {
                device: device_id(device)?,
                appearance: AppearanceChoice::Toggle,
            };
            to_value(operate::<AppearanceResult, _>(port, MobileOperation::Appearance, input).await?)
        }
        "press" => {
            let PressButton { device, button } = decode(params)?;
            let input = KeyInput {
                device: device_id(device)?,
                key: button.into(),
            };
            to_value(operate::<KeyResult, _>(port, MobileOperation::Key, input).await?)
        }
        // Without --output, the user's call saves the picture or the MP4 in
        // the conversation's scratch directory and answers its path, which
        // the page saves on the user's computer (`crates/plugin-mobile/plugin/src/lib.rs`).
        "screenshot" => {
            let OnDevice { device } = decode(params)?;
            let input = ScreenshotInput {
                device: device_id(device)?,
                output: None,
                overwrite: None,
            };
            let shot = operate::<ScreenshotResult, _>(port, MobileOperation::Screenshot, input).await?;
            to_value(Saved { path: shot.path })
        }
        "record" => {
            let RecordDevice { device, action } = decode(params)?;
            let input = RecordInput {
                target: RecordTarget::Device(device_id(device)?),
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
            };
            to_value(operate::<RecordResult, _>(port, MobileOperation::Record, input).await?)
        }
        method => Err(PluginError::failed(format!("the simulators have no method {method}"))),
    }
}

/// Runs an operation the window's controls ask of an open device.
async fn operate<T: DeserializeOwned, I: Serialize>(
    port: &PluginPort,
    variant: fn(I) -> MobileOperation,
    input: I,
) -> Result<T, PluginError> {
    run(port, variant, input, CallKind::Operates).await.map_err(refused)
}

/// Runs the operation `variant` with `input` and decodes its answer.
async fn run<T: DeserializeOwned, I: Serialize>(
    port: &PluginPort,
    variant: fn(I) -> MobileOperation,
    input: I,
    kind: CallKind,
) -> Result<T, PortFailure> {
    let Ok(Value::Object(args)) = serde_json::to_value(&input) else {
        unreachable!("a mobile operation's input serializes to an object")
    };
    let name = variant(input).name();
    let result = port.package_call(operation(name), args, kind).await?;
    serde_json::from_value(result).map_err(|error| {
        PortFailure::Refused(PortRefusal::Operation {
            stderr: format!("the simulators answered what the plugin cannot read: {error}"),
        })
    })
}

/// The simulator a call names; one that is no handle is a simulator the device
/// does not have.
fn device_id(device: String) -> Result<DeviceId, PluginError> {
    DeviceId::try_from(device)
        .map_err(|_| refusal(ControlReason::DeviceNotFound, "No such device".to_owned()))
}

fn refusal(reason: ControlReason, message: String) -> PluginError {
    PluginError::refused(reason.to_string(), message)
}

fn stopped(failure: &PortFailure) -> bool {
    matches!(
        failure,
        PortFailure::Refused(PortRefusal::Device {
            code: ErrorCode::DeviceStopped,
            ..
        })
    )
}

/// The package's own failure code, when the operation failed with one.
fn code(failure: &PortFailure) -> Option<MobileErrorCode> {
    mobile_failure(failure).map(|document| document.error.code)
}

fn mobile_failure(failure: &PortFailure) -> Option<FailureDocument> {
    let PortFailure::Refused(PortRefusal::Operation { stderr }) = failure else {
        return None;
    };
    serde_json::from_str(stderr.trim()).ok()
}

/// A failed call as the page sees it: the package's refusal under its own
/// code; a package whose resident did not start as `mobile_unavailable`,
/// with the runner's words; or the device access's refusal, which passes on.
pub(crate) fn refused(failure: PortFailure) -> PluginError {
    if let Some(document) = mobile_failure(&failure) {
        return refusal(document.error.code.into(), document.error.message);
    }
    match failure {
        PortFailure::Refused(PortRefusal::Resident { message }) => {
            refusal(ControlReason::MobileUnavailable, message)
        }
        failure => failure.into(),
    }
}

fn decode<T: DeserializeOwned>(params: Map<String, Value>) -> Result<T, PluginError> {
    serde_json::from_value(Value::Object(params)).map_err(|error| PluginError::Usage {
        message: error.to_string(),
    })
}

fn to_value(value: impl Serialize) -> Result<Value, PluginError> {
    serde_json::to_value(value).map_err(PluginError::failed)
}

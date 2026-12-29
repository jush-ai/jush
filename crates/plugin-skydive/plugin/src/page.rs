//! A window's controls: each runs the operation the agent's command of the
//! same meaning runs, as a package call for the conversation's user.

use jush_command_declarations::NativeOperation;
use jush_command_package_skydive_protocol::PACKAGE;
use jush_command_package_skydive_protocol::skydive::{
    FailureDocument, PREFIX, SendInput, SkydiveOperation, StopInput, Task,
};
use jush_plugin_interface::{CallKind, Method, Page, PluginError, PluginPort, PortFailure, PortRefusal, Scope};
use jush_web_api_protocol::error::ErrorCode;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::reason::ControlReason;
use crate::tabs::KIND;

/// The operation `name` names, in the skydive package.
pub(crate) fn operation(name: &str) -> NativeOperation {
    NativeOperation { package: PACKAGE.into(), operation: format!("{PREFIX}{name}") }
}

/// The page: its controls, each declared with the operation it calls, and its
/// tab kind.
pub(crate) fn page() -> Page {
    Page::new("@jush-agent/plugin-skydive")
        .tab_kind(KIND)
        .method(Method::new::<SendInput, Task>("send", Scope::Conversation).calls(operation("send")))
        .method(Method::new::<StopInput, Task>("stop", Scope::Conversation).calls(operation("stop")))
        .reasons::<ControlReason>()
}

/// Answers the page call `method` with `params`.
pub(crate) async fn call(method: &str, params: Map<String, Value>, port: &PluginPort) -> Result<Value, PluginError> {
    let task: Task = match method {
        "send" => run(port, SkydiveOperation::Send, decode::<SendInput>(params)?, CallKind::Operates).await?,
        "stop" => run(port, SkydiveOperation::Stop, decode::<StopInput>(params)?, CallKind::Operates).await?,
        method => return Err(PluginError::failed(format!("Skydive's window has no method {method}"))),
    };
    serde_json::to_value(task).map_err(PluginError::failed)
}

/// Runs the operation `variant` with `input` and decodes its answer; a
/// failure is the page's.
pub(crate) async fn run<T: DeserializeOwned, I: Serialize>(
    port: &PluginPort,
    variant: fn(I) -> SkydiveOperation,
    input: I,
    kind: CallKind,
) -> Result<T, PluginError> {
    ask(port, variant, input, kind).await.map_err(refused)
}

/// [`run`] of an operation that reads `document` on its standard input.
pub(crate) async fn run_reading<T: DeserializeOwned, I: Serialize>(
    port: &PluginPort,
    variant: fn(I) -> SkydiveOperation,
    input: I,
    document: &impl Serialize,
) -> Result<T, PluginError> {
    let document = serde_json::to_string(document).map_err(PluginError::failed)?;
    asking(port, variant, input, document, CallKind::Operates).await.map_err(refused)
}

/// Runs the operation `variant` with `input` and decodes its answer.
pub(crate) async fn ask<T: DeserializeOwned, I: Serialize>(
    port: &PluginPort,
    variant: fn(I) -> SkydiveOperation,
    input: I,
    kind: CallKind,
) -> Result<T, PortFailure> {
    asking(port, variant, input, String::new(), kind).await
}

async fn asking<T: DeserializeOwned, I: Serialize>(
    port: &PluginPort,
    variant: fn(I) -> SkydiveOperation,
    input: I,
    read: String,
    kind: CallKind,
) -> Result<T, PortFailure> {
    let Ok(Value::Object(args)) = serde_json::to_value(&input) else {
        unreachable!("a skydive operation's input serializes to an object")
    };
    let name = variant(input).name();
    let result = port.package_call_reading(operation(name), args, read, kind).await?;
    serde_json::from_value(result).map_err(|error| {
        PortFailure::Refused(PortRefusal::Operation {
            stderr: format!("the skydive package answered what the plugin cannot read: {error}"),
        })
    })
}

pub(crate) fn stopped(failure: &PortFailure) -> bool {
    matches!(failure, PortFailure::Refused(PortRefusal::Device { code: ErrorCode::DeviceStopped, .. }))
}

/// A failed call as the page sees it: the package's refusal under its own
/// code; a package whose resident did not start as `skydive_unavailable`,
/// with the runner's words; or the device access's refusal, which passes on.
pub(crate) fn refused(failure: PortFailure) -> PluginError {
    let refusal = |reason: ControlReason, message: String| PluginError::refused(reason.to_string(), message);
    match failure {
        PortFailure::Refused(PortRefusal::Operation { stderr }) => {
            match serde_json::from_str::<FailureDocument>(stderr.trim()) {
                Ok(document) => refusal(document.error.code.into(), document.error.message),
                Err(_) => PortFailure::Refused(PortRefusal::Operation { stderr }).into(),
            }
        }
        PortFailure::Refused(PortRefusal::Resident { message }) => refusal(ControlReason::SkydiveUnavailable, message),
        failure => failure.into(),
    }
}

fn decode<T: DeserializeOwned>(params: Map<String, Value>) -> Result<T, PluginError> {
    serde_json::from_value(Value::Object(params)).map_err(|error| PluginError::Usage { message: error.to_string() })
}

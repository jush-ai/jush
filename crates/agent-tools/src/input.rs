//! The `shell` tool's input, declared once (`crates/agent-tools/src/lib.rs`): the
//! JSON Schema the model receives and the check a call runs come from the
//! same type.

use schemars::{JsonSchema, generate::SchemaSettings};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// What `background` tells the model.
const BACKGROUND: &str = "A command you do not wait for, such as a long build.";

/// What `service` tells the model.
const SERVICE: &str = "A command that runs until stopped, such as a development server.";

/// What `device` tells the model.
const DEVICE: &str = "Another device to run on, by its name; the conversation's own when left out.";

/// The field a node's tool lacks while the product names no device
/// (`DeviceResolver::names_devices`).
pub(super) const DEVICE_FIELD: &str = "device";

/// What a call's `description` asks of the model: the title the user sees,
/// which the model writes before the step runs.
pub(super) const DESCRIPTION: &str = "The step's title the user sees, such as \"Run the type checker\".";

// `description` comes first: a model writes a call's fields in the schema's
// order, so the title the page shows arrives before a long script.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ShellInput {
    #[schemars(length(min = 1), description = DESCRIPTION)]
    pub(super) description: NonEmpty,
    #[schemars(description = "The script.")]
    pub(super) script: String,
    // A string, not a nullable one, in the model's schema: leaving it out
    // is how a call runs on the conversation's device.
    #[serde(default)]
    #[schemars(with = "String", length(min = 1), description = DEVICE)]
    pub(super) device: Option<NonEmpty>,
    #[serde(default)]
    #[schemars(description = BACKGROUND)]
    pub(super) background: bool,
    #[serde(default)]
    #[schemars(description = SERVICE)]
    pub(super) service: bool,
}

/// How long a call holds for its command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hold {
    /// Until the command ends, or its window passes.
    UntilEnd,
    /// Not at all: the model asked to work beside it.
    Background,
    /// Until a service's output is quiet.
    Service,
}

impl ShellInput {
    /// How the call holds, from its two switches, which exclude each other.
    pub(super) fn hold(&self) -> Result<Hold, &'static str> {
        match (self.background, self.service) {
            (false, false) => Ok(Hold::UntilEnd),
            (true, false) => Ok(Hold::Background),
            (false, true) => Ok(Hold::Service),
            (true, true) => Err("shell input is invalid:\nbackground, service: they exclude each other, and a service already returns once its output is quiet"),
        }
    }
}

// Text a call must not leave empty: the title of a step. (A doc comment
// would become the field's description in the model's schema.)
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
#[schemars(inline)]
pub(super) struct NonEmpty(pub(super) String);

impl TryFrom<String> for NonEmpty {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, &'static str> {
        if text.is_empty() {
            return Err("must not be empty");
        }
        Ok(Self(text))
    }
}

/// The model-facing JSON Schema of `T`. A provider embeds it in its own
/// request, where a dialect declaration has no meaning and the Rust type's
/// name is no title, so neither is written.
pub(super) fn schema<T: JsonSchema>() -> Map<String, Value> {
    let schema = SchemaSettings::draft2020_12()
        .with(|settings| settings.meta_schema = None)
        .into_generator()
        .into_root_schema_for::<T>();
    let Value::Object(mut object) = schema.to_value() else {
        unreachable!("a struct's schema is an object")
    };
    object.remove("title");
    object
}

/// `schema`, without the property `field`.
pub(super) fn schema_without(mut schema: Map<String, Value>, field: &str) -> Map<String, Value> {
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.remove(field);
    }
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.retain(|each| each != field);
    }
    schema
}

/// Decodes and checks a call's input: every rule is in the type, so the one
/// decode is the whole check. The refusal names the tool and the offending
/// field, so the model can correct the call.
pub(super) fn parse<T: DeserializeOwned>(tool: &str, input: Value) -> Result<T, String> {
    serde_path_to_error::deserialize(input).map_err(|error| {
        let path = error.path().to_string();
        let inner = error.into_inner();
        match path.as_str() {
            "." => format!("{tool} input is invalid:\n{inner}"),
            _ => format!("{tool} input is invalid:\n{path}: {inner}"),
        }
    })
}

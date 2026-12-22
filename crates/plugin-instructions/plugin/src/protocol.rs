//! What the web app reads and sends of the instructions plugin.

use jush_shared_types::xml_escaped;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The plugin's user state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstructionsState {
    /// The user's personal instructions; empty when they have none.
    pub text: String,
}

/// `save`: `text` replaces the personal instructions; an empty or blank one
/// removes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveInstructions {
    pub text: String,
}

/// The facts of an instructions block, which the context card shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstructionsFacts {
    /// The parts of its text, in its order.
    pub entries: Vec<InstructionEntry>,
}

/// One part of an instructions block's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum InstructionEntry {
    /// The user's personal instructions.
    Personal,
    /// A project file, by its path on the device.
    File { path: String },
}

impl InstructionEntry {
    /// The entry's section of a block, holding `text`.
    pub(crate) fn section(&self, text: &str) -> String {
        match self {
            Self::Personal => format!("<personal_instructions>\n{text}\n</personal_instructions>"),
            Self::File { path } => {
                format!("<project_instructions path=\"{}\">\n{text}\n</project_instructions>", xml_escaped(path))
            }
        }
    }
}

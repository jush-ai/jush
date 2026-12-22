//! The subagents a plugin gives a conversation, in place of the profiles of
//! the user's settings or beside them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What the agents of a conversation can start, as a plugin that gives
/// subagents answers ([`crate::Request::Subagents`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SubagentOffer {
    /// The conversation has no subagents.
    Off,
    /// It would have those of `name`, which cannot be used now: a spawn
    /// fails with `reason`.
    Unavailable { name: String, reason: String },
    /// It has `profiles`.
    Profiles {
        /// What the lists and the errors call them.
        name: String,
        /// In the order the lists show them, each name once.
        profiles: Vec<OfferedProfile>,
        /// Whether the enabled profiles of the user's settings come after
        /// them, but for those whose name one of them has.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        with_settings: bool,
        /// What every subagent of the conversation reads before its
        /// profile's instructions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
}

/// One kind of subagent a plugin gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OfferedProfile {
    /// The `--profile` value of `jush agent spawn`.
    pub name: String,
    /// When an agent should use it, in one line.
    pub description: String,
    /// Added to its system prompt after the program's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Whether it may start subagents of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_spawn: bool,
    /// Whether it may use its vendor's hosted web search while its provider
    /// entry has it on.
    #[serde(default = "web_search_default", skip_serializing_if = "Clone::clone")]
    pub web_search: bool,
    /// None for its parent's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<OfferedModel>,
}

/// The model of an offered profile, which the core looks for in the user's
/// provider entries at each spawn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OfferedModel {
    pub id: String,
    /// The name or the id of the entry that serves it; none for the first
    /// entry that offers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// An effort the model lists, or `off`; none for its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// A service tier it offers; none for the vendor's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// The context window it uses: `full`, or a size such as `350K`; none
    /// for the user's limit on the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

fn web_search_default() -> bool {
    true
}

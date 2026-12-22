//! A small request beside a conversation: one question to the user's small
//! model, such as for the conversation's title.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `POST /conversations/:id/small-requests`, and a plugin's `ask_model`: one
/// request to the user's small model, without tools or history, whose answer
/// has at most 4,096 tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SmallAsk {
    /// What it is for, such as `title`, which the usage counts it under: 1 to
    /// 64 lowercase letters, digits and `_`, none of the names of the core's
    /// own requests (`turn`, `compaction`, `image`, `video`, `audio`).
    #[garde(custom(asked_purpose))]
    pub purpose: String,
    /// The whole system prompt.
    #[garde(custom(crate::not_blank))]
    pub instructions: String,
    /// The one message it reads.
    #[garde(custom(crate::not_blank))]
    pub input: String,
}

/// What the small model wrote to a [`SmallAsk`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SmallAnswer {
    pub text: String,
}

fn asked_purpose(purpose: &str, _: &()) -> garde::Result {
    let named = (1..=64).contains(&purpose.len())
        && purpose.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if !named {
        return Err(garde::Error::new("is not a purpose: 1 to 64 lowercase letters, digits and `_`"));
    }
    if ["turn", "compaction", "image", "video", "audio"].contains(&purpose) {
        return Err(garde::Error::new("is the name of the core's own requests"));
    }
    Ok(())
}

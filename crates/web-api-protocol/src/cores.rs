//! A program's process's own routes (`crates/core-api/src/process/mod.rs`):
//!
//! - `POST /cores` opens a core in a directory, `DELETE /cores/{id}` closes
//!   it.
//! - `PUT /addresses` declares where the program serves the calls from
//!   outside; `POST /sign-ins` hands on the calls it received there.
//! - `PUT /devices` declares that the program starts and stops devices, and
//!   how long Jush's files stay on them.

use jush_shared_types::MAX_SAFE_INTEGER;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

use crate::ids::UserId;
use crate::storage::StorageRules;

/// `PUT /plugins/{id}` with `{ "builtIn": true }` in place of a manifest:
/// adds the plugin `id` that the process's release builds in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddBuiltInPlugin {
    #[garde(custom(is_true))]
    pub built_in: bool,
}

fn is_true(value: &bool, (): &()) -> garde::Result {
    if *value { Ok(()) } else { Err(garde::Error::new("must be true")) }
}

/// `POST /cores`: the directory of the core to open, made when it is absent
/// or empty; a relative one is taken from the process's working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenCore {
    #[garde(length(min = 1))]
    pub dir: String,
}

/// The core opened: its id, under which its routes are at
/// `/cores/{id}/api`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenedCore {
    pub id: UserId,
}

/// `PUT /addresses`: where the program serves each kind of call from
/// outside, as URI templates (RFC 6570) whose `{name}`s Jush fills; an
/// address left out is one the program does not serve.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramAddresses {
    /// Where a plugin's sign-in sends the browser back to, with `{core}`,
    /// the core's id, and `{plugin}`, the plugin's, as the program needs
    /// them, such as `https://bot.example.com/sign-in/{core}/{plugin}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub sign_in_return: Option<String>,
}

/// `PUT /devices`: whether the program starts and stops the devices of its
/// cores, and how long Jush's files stay on them. The calls travel on the lane
/// `LaneTarget::Devices` that it opens in each core
/// (`crate::devices::DeviceCall`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramDevices {
    /// It starts a device that work needs and no runner serves.
    #[garde(skip)]
    pub start: bool,
    /// It stops a device that nobody used for this long, in milliseconds;
    /// absent for a program that stops none.
    #[serde(default, with = "unwrap_or_skip", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "u64")]
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub stop_after: Option<u64>,
    /// The rules for the files Jush keeps on the devices; the defaults when
    /// absent.
    #[serde(default, with = "unwrap_or_skip", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "StorageRules")]
    #[garde(dive)]
    pub storage: Option<StorageRules>,
}

/// `POST /sign-ins`: the return of a plugin's sign-in, which the vendor
/// sent the browser back to at the program's address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompleteSignIn {
    /// The core that started the sign-in.
    #[garde(skip)]
    pub core: String,
    #[garde(skip)]
    pub plugin: String,
    /// The query of the address, such as `code=…&state=…`.
    #[garde(skip)]
    pub query: String,
}

/// How a plugin's sign-in ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum SignInAnswer {
    /// The plugin holds the vendor's tokens.
    SignedIn { vendor: String },
    Refused { reason: SignInRefusal },
}

/// Why a sign-in did not end signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SignInRefusal {
    /// The core has no plugin of the id that signs in, or has it off.
    UnknownPlugin,
    /// No open core of the id started this sign-in, or it started it over
    /// 10 minutes ago, or the sign-in ended already.
    Expired,
    /// The vendor sent the browser back with an error, such as the user's
    /// refusal.
    Declined,
    /// The vendor issued no tokens for the code.
    VendorFailed,
}

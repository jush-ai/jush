//! The browser window can drive an existing tab. Its requests are narrower
//! than an agent's commands: no load policy, deadline, or show request.
//! Both paths use these operations; the package decodes them, not the runner.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::browser::{
    BackInput, BrowserOperation, ForwardInput, OpenInput, ReloadInput, StopInput, TabId,
};
use crate::OperationError;

pub const NAVIGATE: &str = "browser.window.navigate";
pub const HISTORY: &str = "browser.window.history";
pub const STOP: &str = "browser.window.stop";
pub const OPERATIONS: &[&str] = &[NAVIGATE, HISTORY, STOP];

/// `navigate { tab, url }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NavigateTab {
    pub tab: TabId,
    #[schemars(length(min = 1))]
    pub url: String,
}

/// Where `history` moves a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAction {
    Back,
    Forward,
    Reload,
}

/// `history { tab, action }`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabHistory {
    pub tab: TabId,
    pub action: HistoryAction,
}

/// `stop { tab }`: the user's Stop.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopTab {
    pub tab: TabId,
}

pub(super) fn parse(name: &str, args: Value) -> Result<BrowserOperation, OperationError> {
    use BrowserOperation as Op;
    let decode = |error| OperationError::Invalid(jush_shared_types::DecodeError::from(error));
    Ok(match name {
        NAVIGATE => {
            let NavigateTab { tab, url } = serde_json::from_value(args).map_err(decode)?;
            let input = OpenInput { tab, url, load: None, show: None, timeout: None };
            garde::Validate::validate(&input).map_err(jush_shared_types::DecodeError::from)?;
            Op::Open(input)
        }
        HISTORY => {
            let TabHistory { tab, action } = serde_json::from_value(args).map_err(decode)?;
            match action {
                HistoryAction::Back => Op::Back(BackInput { tab, load: None, timeout: None }),
                HistoryAction::Forward => Op::Forward(ForwardInput { tab, load: None, timeout: None }),
                HistoryAction::Reload => Op::Reload(ReloadInput { tab, load: None, timeout: None }),
            }
        }
        STOP => {
            let StopTab { tab } = serde_json::from_value(args).map_err(decode)?;
            Op::Stop(StopInput { tab, timeout: None })
        }
        _ => return Err(OperationError::Unknown(name.to_owned())),
    })
}

//! The port forwards that run in a program's core
//! (`crates/core/src/port_forwards.rs`), whose list the program keeps.

use axum::extract::State;
use axum::http::StatusCode;
use jush_web_api_protocol::port_forwards::{PortForwardPatch, PortForwards, refusal};

use crate::api::Api;
use crate::body::{JsonBody, Worded};
use crate::caller::Principal;
use crate::error::ApiError;

impl Worded for PortForwardPatch {
    fn refusal(report: &garde::Report) -> String {
        refusal(report)
    }
}

/// `PUT /port-forwards`: the forwards that run from now on.
pub(crate) async fn set(
    State(state): State<Api>,
    Principal(user): Principal,
    JsonBody(PortForwards { forwards }): JsonBody<PortForwards>,
) -> Result<StatusCode, ApiError> {
    state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.set_port_forwards(forwards).await })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

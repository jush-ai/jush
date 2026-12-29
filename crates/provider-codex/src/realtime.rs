//! Codex's realtime role: the sessions of Skydive, the model that operates a
//! screen, opened with the account's sign-in as Codex's own app opens them.
//!
//! The service has no public interface: Jush reads of an answer only what a
//! session needs.

use std::time::Duration;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use jush_provider_common::{
    ErrorCode, ProviderHttp, json_body,
    media::{MediaAnswer, MediaCall, MediaCredential, MediaFailure, MediaQuota},
    realtime::{RealtimeMaker, RealtimeOffer, RealtimeStarted},
};
use jush_shared_types::{Metered, RealtimeKind, VendorTrace};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CodexProvider, LABEL, failure::{read_codex_failure, with_usage_limit}, request::account_headers};

/// How long the service may take to answer an offer; it answers within a
/// second or two, and whoever offered waits.
const OFFER_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Serialize)]
struct Body<'a> {
    session: &'a Value,
    transport: Transport<'a>,
}

#[derive(Serialize)]
struct Transport<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    /// The id of the data channel both sides open without announcing it.
    dcid: u16,
    sdp: &'a str,
}

#[derive(Deserialize)]
struct Answer {
    session: AnsweredSession,
    transport: AnsweredTransport,
}

#[derive(Deserialize)]
struct AnsweredSession {
    id: String,
}

#[derive(Deserialize)]
struct AnsweredTransport {
    sdp: String,
}

impl RealtimeMaker for CodexProvider {
    fn name(&self) -> &str {
        "ChatGPT"
    }

    fn opens(&self, kind: RealtimeKind) -> bool {
        match kind {
            RealtimeKind::Skydive => true,
        }
    }

    fn start<'a>(&'a self, http: &'a ProviderHttp, offer: &'a RealtimeOffer) -> BoxFuture<'a, MediaAnswer<RealtimeStarted>> {
        Box::pin(async move {
            let shared = &self.shared;
            let url = match offer.kind {
                RealtimeKind::Skydive => &shared.skydive_url,
            };
            let call = MediaCall {
                label: LABEL,
                credential: MediaCredential::Account { family: crate::auth::FAMILY },
                reader: read_codex_failure,
                used_up: with_usage_limit,
                clock: &*shared.clock,
                quota: Some(MediaQuota { quota: &shared.quota, metered: Metered::Account }),
            };
            let body = Body {
                session: &offer.session,
                transport: Transport { kind: "webrtc", dcid: 0, sdp: &offer.sdp },
            };
            call.post_json_within(http, url, Bytes::from(json_body(&body)), OFFER_TIMEOUT, |refused| async move {
                let credentials = shared.auth.credentials(http, refused.as_ref()).await?;
                let headers = account_headers(&credentials, &shared.user_agent);
                Ok((headers, Some(credentials.access_token)))
            })
            .await
            .and_then(|body| read_answer(&body))
        })
    }
}

fn read_answer(body: &[u8]) -> Result<RealtimeStarted, MediaFailure> {
    // The error names the field alone: the answer holds the session's
    // secrets.
    let answer: Answer = serde_json::from_slice(body).map_err(|error| MediaFailure::Unanswered {
        cause: format!("its answer could not be read: {error}"),
        code: Some(ErrorCode::Overloaded),
        trace: VendorTrace::default(),
    })?;
    Ok(RealtimeStarted { id: answer.session.id, sdp: answer.transport.sdp })
}

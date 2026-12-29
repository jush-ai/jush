//! The models OpenAI lists for a key: `GET …/models` with the key as a
//! bearer token ([List models](https://platform.openai.com/docs/api-reference/models/list)).

use jush_provider_common::{ProviderHttp, endpoint_url, refusal_words};
use jush_shared_types::{DEFAULT_PERSISTENT_BUDGET_SECONDS, PERSISTENT_EFFORT};
use tokio::sync::OnceCell;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::Deserialize;

/// A base URL can already name the Responses endpoint. Keep the base's
/// path prefix and query, including any API version.
pub(crate) fn url(base: &Url) -> Url {
    let mut root = base.clone();
    if let Some(path) = base.path().trim_end_matches('/').strip_suffix("/responses") {
        root.set_path(path);
    }
    endpoint_url(&root, "/models")
}

#[derive(Default)]
pub(crate) struct Gateway {
    /// Only the ids that require the Codex encoding, not the vendor's
    /// catalog or its instructions. Concurrent first calls share one read.
    codex: OnceCell<Vec<String>>,
}

impl Gateway {
    pub(crate) async fn codex_persistent(
        &self,
        http: &ProviderHttp,
        endpoint: &Url,
        authorization: Option<&HeaderValue>,
        conversation: Option<&str>,
        model: &str,
    ) -> bool {
        let ids = self.codex.get_or_try_init(|| async {
            // An optional capability check must not send the key to another
            // origin or hold inference longer than a socket handshake.
            let read = codex_models(http, endpoint, authorization, conversation);
            tokio::time::timeout(crate::socket::CONNECT_TIMEOUT, read).await.ok().flatten().ok_or(())
        });
        ids.await.is_ok_and(|ids| ids.iter().any(|id| id == model))
    }
}

/// No declaration means the public wire. Don't remember a transport or
/// service failure as a fact about the endpoint.
async fn codex_models(
    http: &ProviderHttp,
    endpoint: &Url,
    authorization: Option<&HeaderValue>,
    conversation: Option<&str>,
) -> Option<Vec<String>> {
    let http = http.without_redirects().ok()?;
    let mut get = http.get(url(endpoint)).for_conversation(conversation);
    if let Some(key) = authorization {
        get = get.header(AUTHORIZATION, key.clone());
    }
    let response = get.send().await.ok()?;
    let status = response.status();
    if status.is_server_error() || status == http::StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    if !status.is_success() {
        return Some(Vec::new());
    }
    let body = response.bytes().await.ok()?;
    let listing: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let ids = listing["models"].as_array().into_iter().flatten().filter_map(|model| {
        let levels = model["supported_reasoning_levels"].as_array()?;
        let budget = &model["model_messages"]["persistent_turn_budget"]["budget_seconds"];
        if budget == DEFAULT_PERSISTENT_BUDGET_SECONDS
            && levels.iter().any(|level| level["effort"] == PERSISTENT_EFFORT)
        {
            Some(model["slug"].as_str()?.to_owned())
        } else {
            None
        }
    });
    Some(ids.collect())
}

#[derive(Deserialize)]
struct Listing {
    data: Vec<Listed>,
}

#[derive(Deserialize)]
struct Listed {
    id: String,
}

/// The ids of every model `url` lists for the key in `authorization`.
pub(crate) async fn list(http: &ProviderHttp, url: &Url, authorization: Option<&HeaderValue>) -> Result<Vec<String>, String> {
    let failed = |cause: String| format!("OpenAI's model list could not be read: {cause}");
    let mut send = http.get(url.clone());
    if let Some(authorization) = authorization {
        send = send.header(AUTHORIZATION, authorization.clone());
    }
    let response = send.send().await.map_err(|error| failed(error.without_url().to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(failed(refusal_words(response, "OpenAI").await));
    }
    let body = response.bytes().await.map_err(|error| failed(error.without_url().to_string()))?;
    let listing: Listing = serde_json::from_slice(&body).map_err(|error| failed(error.to_string()))?;
    Ok(listing.data.into_iter().map(|model| model.id).collect())
}

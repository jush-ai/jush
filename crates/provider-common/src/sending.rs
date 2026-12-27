//! One HTTP request to a vendor's inference API: its body built, sent, and
//! sent again where the vendor refused the form it came in.

use std::cell::Cell;
use std::sync::Arc;

use bytes::Bytes;
use jush_shared_types::Clock;

use crate::{
    InferenceRequest, PromptCache, ProviderFailure, ProviderHttp, RequestBuilder, encode_body,
    files::{Files, Named},
    http_failure, read_http_failure,
};

/// How a provider sends a request.
pub struct Sending<'a> {
    /// How failure messages name the vendor.
    pub label: &'static str,
    pub http: &'a ProviderHttp,
    pub clock: &'a dyn Clock,
    /// The entry's files; without them, every medium goes as bytes.
    pub files: Option<&'a Arc<Files>>,
    /// The bytes of the bodies sent, a refused one included.
    pub sent: &'a Cell<u64>,
}

impl Sending<'_> {
    /// Sends `request` as the body `encode` writes of it, in the HTTP request
    /// `post` makes of that. It answers with the vendor's response, whose
    /// status is a success, or with the failure.
    ///
    /// `encode` writes the names [`Named`] has for media. It runs again once
    /// the vendor holds media an earlier request carried, and without any name
    /// when the vendor refused a request that had one.
    pub async fn send(
        &self,
        request: Arc<InferenceRequest>,
        encode: impl Fn(&InferenceRequest, &Named) -> Bytes + Send + Sync + 'static,
        post: impl Fn(Bytes) -> RequestBuilder,
    ) -> Result<reqwest::Response, ProviderFailure> {
        let answered = match request.prompt_cache {
            PromptCache::Session { answered_items, .. } => Some(answered_items),
            PromptCache::Off => None,
        };
        let encode = Arc::new(encode);
        let mut refused: Option<Named> = None;
        loop {
            let files = self.files.filter(|_| refused.is_none());
            let (request, encode, naming) = (request.clone(), encode.clone(), files.cloned());
            // A body with media is megabytes of base64, built off the shard.
            let encoded = encode_body(self.label, move || {
                let old = request.items.get(..answered.unwrap_or(0)).unwrap_or(&request.items);
                let named = Named::new(naming, old);
                (encode(&request, &named), named)
            });
            let (body, named) = encoded.await?;
            if let Some(files) = files
                && files.hold(named.late(), self.http).await
            {
                continue;
            }
            self.sent.set(self.sent.get() + body.len() as u64);
            let response = post(body)
                .send()
                .await
                .map_err(|error| ProviderFailure::transport(self.label, error))?;
            if response.status().is_success() {
                // No later request extends one of no session's.
                if answered.is_some() {
                    named.answered(self.http);
                }
                if let Some(refused) = refused {
                    refused.refused();
                }
                return Ok(response);
            }
            if !named.may_be_why(response.status()) {
                return Err(http_failure(response, self.label, read_http_failure, self.clock).await);
            }
            refused = Some(named);
        }
    }
}

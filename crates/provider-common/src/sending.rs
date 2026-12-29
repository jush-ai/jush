//! One HTTP request to a vendor's inference API: its body built, sent, and
//! sent again where the vendor refused the form it came in.

use std::cell::Cell;
use std::sync::Arc;

use bytes::Bytes;
use http::{StatusCode, header::CONTENT_ENCODING};
use jush_shared_types::Clock;

use crate::{
    InferenceRequest, PromptCache, ProviderFailure, ProviderHttp, RequestBuilder, encode_body,
    files::{Files, Named},
    form::{BodyForm, coded},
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
    pub form: &'a BodyForm,
    /// The bytes of the bodies sent, a refused one included.
    pub sent: &'a Cell<u64>,
}

impl Sending<'_> {
    /// Sends `request` as the body `encode` writes of it, in the HTTP request
    /// `post` makes of that. It answers with the vendor's response, whose
    /// status is a success, or with the failure.
    ///
    /// `encode` returns the body and what `post` needs to set its headers,
    /// such as a feature the encoded request uses. It names media with
    /// [`Named`] and runs again once
    /// the vendor holds media an earlier request carried.
    ///
    /// A refused request goes again without what may have been the reason: first
    /// without the names of files, then without its coding. One thing at a time,
    /// so the answer tells which it was.
    pub async fn send<Headers: Send + 'static>(
        &self,
        request: Arc<InferenceRequest>,
        encode: impl Fn(&InferenceRequest, &Named) -> (Bytes, Headers) + Send + Sync + 'static,
        post: impl Fn(Bytes, Headers) -> RequestBuilder,
    ) -> Result<reqwest::Response, ProviderFailure> {
        let answered = match request.prompt_cache {
            PromptCache::Session { answered_items, .. } => Some(answered_items),
            PromptCache::Off => None,
        };
        let encode = Arc::new(encode);
        let (mut names, mut codes) = (self.files, true);
        let mut doubted: Option<Doubt> = None;
        loop {
            let (request, encode, naming) = (request.clone(), encode.clone(), names.cloned());
            // A body with media is megabytes of base64, built off the shard.
            let encoded = encode_body(self.label, move || {
                let old = request.items.get(..answered.unwrap_or(0)).unwrap_or(&request.items);
                let named = Named::new(naming, old);
                (encode(&request, &named), named)
            });
            let ((body, headers), named) = encoded.await?;
            if let Some(files) = names
                && files.hold(named.late(), self.http).await
            {
                continue;
            }
            let (body, coding) = coded(self.label, body, self.form.coding().filter(|_| codes)).await?;
            self.sent.set(self.sent.get() + body.len() as u64);
            let mut post = post(body, headers);
            if let Some(coding) = coding {
                post = post.header(CONTENT_ENCODING, coding.header());
            }
            let response = post
                .send()
                .await
                .map_err(|error| ProviderFailure::transport(self.label, error))?;
            let status = response.status();
            if status.is_success() {
                // No later request extends one of no session's.
                if answered.is_some() {
                    named.answered(self.http);
                }
                if coding.is_some() {
                    self.form.read();
                }
                match doubted {
                    Some(Doubt::Files(named)) => named.refused(),
                    Some(Doubt::Coding(status)) => self.form.refused(status),
                    None => {}
                }
                return Ok(response);
            }
            doubted = Some(if named.may_be_why(status) {
                names = None;
                Doubt::Files(named)
            } else if coding.is_some() && self.form.may_be_why(status) {
                codes = false;
                Doubt::Coding(status)
            } else {
                return Err(http_failure(response, self.label, read_http_failure, self.clock).await);
            });
        }
    }
}

/// What a refused request goes again without.
enum Doubt {
    Files(Named),
    /// The coding, refused with this status.
    Coding(StatusCode),
}

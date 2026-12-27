//! Uploads to the Files APIs whose files a conversation's requests name: xAI's
//! ([Files](https://docs.x.ai/docs/guides/files)) and Volcengine Ark's ([Files
//! API](https://www.volcengine.com/docs/82379/1885708)), both shaped as
//! OpenAI's. OpenAI's own requests carry only what is new, and need none.

use std::time::Duration;

use bytes::Bytes;
use jush_provider_common::{
    FormBody, MediaBytes, ProviderHttp, RequestBuilder,
    files::{Upload, UploadedFile, answer},
};
use futures_util::future::BoxFuture;
use reqwest::{Url, header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue}};
use serde::Deserialize;

/// How often a file Ark still processes is read again.
const PROCESSING_READ_EVERY: Duration = Duration::from_millis(500);

/// Whose files they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vendor {
    Xai,
    Ark,
}

impl Vendor {
    /// The vendor whose own endpoint `base` is, if it is one of these.
    fn at(base: &Url) -> Option<Self> {
        match base.host_str()? {
            "api.x.ai" => Some(Self::Xai),
            // Its coding plan, at another path of the host, has no Files API.
            "ark.cn-beijing.volces.com" if base.path().starts_with("/api/v3") => Some(Self::Ark),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Xai => "xAI",
            Self::Ark => "Volcengine Ark",
        }
    }

    /// How long a request may name a file: at xAI the day after which it
    /// deletes one, as each upload asks. Ark keeps one for seven days, but
    /// refuses one that ends before the response it is for would, three days on.
    fn lives(self) -> Duration {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        match self {
            Self::Xai => DAY,
            Self::Ark => 4 * DAY,
        }
    }

    /// The purpose an upload names, as each vendor takes it.
    fn purpose(self) -> &'static str {
        match self {
            Self::Xai => "assistants",
            Self::Ark => "user_data",
        }
    }
}

/// The Files API of an entry's vendor, with the entry's key.
pub(crate) struct FilesApi {
    vendor: Vendor,
    base: Url,
    authorization: HeaderValue,
}

#[derive(Deserialize)]
struct File {
    id: String,
    /// Ark's: `processing` until a request may name the file.
    #[serde(default)]
    status: Option<String>,
}

impl FilesApi {
    /// The Files API at `base`; none for an endpoint that has none a request
    /// may name files of.
    pub(crate) fn at(base: &Url, authorization: HeaderValue) -> Option<Self> {
        Some(Self {
            vendor: Vendor::at(base)?,
            base: base.clone(),
            authorization,
        })
    }

    async fn read(&self, request: RequestBuilder) -> Result<File, String> {
        answer(request.header(AUTHORIZATION, self.authorization.clone()), self.vendor.label()).await
    }

    fn body(&self, medium: &MediaBytes) -> (String, Bytes) {
        let mut form = FormBody::new().text("purpose", self.vendor.purpose());
        if self.vendor == Vendor::Xai {
            form = form.text("expires_after", &self.vendor.lives().as_secs().to_string());
        }
        // Ark reads the type from the name's extension as well.
        let extension = medium.media_type.rsplit('/').next().unwrap_or_default();
        form.file("file", &format!("medium.{extension}"), &medium.media_type, &medium.data).finish()
    }
}

impl Upload for FilesApi {
    fn takes(&self, media_type: &str) -> bool {
        media_type.starts_with("image/")
    }

    fn upload<'a>(&'a self, http: &'a ProviderHttp, medium: &'a MediaBytes) -> BoxFuture<'a, Result<UploadedFile, String>> {
        Box::pin(async move {
            let (content_type, body) = self.body(medium);
            let url = jush_provider_common::endpoint_url(&self.base, "/files");
            let mut file = self.read(http.post(url).header(CONTENT_TYPE, content_type).body(body)).await?;
            while file.status.as_deref() == Some("processing") {
                tokio::time::sleep(PROCESSING_READ_EVERY).await;
                let url = jush_provider_common::endpoint_url(&self.base, &format!("/files/{}", file.id));
                file = self.read(http.get(url)).await?;
            }
            match file.status.as_deref() {
                Some("failed" | "error") => Err("the vendor could not process it".to_owned()),
                _ => Ok(UploadedFile { id: file.id, lives: self.vendor.lives() }),
            }
        })
    }
}

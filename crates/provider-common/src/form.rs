//! What an entry's endpoint is known to take of a request's body besides plain
//! JSON with PNG and JPEG pictures: compressed JSON, and WebP pictures.
//!
//! Only the vendors' own endpoints are known, and [`BodyForm::at`] is their
//! table. A gateway that reads no compressed body, or a self-hosted server that
//! reads no WebP, refuses it in words of its own, which look like any other
//! refusal. So any other endpoint gets plain JSON, and its pictures stay as
//! they came ([`RequestLimits::webp`](crate::RequestLimits::webp)).
//!
//! A vendor may stop reading a coding. While its endpoint has read none yet, a
//! refusal may be for the coding, and the request goes again plain
//! (`crates/provider-common/src/sending.rs`). When that passes, the entry's
//! requests go plain for as long as its provider lives.

use std::io::Write as _;
use std::sync::{Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use http::{HeaderValue, StatusCode};
use reqwest::Url;

use crate::{ProviderFailure, encode_body};

/// A body that shrinks more than this many times goes plain: OpenAI refuses
/// one of more than 100 times, and Codex's service was seen to refuse some
/// below that.
const MOST_SHRUNK: usize = 50;

/// A content coding of a request's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    Gzip,
    Zstd,
}

impl Coding {
    /// The value of the `content-encoding` header.
    pub fn header(self) -> HeaderValue {
        HeaderValue::from_static(match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
        })
    }

    /// `body` in this coding; none when it is to go plain.
    fn code(self, body: &[u8]) -> Option<Bytes> {
        // A higher level of either takes several times as long, for a
        // hundredth less.
        let coded = match self {
            Self::Gzip => {
                let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(3));
                encoder.write_all(body).ok()?;
                encoder.finish().ok()?
            }
            Self::Zstd => zstd::bulk::compress(body, 3).ok()?,
        };
        (coded.len() < body.len() && coded.len() * MOST_SHRUNK >= body.len()).then(|| coded.into())
    }
}

/// `body` as it goes out: in `coding`, and which that is, or plain.
pub async fn coded(label: &str, body: Bytes, coding: Option<Coding>) -> Result<(Bytes, Option<Coding>), ProviderFailure> {
    let Some(coding) = coding else {
        return Ok((body, None));
    };
    encode_body(label, move || match coding.code(&body) {
        Some(coded) => (coded, Some(coding)),
        None => (body, None),
    })
    .await
}

/// What an entry's endpoint takes, shared by the entry's sessions.
#[derive(Debug)]
pub struct BodyForm {
    coding: Option<Coding>,
    webp: bool,
    reads: Mutex<Reads>,
}

/// Whether the endpoint reads its coding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reads {
    /// It has not shown it yet.
    Unknown,
    Yes,
    No,
}

impl BodyForm {
    /// For requests to `url`.
    pub fn at(url: &Url) -> Self {
        let (coding, webp) = match url.host_str() {
            // Its Chat Completions API reads no coding.
            Some("api.openai.com") if !url.path().ends_with("/responses") => (None, true),
            Some("api.openai.com" | "chatgpt.com" | "api.x.ai") => (Some(Coding::Zstd), true),
            Some("api.anthropic.com" | "generativelanguage.googleapis.com") => (Some(Coding::Gzip), true),
            Some("ark.cn-beijing.volces.com") => (None, true),
            _ => (None, false),
        };
        Self {
            coding,
            webp,
            reads: Mutex::new(Reads::Unknown),
        }
    }

    /// Whether the endpoint is known to read a WebP picture.
    pub fn webp(&self) -> bool {
        self.webp
    }

    /// The coding the next request goes in.
    pub fn coding(&self) -> Option<Coding> {
        self.coding.filter(|_| *self.reads() != Reads::No)
    }

    /// The endpoint answered a request in its coding.
    pub fn read(&self) {
        let mut reads = self.reads();
        if *reads == Reads::Unknown {
            *reads = Reads::Yes;
        }
    }

    /// Whether its coding may be why the endpoint refused a request with
    /// `status`.
    pub fn may_be_why(&self, status: StatusCode) -> bool {
        status == StatusCode::UNSUPPORTED_MEDIA_TYPE
            || (status == StatusCode::BAD_REQUEST && *self.reads() == Reads::Unknown)
    }

    /// The endpoint answered, plain, the request it had refused in its coding
    /// with `status`.
    pub fn refused(&self, status: StatusCode) {
        // Another session's may have been read since: then it was no matter of
        // the coding, unless the status says that it was.
        if !self.may_be_why(status) {
            return;
        }
        *self.reads() = Reads::No;
        tracing::info!(
            event = "body_form.refused",
            coding = ?self.coding,
            status = status.as_u16(),
            "an endpoint refused a compressed body and took it plain: the entry's requests go plain"
        );
    }

    fn reads(&self) -> MutexGuard<'_, Reads> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

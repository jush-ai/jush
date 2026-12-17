//! Files the backend offers a device's runner for download
//! (`crates/shared-artifacts/src/download.rs`): an attachment `jush attachment download` writes on
//! a device is one.
//!
//! Unlike a pipe's bytes, an offer's stay whole while its call lasts, so the runner's download
//! resumes from any byte after a break or a stall. The offer goes when the call that made it ends.

use std::{cell::RefCell, collections::HashMap, future::Future, pin::Pin, rc::Rc, sync::Arc};

use bytes::Bytes;
use futures_util::stream::BoxStream;
use jush_runner_protocol::wire::FileOffer;

/// A byte stream opened at any offset for a resumable runner download, so large
/// attachments stream from object storage without sitting in memory.
pub trait OfferStream: Send + Sync {
    fn open(
        &self,
        from: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BoxStream<'static, Result<Bytes, String>>>, String>> + Send>>;
}

/// The payload backing an offer: held in memory for small writes, or opened as
/// a resumable byte stream for attachments of any size.
#[derive(Clone)]
pub enum OfferBody {
    Bytes(Bytes),
    Stream {
        size: u64,
        stream: Arc<dyn OfferStream>,
    },
}

/// The offers of one user's devices, by id.
#[derive(Clone, Default)]
pub struct FileOffers(Rc<RefCell<HashMap<String, Offered>>>);

struct Offered {
    device: String,
    body: OfferBody,
}

/// An offer, withdrawn when dropped.
pub struct Offer {
    id: String,
    offers: FileOffers,
    wire: FileOffer,
}

impl FileOffers {
    /// Offers `bytes`, whose SHA-256 is `sha256`, to `device`'s runner.
    pub fn offer(&self, device: &str, bytes: Bytes, sha256: String) -> Offer {
        let size = bytes.len() as u64;
        self.insert(device, size, sha256, OfferBody::Bytes(bytes))
    }

    /// Offers a streamed payload of `size` bytes, whose SHA-256 is `sha256`,
    /// to `device`'s runner.
    pub fn offer_stream(
        &self,
        device: &str,
        size: u64,
        stream: Arc<dyn OfferStream>,
        sha256: String,
    ) -> Offer {
        self.insert(device, size, sha256, OfferBody::Stream { size, stream })
    }

    fn insert(&self, device: &str, size: u64, sha256: String, body: OfferBody) -> Offer {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let wire = FileOffer {
            url: format!("/api/offers/{id}"),
            size,
            sha256,
        };
        self.0.borrow_mut().insert(
            id.clone(),
            Offered {
                device: device.into(),
                body,
            },
        );
        Offer {
            id,
            offers: self.clone(),
            wire,
        }
    }

    /// The body of offer `id` for `device`'s `GET`: none for an offer
    /// withdrawn, unknown, or made to another device.
    pub fn body(&self, id: &str, device: &str) -> Option<OfferBody> {
        let offers = self.0.borrow();
        offers
            .get(id)
            .filter(|offered| offered.device == device)
            .map(|offered| offered.body.clone())
    }
}

impl Offer {
    /// What the runner's message names.
    pub fn wire(&self) -> FileOffer {
        self.wire.clone()
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.offers.0.borrow_mut().remove(&self.id);
    }
}

/// The answer to a runner's `GET` of an offer's `bytes` from byte `from` on:
/// the whole for 0, the rest as 206 for a download that resumes, and 416
/// with the size for a byte past the end, as the downloader expects
/// (`crates/shared-artifacts/src/download.rs`).
#[cfg(feature = "edge")]
pub async fn offer_response(body: OfferBody, from: u64) -> axum::response::Response {
    use axum::body::Body;
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse as _;
    use futures_util::TryStreamExt as _;

    let octets = (header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    let fresh = (header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    match body {
        OfferBody::Bytes(bytes) => {
            let size = bytes.len() as u64;
            if from == 0 {
                return ([octets, fresh], bytes).into_response();
            }
            if from >= size {
                return (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{size}"))],
                )
                    .into_response();
            }
            let rest = bytes.slice(from as usize..);
            let range = HeaderValue::from_str(&format!("bytes {from}-{}/{size}", size - 1))
                .expect("digits are a header value");
            (StatusCode::PARTIAL_CONTENT, [octets, fresh, (header::CONTENT_RANGE, range)], rest)
                .into_response()
        }
        OfferBody::Stream { size, stream } => {
            if from > 0 && from >= size {
                return (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{size}"))],
                )
                    .into_response();
            }
            let opened = match stream.open(from).await {
                Ok(Some(stream)) => stream,
                Ok(None) => return (StatusCode::NOT_FOUND, "offer source is missing").into_response(),
                Err(error) => {
                    tracing::warn!(event = "offer.stream_failed", error, "opening offer stream failed");
                    return (StatusCode::INTERNAL_SERVER_ERROR, "offer read failed").into_response();
                }
            };
            let body = Body::from_stream(opened.map_err(std::io::Error::other));
            let length = HeaderValue::from(size.saturating_sub(from));
            if from == 0 {
                return ([octets, fresh, (header::CONTENT_LENGTH, length)], body).into_response();
            }
            let range = HeaderValue::from_str(&format!("bytes {from}-{}/{size}", size - 1))
                .expect("digits are a header value");
            (
                StatusCode::PARTIAL_CONTENT,
                [
                    octets,
                    fresh,
                    (header::CONTENT_LENGTH, length),
                    (header::CONTENT_RANGE, range),
                ],
                body,
            )
                .into_response()
        }
    }
}

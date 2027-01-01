//! The bytes of file transfers (`crates/backend-device-access/src/access.rs`).
//!
//! The edge moves them while the user's shard holds the transfer's admission
//! through its lease.
//!
//! - A download's body is read as the user's browser takes it. It is cut short,
//!   never ended, when the device's read fails or the shard ends the transfer.
//!   A connection on which nothing moves for a minute is closed.
//! - An upload's body is read as the device writes it. The upload stalls when the
//!   user's browser sends nothing for a minute, and a device that takes nothing
//!   for a minute closes its connection.

use std::io;

use axum::body::Body;
use axum::http::StatusCode;
use bytes::Bytes;
use jush_runner_client::{PipeReader, UploadPipe};
use jush_web_api_protocol::error::ErrorCode;
use futures_util::StreamExt as _;

use super::error::ApiError;
use super::listener::{ConnectionControl, ConnectionWatch};
use jush_backend_device_access::lease::Lease;

pub(super) use jush_runner_protocol::direct::TRANSFER_IDLE;

/// A download's body: the device's bytes as the user's browser takes them.
///
/// It ends complete only when the device's read did. A failing read, or the shard
/// ending the transfer, cuts it short, and the user's browser receives an
/// incomplete response. The lease and the connection's watch go with the body,
/// whether it ends or the user's browser leaves.
pub(super) fn paced_body(reader: PipeReader, lease: Lease, watch: ConnectionWatch) -> Body {
    struct Pacing {
        reader: PipeReader,
        lease: Lease,
        _watch: ConnectionWatch,
    }
    enum Next {
        Chunk(Bytes),
        End,
        Cut(String),
    }
    let pacing = Pacing {
        reader,
        lease,
        _watch: watch,
    };
    let chunks = futures_util::stream::unfold(Some(pacing), |pacing| async move {
        let mut pacing = pacing?;
        let next = tokio::select! {
            biased;
            () = pacing.lease.ended() => Next::Cut("the transfer was ended".to_owned()),
            chunk = pacing.reader.next() => match chunk {
                Some(Ok(bytes)) => Next::Chunk(bytes),
                Some(Err(failure)) => Next::Cut(failure.to_string()),
                None => Next::End,
            },
        };
        match next {
            Next::Chunk(bytes) => Some((Ok(bytes), Some(pacing))),
            // An error ends the response without its last chunk.
            Next::Cut(reason) => Some((Err(io::Error::other(reason)), None)),
            Next::End => None,
        }
    });
    Body::from_stream(chunks)
}

/// Streams one attempt. A cut request drops its writer, never an end
/// marker. The browser may still be waiting to send when the stage
/// rejects a stale attempt, so race the receipt against reads too.
pub(super) async fn copy_upload(body: Body, pipe: UploadPipe, connection: &ConnectionControl) -> Result<bool, ApiError> {
    let UploadPipe { mut writer, mut received } = pipe;
    let mut chunks = body.into_data_stream();
    loop {
        let next = tokio::select! {
            biased;
            result = &mut received => return Ok(result.is_ok()),
            next = tokio::time::timeout(TRANSFER_IDLE, chunks.next()) => next,
        };
        let chunk = match next {
            Err(_) => return Err(ApiError::new(StatusCode::REQUEST_TIMEOUT, ErrorCode::TransferStalled, "The upload stalled")),
            Ok(None) => break,
            Ok(Some(Err(error))) => return Err(ApiError::invalid_body(format!("The upload was cut short: {error}"))),
            Ok(Some(Ok(chunk))) => chunk,
        };
        match tokio::time::timeout(TRANSFER_IDLE, writer.write(chunk)).await {
            Err(_) => {
                connection.close();
                return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::DeviceOperationFailed,
                    "The device took nothing for too long"));
            }
            Ok(Err(_)) => return Ok(false),
            Ok(Ok(())) => {}
        }
    }
    writer.end();
    Ok(received.await.is_ok())
}

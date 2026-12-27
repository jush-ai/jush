//! The requests and connections the backend makes for the user from one of the
//! user's devices: a provider entry's that connects through it
//! (`crates/provider-common/src/client.rs`).
//!
//! Each request goes to the device's runner, which makes it to its URL as any
//! program on the device does (`crates/runner/src/device_requests.rs`), and its
//! body travels as pipes each way. A connection, such as a WebSocket's, is
//! made by the runner too and is two pipes, whose bytes the device carries
//! unread. The runner reaches what the device reaches: the device is its
//! owner's, who runs any command on it already.
//!
//! # Who a device serves
//!
//! - An entry's requests go out from its owner's device, through the owner's
//!   shard.
//! - On a shared instance, an administrator's shared entry that connects
//!   through the administrator's device serves every user of the entry.
//!
//! # Lifetime and failure
//!
//! - A device its owner removed refuses the request: the entry fails until
//!   another is chosen.
//! - An offline device, or a stopped Cloud, which no request wakes, refuses it
//!   at once with that headline, not the unreachable endpoint's, since the
//!   user's next step is to bring the device online. It is retried as an
//!   unreachable endpoint is.
//! - A request whose caller stops waiting ends on the device too, and so does
//!   a connection its caller drops.

use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;
use jush_device_interface::{DeviceError, DeviceErrorKind};
use jush_provider_common::{Connection, DeviceAddress, DeviceAnswer, DeviceRefusal, DeviceRequest, DeviceRoute};
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::{HttpRequest, Link, PipeReader, PipeWriter};
use jush_runner_protocol::device_requests::HttpHeader;
use jush_shared_types::OfflineDevice;
use jush_web_api_protocol::ids::{DeviceId, UserId};
use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;

use super::{Shard, Shards};

/// How many bytes of a connection wait each way for their taker: one frame
/// of its pipe (`crates/runner-protocol/src/wire/pipe_frames.rs`).
const CONNECTION_BUFFER: usize = jush_runner_protocol::wire::PIPE_DATA_BYTES;

impl Shard {
    /// The user's device `id`, by its name, and its runner's connection.
    async fn requested_device(&self, id: &str) -> Result<(DeviceId, String, Link), DeviceRefusal> {
        let devices = self
            .device_records()
            .await
            .map_err(|error| DeviceRefusal::Failed(error.to_string()))?;
        let device = devices
            .into_iter()
            .find(|device| device.id.as_str() == id)
            .ok_or(DeviceRefusal::Removed)?;
        if device.restricted {
            return Err(DeviceRefusal::Failed(format!(
                "{} is restricted and cannot route provider requests",
                device.name
            )));
        }
        // A stopped Cloud has no connection either: no request wakes it.
        let Some(link) = self.devices().link(&device.id) else {
            return Err(DeviceRefusal::Offline { device: device.name });
        };
        Ok((device.id, device.name, link))
    }

    /// A request the backend makes for the user from `request`'s device, one
    /// of the user's devices, through its runner.
    async fn device_request(&self, request: DeviceRequest, cancel: CancellationToken) -> Result<DeviceAnswer, DeviceRefusal> {
        let (id, name, link) = self.requested_device(&request.device).await?;
        let mut headers = Vec::new();
        for (name, value) in &request.headers {
            let Ok(value) = value.to_str() else {
                return Err(DeviceRefusal::Failed(format!("The {name} header is not text")));
            };
            headers.push(HttpHeader {
                name: name.as_str().to_owned(),
                value: value.to_owned(),
            });
        }
        let body = match request.body.filter(|body| !body.is_empty()) {
            Some(body) => Some(self.send_body(&id, body).map_err(|error| DeviceRefusal::Failed(error.to_string()))?),
            None => None,
        };
        let answer = self.pipes().from_device(id.as_str());
        let reader = match answer.reader() {
            // A caller that stops reading, a turn stopped or a test ended,
            // fails the pipe, which tells the runner to abandon the request.
            Ok(reader) => reader.failing_when_dropped("the request's caller stopped waiting"),
            Err(error) => return Err(DeviceRefusal::Failed(error.to_string())),
        };
        let sent = HttpRequest {
            url: request.url.to_string(),
            method: request.method.to_string(),
            headers,
        };
        let head = tokio::select! {
            () = cancel.cancelled() => {
                reader.fail("the request was cancelled");
                return Err(DeviceRefusal::Failed("The request was cancelled".into()));
            }
            // The runner answers every request, `http_failed` with its own
            // words when the address or the answer pipe failed, and a lost
            // connection answers it offline.
            head = link.http_request(sent, body, answer.wire_ref()) => head,
        };
        let head = match head {
            Ok(head) => head,
            Err(error) => {
                reader.fail(&error.message);
                return Err(refusal(error, name));
            }
        };
        let Ok(status) = StatusCode::from_u16(head.status) else {
            reader.fail("the answer's status is no HTTP status");
            return Err(DeviceRefusal::Failed(format!("{} is no HTTP status", head.status)));
        };
        let mut answer_headers = HeaderMap::new();
        for header in head.headers {
            // The runner sends only headers it read as such.
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(header.name.as_bytes()),
                HeaderValue::from_str(&header.value),
            ) {
                answer_headers.append(name, value);
            }
        }
        let body = futures_util::stream::unfold(reader, |mut reader| async move {
            let chunk = reader.next().await?.map_err(std::io::Error::from);
            Some((chunk, reader))
        });
        Ok(DeviceAnswer {
            status,
            headers: answer_headers,
            body: body.boxed(),
        })
    }

    /// A connection the backend makes for the user from `to`'s device to its
    /// host and port, carried by a task of the shard's until either side
    /// closes it or the device becomes restricted.
    async fn device_connection(&self, to: DeviceAddress, cancel: CancellationToken) -> Result<Connection, DeviceRefusal> {
        let (id, name, link) = self.requested_device(&to.device).await?;
        let failed = |error: jush_runner_client::PipeError| DeviceRefusal::Failed(error.to_string());
        let input = self.pipes().to_device(id.as_str());
        let writer = input.writer().map_err(failed)?;
        let output = self.pipes().from_device(id.as_str());
        let reader = output.reader().map_err(failed)?.failing_when_dropped("the connection was closed");
        // Pipes whose connection was not made fail as they are dropped here.
        tokio::select! {
            () = cancel.cancelled() => {
                return Err(DeviceRefusal::Failed("The connection was cancelled".into()));
            }
            connected = link.connect(to.host, to.port, input.wire_ref(), output.wire_ref()) => {
                connected.map_err(|error| refusal(error, name))?;
            }
        }
        let (near, far) = tokio::io::duplex(CONNECTION_BUFFER);
        let full_access = self.devices().jobs(&id).full_access();
        self.tasks.spawn_local(async move {
            let (from_caller, to_caller) = tokio::io::split(far);
            // A caller that drops its side ends both ways: a WebSocket never
            // closes one alone.
            tokio::select! {
                () = send_on(from_caller, writer) => {}
                () = hand_back(reader, to_caller) => {}
                () = full_access.cancelled() => {}
            }
        });
        Ok(Box::new(near))
    }

    /// A pipe that carries `body` to `device`'s runner, written by a task
    /// of the shard's that ends with the pipe.
    fn send_body(
        &self,
        device: &DeviceId,
        body: Bytes,
    ) -> Result<jush_runner_protocol::wire::PipeRef, jush_runner_client::PipeError> {
        let pipe = self.pipes().to_device(device.as_str());
        let mut writer = pipe.writer()?;
        self.tasks.spawn_local(async move {
            // A pipe that failed has told its runner already.
            if writer.write(body).await.is_ok() {
                writer.end();
            }
        });
        Ok(pipe.wire_ref())
    }
}

/// Why the runner of the device the user calls `name` did not do as asked.
fn refusal(error: DeviceError, name: String) -> DeviceRefusal {
    match error.kind {
        DeviceErrorKind::Offline => DeviceRefusal::Offline { device: name },
        _ => DeviceRefusal::Failed(error.message),
    }
}

/// Writes what the caller sends into the pipe to the device, until the
/// caller closes its side or the pipe is over.
async fn send_on(mut caller: ReadHalf<DuplexStream>, mut pipe: PipeWriter) {
    let mut buffer = BytesMut::with_capacity(CONNECTION_BUFFER);
    loop {
        buffer.reserve(CONNECTION_BUFFER);
        match caller.read_buf(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if pipe.write(buffer.split().freeze()).await.is_err() {
            return;
        }
    }
    pipe.end();
}

/// Hands the caller what the device read, until the address closed the
/// connection or the caller took no more. A pipe that failed ends as a
/// connection that broke off: the caller reads an end it did not expect.
async fn hand_back(mut pipe: PipeReader, mut caller: WriteHalf<DuplexStream>) {
    while let Some(Ok(bytes)) = pipe.next().await {
        if caller.write_all(&bytes).await.is_err() {
            return;
        }
    }
    let _ = caller.shutdown().await;
}

/// The device `entry` connects through, which a failure of its request
/// names as offline. A read that fails adds nothing: the fact only adds to
/// the failure.
pub(crate) async fn through_device(control: &ControlService, entry: &ProviderEntry) -> Option<OfflineDevice> {
    let id = entry.through_device.as_ref()?;
    let read = async {
        let mut devices = control.paired_devices(entry.owner.clone()).await?;
        devices.extend(control.managed_device(entry.owner.clone()).await?);
        Ok::<_, StorageError>(devices)
    };
    let devices = match read.await {
        Ok(devices) => devices,
        Err(error) => {
            tracing::warn!(event = "provider.through_device_read_failed", provider = %entry.id, error = &error as &dyn std::error::Error, "the device a provider connects through was not read");
            return None;
        }
    };
    let device = devices.into_iter().find(|device| device.id == *id)?;
    Some(OfflineDevice {
        device_id: device.id.into_string(),
        device: device.name,
    })
}

/// The backend's way to its users' devices for the provider client: each
/// request goes to the shard of the device's owner.
pub struct DeviceRequests {
    shards: Shards,
}

impl DeviceRequests {
    pub fn new(shards: Shards) -> Arc<Self> {
        Arc::new(Self { shards })
    }
}

impl DeviceRoute for DeviceRequests {
    fn send(&self, owner: &str, request: DeviceRequest) -> BoxFuture<'static, Result<DeviceAnswer, DeviceRefusal>> {
        let shards = self.shards.clone();
        let owner = UserId::try_from(owner.to_owned());
        Box::pin(async move {
            // An owner that is no user's id has no devices.
            let Ok(owner) = owner else {
                return Err(DeviceRefusal::Removed);
            };
            shards
                .of(&owner)
                .call(move |shard, cancel| async move { shard.device_request(request, cancel).await })
                .await
                .unwrap_or_else(|error| Err(DeviceRefusal::Failed(error.to_string())))
        })
    }

    fn connect(&self, owner: &str, to: DeviceAddress) -> BoxFuture<'static, Result<Connection, DeviceRefusal>> {
        let shards = self.shards.clone();
        let owner = UserId::try_from(owner.to_owned());
        Box::pin(async move {
            let Ok(owner) = owner else {
                return Err(DeviceRefusal::Removed);
            };
            shards
                .of(&owner)
                .call(move |shard, cancel| async move { shard.device_connection(to, cancel).await })
                .await
                .unwrap_or_else(|error| Err(DeviceRefusal::Failed(error.to_string())))
        })
    }
}

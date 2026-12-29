//! The one HTTP client of the requests the backend makes to provider entries: a
//! turn, a model list, an image.
//!
//! An entry that connects through one of its owner's devices sends every
//! request to the backend's [`DeviceRoute`], which hands it to that device's
//! runner; the runner makes it as any program on the device would. Every other
//! entry's requests go to the network from the backend. Its WebSockets
//! ([`ProviderHttp::websocket`]) go the same two ways: through a device, the
//! runner carries the connection's bytes, and its TLS ends here.
//!
//! Every request to the entry's endpoint carries the entry's own headers
//! ([`ProviderHeader`]) after the ones its provider sets, which a header of
//! the same name replaces; a request built for a conversation
//! ([`RequestBuilder::for_conversation`]) fills in that conversation's ID. A
//! request to another origin, such as a redirect to a storage bucket or a
//! file's download, carries none, as it carries none of the entry's key.

use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_compression::tokio::bufread::GzipDecoder;
use bytes::Bytes;
use jush_shared_types::ProviderHeader;
use futures_util::TryStreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use hyper_util::client::{legacy::connect::proxy::Tunnel, proxy::matcher::Matcher};
use reqwest::{IntoUrl, Url};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{self, client::IntoClientRequest as _},
};
use tokio_util::io::{InspectReader, InspectWriter, ReaderStream, StreamReader};
use tower_service::Service as _;

/// A request an entry makes through a device, as the route hands it on.
#[derive(Debug, Clone)]
pub struct DeviceRequest {
    /// The device it goes out from, by id.
    pub device: String,
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Option<Bytes>,
}

/// What the address answered a request made through a device: its status
/// and headers, and its body as it arrives.
pub struct DeviceAnswer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: BoxStream<'static, std::io::Result<Bytes>>,
}

/// Why a request made through a device got no answer, in the words the user
/// reads (`crates/backend-user-shard/src/shard/device_requests.rs`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceRefusal {
    /// The device is none of the owner's any more.
    #[error("The device this provider connects through was removed. Choose another in Connect Through.")]
    Removed,
    /// The device's runner is not connected, or the Cloud is stopped.
    #[error("{device} is offline.")]
    Offline { device: String },
    /// The runner made the request and it failed, as `0` says.
    #[error("{0}")]
    Failed(String),
}

/// Where a connection an entry makes through a device goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAddress {
    /// The device it goes out from, by id.
    pub device: String,
    /// A name, as the device resolves it, or an address.
    pub host: String,
    pub port: u16,
}

/// Bytes each way.
pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

/// A connection to an endpoint, from the backend or through a device.
pub type Connection = Box<dyn Duplex>;

/// An open WebSocket to an endpoint. A large frame can take minutes on a
/// slow link. Only the connection below it sees the bytes still moving.
pub struct Socket {
    pub(crate) stream: WebSocketStream<MaybeTlsStream<Connection>>,
    pub(crate) read: watch::Receiver<()>,
    pub(crate) written: watch::Receiver<()>,
}

/// The backend's way to the user's devices.
pub trait DeviceRoute: Send + Sync + 'static {
    /// Sends `request` from its device, one of `owner`'s devices.
    fn send(&self, owner: &str, request: DeviceRequest) -> BoxFuture<'static, Result<DeviceAnswer, DeviceRefusal>>;

    /// Connects over TCP from `to`'s device, one of `owner`'s devices. The
    /// connection ends with the box.
    fn connect(&self, owner: &str, to: DeviceAddress) -> BoxFuture<'static, Result<Connection, DeviceRefusal>>;
}

/// Why a WebSocket did not open.
#[derive(Debug, thiserror::Error)]
pub enum SocketError {
    /// The endpoint answered the handshake with another status, such as a
    /// refused key's, or that of an address without WebSockets.
    #[error("the endpoint answered the handshake with HTTP {}", .0.status().as_u16())]
    Refused(http::Response<Vec<u8>>),
    /// The device the entry connects through made no connection.
    #[error(transparent)]
    Device(DeviceRefusal),
    /// The connection or the handshake failed, as `0` says.
    #[error("{0}")]
    Failed(String),
}

/// Why a request got no answer.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
    #[error(transparent)]
    Device(DeviceRefusal),
}

impl SendError {
    /// The error without the URL, which may hold an endpoint's secret.
    pub fn without_url(self) -> Self {
        match self {
            Self::Transport(error) => Self::Transport(error.without_url()),
            device => device,
        }
    }

    /// Whether the request could not even be built.
    pub fn is_builder(&self) -> bool {
        matches!(self, Self::Transport(error) if error.is_builder())
    }
}

/// The client provider entries' requests go through. Cloning it shares the
/// connection pool and the route.
#[derive(Clone)]
pub struct ProviderHttp {
    client: reqwest::Client,
    through: Option<Through>,
    /// Whether a request follows its redirects, as the client's policy says:
    /// the device's runner follows none, so a request through it follows
    /// them here.
    follows: bool,
    /// The entry's own headers, in its user's order, and the origin of the
    /// endpoint they are for.
    headers: Option<OwnHeaders>,
}

/// An entry's own headers and the endpoint whose origin they go to.
#[derive(Clone)]
struct OwnHeaders {
    list: Arc<[ProviderHeader]>,
    endpoint: Url,
}

/// The device of the entry's owner that its requests go out from.
#[derive(Clone)]
struct Through {
    route: Arc<dyn DeviceRoute>,
    owner: Arc<str>,
    device: Arc<str>,
}

impl fmt::Debug for ProviderHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderHttp")
            .field("through", &self.through.as_ref().map(|through| &*through.device))
            .finish_non_exhaustive()
    }
}

impl ProviderHttp {
    /// A client whose requests go to the network from the backend.
    pub fn new(client: reqwest::Client) -> Self {
        Self { client, through: None, follows: true, headers: None }
    }

    /// The same client, whose requests to `endpoint`'s origin carry
    /// `headers` as well.
    pub fn with_headers(self, headers: &[ProviderHeader], endpoint: &Url) -> Self {
        let headers = (!headers.is_empty()).then(|| OwnHeaders {
            list: headers.into(),
            endpoint: endpoint.clone(),
        });
        Self { headers, ..self }
    }

    /// A client whose requests go out from `owner`'s device `device`, through
    /// `route`.
    pub fn through_device(client: reqwest::Client, route: Arc<dyn DeviceRoute>, owner: &str, device: &str) -> Self {
        Self {
            client,
            through: Some(Through {
                route,
                owner: owner.into(),
                device: device.into(),
            }),
            follows: true,
            headers: None,
        }
    }

    /// Opens a WebSocket at the `http` or `https` address `url`, with
    /// `headers` and the entry's own, for a request that serves
    /// `conversation`; the answer to the handshake comes with it.
    pub async fn websocket(
        &self,
        url: &Url,
        headers: &HeaderMap,
        conversation: Option<&str>,
    ) -> Result<(Socket, http::Response<()>), SocketError> {
        let mut address = url.clone();
        let scheme = if url.scheme() == "http" { "ws" } else { "wss" };
        address.set_scheme(scheme).expect("an HTTP URL takes a WebSocket scheme");
        let failed = |error: tungstenite::Error| SocketError::Failed(error.to_string());
        let mut request = address.as_str().into_client_request().map_err(failed)?;
        request.headers_mut().extend(headers.clone());
        if let Some(own) = self.headers.as_ref().filter(|own| url.origin() == own.endpoint.origin()) {
            add_headers(request.headers_mut(), &own.list, conversation);
        }
        let connection: Connection = match &self.through {
            None => Box::new(dial(url).await.map_err(SocketError::Failed)?),
            Some(through) => {
                let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
                    return Err(SocketError::Failed("the endpoint names no host".into()));
                };
                let to = DeviceAddress {
                    device: through.device.to_string(),
                    // A URL writes an IPv6 address in brackets, which are no
                    // part of it.
                    host: host.trim_start_matches('[').trim_end_matches(']').to_owned(),
                    port,
                };
                through.route.connect(&through.owner, to).await.map_err(SocketError::Device)?
            }
        };
        let (reads, read) = watch::channel(());
        let (writes, written) = watch::channel(());
        let connection = InspectReader::new(connection, move |bytes| {
            if !bytes.is_empty() {
                reads.send_replace(());
            }
        });
        let connection: Connection = Box::new(InspectWriter::new(connection, move |_| writes.send_replace(())));
        match tokio_tungstenite::client_async_tls_with_config(request, connection, None, None).await {
            Ok((stream, answer)) => Ok((Socket { stream, read, written }, answer.map(|_| ()))),
            Err(tungstenite::Error::Http(answer)) => Err(SocketError::Refused((*answer).map(Option::unwrap_or_default))),
            Err(error) => Err(failed(error)),
        }
    }

    /// The same way, to the network or through the device, on a client that
    /// follows no redirect, for a caller that follows them itself, choosing each hop's
    /// headers.
    ///
    /// reqwest sets its redirect policy per client, not per request. It builds
    /// a client, its own connection pool included.
    pub fn without_redirects(&self) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
        Ok(Self {
            client,
            through: self.through.clone(),
            follows: false,
            headers: self.headers.clone(),
        })
    }

    pub fn get(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    pub fn post(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::POST, url)
    }

    pub fn delete(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }

    pub fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        RequestBuilder {
            through: self.through.clone(),
            follows: self.follows,
            headers: self.headers.clone(),
            conversation: None,
            gzip: false,
            inner: self.client.request(method, url),
        }
    }
}

/// A request being built, as reqwest's builder builds it.
pub struct RequestBuilder {
    through: Option<Through>,
    follows: bool,
    headers: Option<OwnHeaders>,
    /// The conversation the request serves; none for one that serves none,
    /// such as a model list.
    conversation: Option<String>,
    /// Whether the answer is asked for compressed.
    gzip: bool,
    inner: reqwest::RequestBuilder,
}

impl RequestBuilder {
    /// Names the conversation the request serves, whose ID the entry's
    /// headers fill in.
    pub fn for_conversation(mut self, conversation: Option<&str>) -> Self {
        self.conversation = conversation.map(str::to_owned);
        self
    }

    pub fn header<K, V>(self, key: K, value: V) -> Self
    where
        HeaderName: TryFrom<K>,
        <HeaderName as TryFrom<K>>::Error: Into<http::Error>,
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: Into<http::Error>,
    {
        self.map(|inner| inner.header(key, value))
    }

    pub fn headers(self, headers: HeaderMap) -> Self {
        self.map(|inner| inner.headers(headers))
    }

    pub fn body(self, body: impl Into<reqwest::Body>) -> Self {
        self.map(|inner| inner.body(body))
    }

    pub fn form<T: Serialize + ?Sized>(self, form: &T) -> Self {
        self.map(|inner| inner.form(form))
    }

    pub fn timeout(self, timeout: Duration) -> Self {
        self.map(|inner| inner.timeout(timeout))
    }

    /// Asks for the answer compressed with gzip, which every endpoint that
    /// compresses knows, and decompresses it as it is read. It is for a long
    /// answer read whole, such as a model list: a vendor that compresses an
    /// answer it streams may hold its words back.
    pub fn gzip(self) -> Self {
        let mut asked = self.header(http::header::ACCEPT_ENCODING, "gzip");
        asked.gzip = true;
        asked
    }

    fn map(self, change: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder) -> Self {
        Self {
            through: self.through,
            follows: self.follows,
            headers: self.headers,
            conversation: self.conversation,
            gzip: self.gzip,
            inner: change(self.inner),
        }
    }

    /// Sends the request: through the entry's device when it connects
    /// through one, otherwise to the network.
    pub async fn send(self) -> Result<reqwest::Response, SendError> {
        let gzip = self.gzip;
        let answer = self.exchange().await?;
        Ok(if gzip { gunzipped(answer) } else { answer })
    }

    async fn exchange(self) -> Result<reqwest::Response, SendError> {
        let (client, request) = self.inner.build_split();
        let mut request = request?;
        if let Some(own) = self.headers.as_ref().filter(|own| request.url().origin() == own.endpoint.origin()) {
            add_headers(request.headers_mut(), &own.list, self.conversation.as_deref());
        }
        let Some(through) = &self.through else {
            return Ok(client.execute(request).await?);
        };
        let body = match request.body() {
            None => None,
            // Every provider request's body is whole when it is sent; a
            // streamed one could not be read twice, and none is made.
            Some(body) => Some(Bytes::copy_from_slice(body.as_bytes().ok_or_else(|| {
                SendError::Device(DeviceRefusal::Failed(
                    "A request with a streamed body cannot go through a device".into(),
                ))
            })?)),
        };
        let mut headers = request.headers().clone();
        if let Some(body) = &body {
            headers.insert(http::header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        }
        let mut hop = DeviceRequest {
            device: through.device.to_string(),
            method: request.method().clone(),
            url: request.url().clone(),
            headers,
            body,
        };
        for _ in 0..=REDIRECTS {
            let sent = through.route.send(&through.owner, hop.clone());
            // The request's timeout bounds each answer's head, as it bounds a
            // network request's.
            let answered = match request.timeout() {
                Some(timeout) => tokio::time::timeout(*timeout, sent).await.unwrap_or_else(|_| {
                    Err(DeviceRefusal::Failed("The address did not answer in time".into()))
                }),
                None => sent.await,
            };
            let answer = answered.map_err(SendError::Device)?;
            let next = if self.follows { redirected(&hop, &answer) } else { None };
            let Some(next) = next else {
                let mut response = http::Response::new(reqwest::Body::wrap_stream(answer.body));
                *response.status_mut() = answer.status;
                *response.headers_mut() = answer.headers;
                return Ok(reqwest::Response::from(response));
            };
            hop = next;
        }
        Err(SendError::Device(DeviceRefusal::Failed(format!(
            "The address redirected more than {REDIRECTS} times"
        ))))
    }
}

/// `answer`, decompressed as it is read when it came as gzip.
fn gunzipped(answer: reqwest::Response) -> reqwest::Response {
    let coding = answer.headers().get(http::header::CONTENT_ENCODING);
    if !coding.is_some_and(|coding| coding.as_bytes().eq_ignore_ascii_case(b"gzip")) {
        return answer;
    }
    let mut plain = http::Response::new(());
    *plain.status_mut() = answer.status();
    *plain.headers_mut() = answer.headers().clone();
    // They say how the compressed body is.
    plain.headers_mut().remove(http::header::CONTENT_ENCODING);
    plain.headers_mut().remove(http::header::CONTENT_LENGTH);
    let mut decoder = GzipDecoder::new(StreamReader::new(answer.bytes_stream().map_err(std::io::Error::other)));
    // A gzip body may have several members (RFC 1952 § 2.2). Looking for the
    // next one also reads the answer to its end, so one cut off fails.
    decoder.multiple_members(true);
    plain.map(|()| reqwest::Body::wrap_stream(ReaderStream::new(decoder))).into()
}

/// Puts the entry's `headers` on a request serving `conversation`, each in
/// place of one of the same name. The entry's settings refused a name or a
/// value no request carries, so one that does not parse is one stored
/// before that check, and is left out.
fn add_headers(request: &mut HeaderMap, headers: &[ProviderHeader], conversation: Option<&str>) {
    for header in headers {
        let Some(value) = header.value_for(conversation) else {
            continue;
        };
        match (HeaderName::from_bytes(header.name.as_bytes()), HeaderValue::from_str(&value)) {
            (Ok(name), Ok(value)) => {
                request.insert(name, value);
            }
            _ => tracing::warn!(event = "provider_header.unsent", header = %header.name, "a provider entry's header is no HTTP header and was not sent"),
        }
    }
}

/// How many redirects a request follows, as reqwest's default policy does.
pub(crate) const REDIRECTS: usize = 10;

/// Whether a redirect of `status` is followed with `method` and its body, as
/// browsers and reqwest follow it: a 303, and a 301 or a 302 of a `POST`, is
/// followed with a `GET` and no body; a 307 or a 308 keeps both.
pub(crate) fn redirect_keeps_method(status: StatusCode, method: &Method) -> bool {
    matches!(status, StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT)
        || (status != StatusCode::SEE_OTHER && *method != Method::POST)
}

/// The request `answer` redirects `hop` to, as reqwest's default policy
/// follows it; none for an answer that is no redirect, or names no address.
/// A hop to another host or port goes without the credentials reqwest drops
/// there.
fn redirected(hop: &DeviceRequest, answer: &DeviceAnswer) -> Option<DeviceRequest> {
    if !answer.status.is_redirection() {
        return None;
    }
    let location = answer.headers.get(http::header::LOCATION)?.to_str().ok()?;
    let url = hop.url.join(location).ok()?;
    let mut next = DeviceRequest { url, ..hop.clone() };
    if !redirect_keeps_method(answer.status, &hop.method) {
        next.method = Method::GET;
        next.body = None;
        for name in [
            http::header::CONTENT_LENGTH,
            http::header::CONTENT_TYPE,
            http::header::CONTENT_ENCODING,
            http::header::TRANSFER_ENCODING,
        ] {
            next.headers.remove(name);
        }
    }
    if next.url.host_str() != hop.url.host_str() || next.url.port_or_known_default() != hop.url.port_or_known_default() {
        for name in [
            http::header::AUTHORIZATION,
            http::header::COOKIE,
            HeaderName::from_static("cookie2"),
            http::header::PROXY_AUTHORIZATION,
            http::header::WWW_AUTHENTICATE,
        ] {
            next.headers.remove(name);
        }
    }
    Some(next)
}

/// A connection from the backend to `url`'s host, the way reqwest makes one for
/// the entry's requests: through the proxy the backend's environment names for
/// the address, or straight.
async fn dial(url: &Url) -> Result<TcpStream, String> {
    static PROXIES: LazyLock<Matcher> = LazyLock::new(Matcher::from_system);
    // With its port written out: a tunnel takes 443 for one that is not.
    let to = url
        .host_str()
        .zip(url.port_or_known_default())
        .and_then(|(host, port)| format!("{}://{host}:{port}/", url.scheme()).parse::<Uri>().ok())
        .ok_or("the endpoint names no host")?;
    let mut connector = jush_shared_tcp::connector();
    let connection = match PROXIES.intercept(&to) {
        None => connector.call(to).await.map_err(|error| jush_shared_tcp::cause(&error))?,
        Some(proxy) if proxy.uri().scheme_str() == Some("http") => {
            let mut tunnel = Tunnel::new(proxy.uri().clone(), connector);
            if let Some(auth) = proxy.basic_auth() {
                tunnel = tunnel.with_auth(auth.clone());
            }
            tunnel.call(to).await.map_err(|error| jush_shared_tcp::cause(&error))?
        }
        Some(_) => return Err("the backend's proxy for it is no HTTP proxy".to_owned()),
    };
    Ok(connection.into_inner())
}

/// A file's download goes the provider's way, to the network or through
/// its owner's device (`crates/shared-artifacts/src/download.rs`); its client follows
/// no redirect, as [`ProviderHttp::without_redirects`] makes it.
impl jush_shared_artifacts::Fetch for ProviderHttp {
    fn fetch(
        &self,
        url: reqwest::Url,
        headers: HeaderMap,
    ) -> futures_util::future::BoxFuture<'_, Result<reqwest::Response, jush_shared_artifacts::Unsent>> {
        Box::pin(async move {
            self.get(url).headers(headers).send().await.map_err(|error| match error {
                SendError::Transport(error) => jush_shared_artifacts::Unsent::of(error),
                // A removed device never answers again; one that was offline
                // or failed may answer a later connection.
                SendError::Device(refusal @ DeviceRefusal::Removed) => jush_shared_artifacts::Unsent::Refused(
                    jush_shared_artifacts::Error::Download(refusal.to_string()),
                ),
                SendError::Device(refusal) => jush_shared_artifacts::Unsent::Connection(
                    jush_shared_artifacts::Error::Download(refusal.to_string()),
                ),
            })
        })
    }
}

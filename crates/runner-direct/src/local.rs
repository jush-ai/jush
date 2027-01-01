//! One optional TCP listener for the files peer's current ICE pair. Only
//! the peer can issue grants, and only for windows the copy reader already
//! checked. The HTTP side holds neither keys nor paths. Losing the pair
//! drops the server, including its accepted connections. A slow file read
//! holds only a weak reference, so it can't reopen the old listener.

use std::{
    collections::HashMap,
    convert::Infallible,
    net::{SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use aws_lc_rs::aead::{AES_256_GCM, Aad, RandomizedNonceKey};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Method, Request, Response, body::Incoming, header, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use jush_runner_protocol::direct::{
    BLOB_CHECK, BLOB_SEALED, BlobDelivery, BlobOpened, CONNECT_TIMEOUT, ChannelError, ChannelErrorCode, MAX_PEERS, TRANSFER_IDLE,
};
use str0m::{Rtc, net::Protocol};
use tokio::{
    net::{TcpListener, TcpStream}, sync::{Semaphore, SemaphorePermit, oneshot}, task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::{io::InspectWriter, task::AbortOnDropHandle};

#[derive(Default)]
pub(crate) struct Local(Option<Arc<Pair>>);

pub(crate) struct Pair {
    runner: SocketAddrV4,
    page: SocketAddrV4,
    origin: String,
    server: Mutex<Option<Server>>,
}

// One transfer window per possible peer in aggregate. A paused consumer
// may hold ciphertext but must not tie up the permits for disk reads,
// previews and transfers resuming elsewhere on this runner.
static WINDOWS: Semaphore = Semaphore::const_new(MAX_PEERS);

pub(crate) enum Offer {
    Check(Weak<Pair>),
    Sealed(Weak<Pair>, SemaphorePermit<'static>),
}

fn selected(rtc: &Rtc) -> Option<(SocketAddrV4, SocketAddrV4)> {
    match rtc.selected_pair()? {
        (Protocol::Udp, SocketAddr::V4(runner), SocketAddr::V4(page))
            if runner.ip().is_private() && page.ip().is_private() => Some((runner, page)),
        _ => None,
    }
}

impl Local {
    pub(crate) fn follow(&mut self, rtc: &Rtc) {
        if self.0.as_ref().is_some_and(|pair| selected(rtc) != Some((pair.runner, pair.page))) {
            self.0 = None;
        }
    }

    pub(crate) fn offer(
        &mut self, rtc: &mut Rtc, id: str0m::channel::ChannelId, origin: Option<&str>,
    ) -> Result<Option<Offer>, ChannelError> {
        let sealed = match rtc.channel(id).as_ref().and_then(|c| c.config()).map(|c| c.protocol.as_str()) {
            Some(BLOB_CHECK) => false,
            Some(BLOB_SEALED) => true,
            _ => return Ok(None),
        };
        let Some(((runner, page), origin)) = selected(rtc).zip(origin) else {
            return if sealed { Err(unavailable()) } else { Ok(None) };
        };
        let pair = Arc::downgrade(self.0.get_or_insert_with(|| Arc::new(Pair {
            runner, page, origin: origin.to_owned(), server: Mutex::default(),
        })));
        Ok(Some(if sealed {
            let permit = WINDOWS.try_acquire().map_err(|_| {
                ChannelError::new(ChannelErrorCode::Busy, 503, "All local windows are in use")
            })?;
            Offer::Sealed(pair, permit)
        } else {
            Offer::Check(pair)
        }))
    }
}

pub(crate) fn unavailable() -> ChannelError {
    ChannelError::new(ChannelErrorCode::LocalUnavailable, 503, "No local window")
}

/// The permit follows the last slice of the HTTP response, even after
/// its ticket and data channel are gone.
struct Ciphertext {
    body: Vec<u8>,
    _permit: SemaphorePermit<'static>,
}

impl AsRef<[u8]> for Ciphertext {
    fn as_ref(&self) -> &[u8] { &self.body }
}

fn seal(window: Bytes, permit: SemaphorePermit<'static>) -> Option<(Bytes, String, String)> {
    let mut secret = [0; 32];
    aws_lc_rs::rand::fill(&mut secret).ok()?;
    let key = RandomizedNonceKey::new(&AES_256_GCM, &secret).ok()?;
    let mut body = Vec::with_capacity(window.len() + AES_256_GCM.tag_len());
    body.extend_from_slice(&window);
    let nonce = key.seal_in_place_append_tag(Aad::empty(), &mut body).ok()?;
    let bytes = Bytes::from_owner(Ciphertext { body, _permit: permit });
    Some((bytes, STANDARD.encode(secret), STANDARD.encode(nonce.as_ref())))
}

impl Offer {
    pub(crate) async fn grant(self, opened: &mut BlobOpened, window: &Bytes) -> Option<Grant> {
        let ticket = uuid::Uuid::new_v4().simple().to_string();
        let (pair, bytes, keys) = match self {
            Self::Check(pair) => (pair, Bytes::new(), None),
            Self::Sealed(pair, permit) => {
                let window = window.clone();
                let (body, key, nonce) = tokio::task::spawn_blocking(|| seal(window, permit)).await.ok()??;
                (pair, body, Some((key, nonce)))
            }
        };
        let pair = pair.upgrade()?;
        let binding = format!("{}:{}", pair.runner, pair.page.port());
        let mut server = pair.server.lock().unwrap_or_else(PoisonError::into_inner);
        if server.as_ref().is_none_or(|s| s.task.is_finished()) {
            *server = Some(Server::start(&pair).ok()?);
        }
        let book = server.as_ref()?.book.clone();
        let (taken, wait) = oneshot::channel();
        {
            let mut book = book.lock().unwrap_or_else(PoisonError::into_inner);
            book.active = Instant::now();
            book.tickets.insert(ticket.clone(), (bytes, taken));
        }
        opened.delivery = Some(match keys {
            Some((key, nonce)) => BlobDelivery::Sealed { binding, ticket: ticket.clone(), key, nonce },
            None => BlobDelivery::Check { binding, ticket: ticket.clone() },
        });
        Some(Grant { ticket, book: Arc::downgrade(&book), wait })
    }
}

/// A check lives only while the ordinary channel sends its bytes. A
/// prepared window can outlive a pull but not its channel or idle limit.
pub(crate) struct Grant {
    ticket: String,
    book: Weak<Mutex<Book>>,
    wait: oneshot::Receiver<()>,
}

impl Grant {
    pub(crate) async fn deliver(mut self) {
        let _ = timeout(TRANSFER_IDLE, &mut self.wait).await;
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        if let Some(book) = self.book.upgrade() {
            book.lock().unwrap_or_else(PoisonError::into_inner).tickets.remove(&self.ticket);
        }
    }
}

struct Book {
    tickets: HashMap<String, (Bytes, oneshot::Sender<()>)>,
    active: Instant,
}

struct Server {
    book: Arc<Mutex<Book>>,
    task: AbortOnDropHandle<()>,
}

struct Endpoint {
    host: String,
    origin: String,
    book: Arc<Mutex<Book>>,
}

impl Server {
    fn start(pair: &Pair) -> std::io::Result<Self> {
        let socket = std::net::TcpListener::bind(pair.runner)?;
        socket.set_nonblocking(true)?;
        let listener = TcpListener::from_std(socket)?;
        let book = Arc::new(Mutex::new(Book { tickets: HashMap::new(), active: Instant::now() }));
        let endpoint = Arc::new(Endpoint {
            host: pair.runner.to_string(), origin: pair.origin.clone(), book: book.clone(),
        });
        let client = *pair.page.ip();
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            // A browser pools up to six HTTP/1 connections per origin. Never
            // let half-open requests allocate an unbounded number of tasks.
            const CONNECTIONS: usize = 6;
            let mut live = JoinSet::new();
            let mut deadline = Instant::now() + TRANSFER_IDLE;
            loop {
                tokio::select! {
                    () = sleep_until(deadline) => {
                        deadline = endpoint.book.lock().unwrap_or_else(PoisonError::into_inner).active + TRANSFER_IDLE;
                        if deadline <= Instant::now() { break; }
                    }
                    _ = live.join_next(), if !live.is_empty() => {}
                    accepted = listener.accept(), if live.len() < CONNECTIONS => {
                        let Ok((socket, from)) = accepted else { break };
                        if from.ip() == client {
                            live.spawn(endpoint.clone().serve(socket));
                        }
                    }
                }
            }
        }));
        Ok(Self { book, task })
    }
}

impl Endpoint {
    async fn serve(self: Arc<Self>, socket: TcpStream) {
        let _ = socket.set_nodelay(true);
        let active = Mutex::new(Instant::now());
        let socket = InspectWriter::new(socket, |_| {
            let now = Instant::now();
            *active.lock().unwrap_or_else(PoisonError::into_inner) = now;
            self.book.lock().unwrap_or_else(PoisonError::into_inner).active = now;
        });
        let service = service_fn(|request| std::future::ready(Ok::<_, Infallible>(self.get(request))));
        let connection = http1::Builder::new().timer(TokioTimer::new())
            .header_read_timeout(CONNECT_TIMEOUT).serve_connection(TokioIo::new(socket), service);
        tokio::pin!(connection);
        let mut deadline = Instant::now() + TRANSFER_IDLE;
        loop {
            tokio::select! {
                _ = &mut connection => break,
                () = sleep_until(deadline) => {
                    deadline = *active.lock().unwrap_or_else(PoisonError::into_inner) + TRANSFER_IDLE;
                    if deadline <= Instant::now() { break; }
                }
            }
        }
    }

    fn get(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let headers = request.headers();
        let mut host = headers.get_all(header::HOST).iter();
        let mut origin = headers.get_all(header::ORIGIN).iter();
        let valid = request.method() == Method::GET && request.uri().authority().is_none()
            && request.uri().query().is_none()
            && host.next().is_some_and(|v| v == self.host.as_str()) && host.next().is_none()
            && origin.next().is_some_and(|v| v == self.origin.as_str()) && origin.next().is_none();
        if valid && let Some(ticket) = request.uri().path().strip_prefix('/')
            && let Some((body, taken)) = self.book.lock().unwrap_or_else(PoisonError::into_inner).tickets.remove(ticket)
            && taken.send(()).is_ok()
        {
            return Response::builder()
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, &self.origin)
                .header(header::ACCESS_CONTROL_EXPOSE_HEADERS, "Content-Encoding")
                .header(header::CACHE_CONTROL, "no-store, no-transform")
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body(Full::new(body)).expect("the configured origin is an HTTP header");
        }
        Response::builder().status(404).header(header::CONNECTION, "close")
            .header(header::CACHE_CONTROL, "no-store").body(Full::new(Bytes::new())).expect("static response")
    }
}

//! Shared local recording vendor server for image and video maker contract
//! tests. Records every HTTP request line and body and answers 400 (except
//! Gemini's Files API upload handshake, so video makers continue to their ask).

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use jush_provider_common::{
    Provider, ProviderHttp,
    images::ImageRequest,
    media_catalog::Catalog,
    videos::VideoRequest,
};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::Url;

/// A 1×1 RGBA PNG.
pub(crate) const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01,
    0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41,
    0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
    0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Local HTTP server recording each request (`(request_line, body)`).
pub(crate) struct Vendor {
    pub(crate) origin: Url,
    seen: Seen,
}

type Seen = Arc<Mutex<Vec<(String, String)>>>;

impl Vendor {
    pub(crate) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let origin = Url::parse(&format!("http://{}/", listener.local_addr().expect("its address"))).expect("an origin");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let at = origin.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, at.clone(), recorded.clone()));
            }
        });
        Self { origin, seen }
    }

    pub(crate) fn clear(&self) {
        self.seen.lock().expect("the record").clear();
    }

    pub(crate) fn recorded_count(&self) -> usize {
        self.seen.lock().expect("the record").len()
    }

    /// Requests `provider`'s video maker sends for `request` before giving up.
    pub(crate) async fn asked_video(
        &self,
        provider: &dyn Provider,
        http: &ProviderHttp,
        catalog: &Catalog,
        request: VideoRequest,
    ) -> Vec<String> {
        self.clear();
        let videos = provider.videos().expect("the provider makes videos");
        tokio::time::timeout(Duration::from_secs(10), videos.ask(http, catalog, request))
            .await
            .expect("the maker gives up on a refused ask");
        self.recorded_lines_and_bodies()
    }

    /// Requests `provider`'s image maker sends for `request` before giving up.
    pub(crate) async fn asked_image(
        &self,
        provider: &dyn Provider,
        http: &ProviderHttp,
        catalog: &Catalog,
        request: ImageRequest,
    ) -> Vec<String> {
        self.clear();
        let images = provider.images().expect("the provider makes images");
        let run = async {
            if let Some(jobs) = images.jobs() {
                let _ = jobs.ask(http, catalog, request).await;
            } else {
                let _ = images.make(http, catalog, request).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("the maker gives up on a refused request");
        self.recorded_lines_and_bodies()
    }

    /// The `(request_line, parsed_json_body)` of the last request `provider`'s
    /// image maker sent for `request`.
    pub(crate) async fn last_image_request(
        &self,
        provider: &dyn Provider,
        http: &ProviderHttp,
        catalog: &Catalog,
        request: ImageRequest,
    ) -> (String, Value) {
        self.clear();
        let images = provider.images().expect("the provider makes images");
        let run = async {
            if let Some(jobs) = images.jobs() {
                let _ = jobs.ask(http, catalog, request).await;
            } else {
                let _ = images.make(http, catalog, request).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("the maker gives up on a refused request");
        let guard = self.seen.lock().expect("the record");
        let (line, body) = guard.last().expect("at least one recorded request");
        (line.clone(), serde_json::from_str(body).expect("JSON request body"))
    }

    /// The parsed JSON body of the last request `provider`'s image maker sent.
    pub(crate) async fn last_image_json(
        &self,
        provider: &dyn Provider,
        http: &ProviderHttp,
        catalog: &Catalog,
        request: ImageRequest,
    ) -> Value {
        self.last_image_request(provider, http, catalog, request).await.1
    }

    fn recorded_lines_and_bodies(&self) -> Vec<String> {
        self.seen
            .lock()
            .expect("the record")
            .iter()
            .map(|(line, body)| format!("{line}\n{body}"))
            .collect()
    }
}

async fn answer(mut stream: TcpStream, origin: Url, seen: Seen) {
    let mut read = Vec::new();
    let mut buffer = vec![0; 64 * 1024];
    let body_at = loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(count) => read.extend_from_slice(&buffer[..count]),
        }
        if let Some(at) = read.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&read[..body_at]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok());
    let chunked = head.contains("transfer-encoding: chunked");
    loop {
        let body = &read[body_at..];
        let whole = match length {
            Some(length) => body.len() >= length,
            None => !chunked || body.ends_with(b"0\r\n\r\n"),
        };
        if whole {
            break;
        }
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => read.extend_from_slice(&buffer[..count]),
        }
    }
    let line = head.lines().next().unwrap_or_default().to_owned();
    let body_text = String::from_utf8_lossy(&read[body_at..]).into_owned();
    let file = {
        let mut seen = seen.lock().expect("the record");
        seen.push((line.clone(), body_text));
        seen.iter().filter(|(req_line, _)| req_line.contains("/uploaded/")).count()
    };
    let (status, headers, body) = if head.contains("x-goog-upload-command: start") {
        ("200 OK", format!("x-goog-upload-url: {origin}uploaded/{file}\r\n"), "{}".to_owned())
    } else if line.contains("/uploaded/") {
        let uri = format!("{origin}v1beta/files/{file}");
        ("200 OK", String::new(), format!(r#"{{"file":{{"name":"files/{file}","uri":"{uri}","state":"ACTIVE"}}}}"#))
    } else {
        let refusal = r#"{"error":{"code":400,"message":"Refused.","status":"INVALID_ARGUMENT"}}"#;
        ("400 Bad Request", String::new(), refusal.to_owned())
    };
    let response = format!(
        "HTTP/1.1 {status}\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

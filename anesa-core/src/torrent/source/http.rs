//! HTTP webseed source.
//!
//! Behavior mirrors `torrent-client/webseed/http.ts`: ranged GETs, optional
//! `Authorization`, retries with `Retry-After` support, a 60 s request timeout,
//! and an optional requests-per-minute limiter.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use reqwest::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_RANGE, RANGE, RETRY_AFTER};
use reqwest::{Client, Response, StatusCode};
use tokio::sync::Mutex;
use tokio::time::{sleep, Instant};
use url::Url;

use super::FileSource;

const MAX_RETRIES: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A well-behaved server returns at most the requested range. Guard against a
/// server that ignores Range and sends a multi-gigabyte body anyway.
const MAX_BODY: usize = 16 * 1024 * 1024;

struct RequestLimiter {
    interval: Option<Duration>,
    next: Mutex<Instant>,
}

impl RequestLimiter {
    fn new(rate_limit: Option<u64>) -> Self {
        let interval = rate_limit
            .filter(|limit| *limit > 0)
            .map(|limit| Duration::from_secs_f64(60.0 / limit as f64));
        Self {
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    async fn wait(&self) {
        let Some(interval) = self.interval else {
            return;
        };
        let mut next = self.next.lock().await;
        let now = Instant::now();
        if *next > now {
            sleep(*next - now).await;
        }
        *next = Instant::now() + interval;
    }
}

pub struct HttpSource {
    client: Client,
    url: String,
    authorization: Option<String>,
    len: u64,
    limiter: Arc<RequestLimiter>,
}

impl HttpSource {
    pub fn new(
        client: Client,
        url: &str,
        authorization: Option<String>,
        rate_limit: Option<u64>,
        len: u64,
    ) -> Result<Self, String> {
        let parsed = Url::parse(url).map_err(|_| "Invalid webseed URL".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("Only http(s) webseed URLs are supported".into());
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("Webseed URLs with credentials are not allowed".into());
        }
        if len == 0 {
            return Err("Webseed file is empty".into());
        }
        Ok(Self {
            client,
            url: url.to_string(),
            authorization,
            len,
            limiter: Arc::new(RequestLimiter::new(rate_limit)),
        })
    }

    async fn fetch(&self, start: u64, len: usize) -> Result<Bytes, String> {
        let end = start
            .checked_add(len as u64)
            .and_then(|value| value.checked_sub(1))
            .ok_or_else(|| "Invalid webseed range".to_string())?;
        let mut attempt = 0usize;

        loop {
            self.limiter.wait().await;

            let mut request = self
                .client
                .get(&self.url)
                .header(RANGE, format!("bytes={start}-{end}"))
                .header(CACHE_CONTROL, "no-store")
                .timeout(REQUEST_TIMEOUT);
            if let Some(auth) = &self.authorization {
                request = request.header(AUTHORIZATION, auth);
            }

            let response = match request.send().await {
                Ok(response) => response,
                Err(error) => {
                    if attempt >= MAX_RETRIES {
                        return Err(format!("Webseed request failed: {}", error.without_url()));
                    }
                    sleep(retry_delay(attempt)).await;
                    attempt += 1;
                    continue;
                }
            };

            match response.status() {
                StatusCode::PARTIAL_CONTENT => return read_partial(response, start, len).await,
                StatusCode::OK => return read_ignoring_range(response, start, len).await,
                StatusCode::RANGE_NOT_SATISFIABLE => {
                    return Err("Webseed range not satisfiable".into())
                }
                StatusCode::TOO_MANY_REQUESTS => {
                    if attempt >= MAX_RETRIES {
                        return Err("Webseed rate limit exceeded (HTTP 429)".into());
                    }
                    let delay = retry_after(&response).unwrap_or_else(|| retry_delay(attempt));
                    sleep(delay).await;
                    attempt += 1;
                }
                status if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
                    if attempt >= MAX_RETRIES {
                        return Err(format!("Webseed server error (HTTP {status})"));
                    }
                    sleep(retry_delay(attempt)).await;
                    attempt += 1;
                }
                status => return Err(format!("Webseed request failed (HTTP {status})")),
            }
        }
    }
}

#[async_trait]
impl FileSource for HttpSource {
    async fn read_range(&self, start: u64, len: usize) -> Result<Bytes, String> {
        if len == 0 {
            return Ok(Bytes::new());
        }
        if start >= self.len || start + len as u64 > self.len {
            return Err("Webseed read is outside the file".into());
        }
        self.fetch(start, len).await
    }
}

async fn read_partial(response: Response, start: u64, len: usize) -> Result<Bytes, String> {
    if let Some(value) = response.headers().get(CONTENT_RANGE) {
        let value = value.to_str().map_err(|_| "Invalid Content-Range header")?;
        let returned_start = value
            .strip_prefix("bytes ")
            .and_then(|value| value.split('-').next())
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| "Invalid Content-Range header".to_string())?;
        if returned_start != start {
            return Err(format!(
                "Webseed returned the wrong range start ({returned_start}, expected {start})"
            ));
        }
    }

    if len > MAX_BODY {
        return Err("Webseed request is unexpectedly large".into());
    }
    if let Some(length) = response.content_length() {
        if length > MAX_BODY as u64 {
            return Err("Webseed response is unexpectedly large".into());
        }
    }

    /* Stream at most `len` bytes: a server without Content-Length must not be
       able to buffer an unbounded body in memory. */
    let mut response = response;
    let mut body = BytesMut::with_capacity(len.min(MAX_BODY));
    while body.len() < len {
        let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("Failed to read webseed response: {}", error.without_url()))?
        else {
            break;
        };
        let need = len - body.len();
        let take = need.min(chunk.len());
        body.put_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    if body.len() < len {
        return Err(format!(
            "Webseed returned {} bytes, expected {len}",
            body.len()
        ));
    }
    Ok(body.freeze())
}

/// Handle a server that ignores the Range header and returns the whole file.
/// The body is streamed so a large file is never buffered in full.
async fn read_ignoring_range(
    mut response: Response,
    start: u64,
    len: usize,
) -> Result<Bytes, String> {
    let mut skipped = 0u64;
    let mut out = BytesMut::with_capacity(len);

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read webseed response: {}", error.without_url()))?
    {
        if out.len() == len {
            break;
        }
        let chunk_len = chunk.len() as u64;
        if skipped + chunk_len <= start {
            skipped += chunk_len;
            continue;
        }

        let offset = start.saturating_sub(skipped) as usize;
        let available = chunk.len().saturating_sub(offset);
        let take = available.min(len - out.len());
        out.put_slice(&chunk[offset..offset + take]);
        skipped += chunk_len;
    }

    if out.len() != len {
        return Err(format!(
            "Webseed returned {} bytes, expected {len}",
            out.len()
        ));
    }
    Ok(out.freeze())
}

fn retry_delay(attempt: usize) -> Duration {
    let millis = 500u64.saturating_mul(1u64 << attempt.min(4));
    Duration::from_millis(millis.min(8_000))
}

fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    let seconds = value.trim().parse::<u64>().ok()?;
    // Match the upstream +1 s safety margin, but never sleep for a test-hostile
    // amount when a server sends an absurd value.
    Some(Duration::from_secs(seconds.saturating_add(1).min(60)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode as AxumStatus};
    use axum::response::{IntoResponse, Response as AxumResponse};
    use axum::routing::get;
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct ServerState {
        body: Arc<Vec<u8>>,
        hits: Arc<AtomicUsize>,
        auth_header: Arc<std::sync::Mutex<Option<String>>>,
        mode: Mode,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Range,
        IgnoreRange,
        RateLimitOnce,
        Unauthorized,
        Unsatisfiable,
    }

    async fn handler(State(state): State<ServerState>, headers: HeaderMap) -> AxumResponse {
        if let Some(auth) = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
        {
            *state.auth_header.lock().unwrap() = Some(auth.to_string());
        }
        if state.mode == Mode::Unauthorized {
            return (AxumStatus::UNAUTHORIZED, "no").into_response();
        }
        if state.mode == Mode::Unsatisfiable {
            return (AxumStatus::RANGE_NOT_SATISFIABLE, "no").into_response();
        }
        if state.mode == Mode::RateLimitOnce {
            let hit = state.hits.fetch_add(1, Ordering::SeqCst);
            if hit == 0 {
                let mut response = (AxumStatus::TOO_MANY_REQUESTS, "slow down").into_response();
                response
                    .headers_mut()
                    .insert(RETRY_AFTER, "0".parse().unwrap());
                return response;
            }
        }

        if state.mode == Mode::IgnoreRange {
            return (AxumStatus::OK, state.body.as_ref().clone()).into_response();
        }

        let range = headers
            .get(RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("bytes="))
            .and_then(|value| value.split_once('-'))
            .unwrap_or(("0", "0"));
        let start: usize = range.0.parse().unwrap_or(0);
        let end: usize = range.1.parse().unwrap_or(0);
        let end = end.min(state.body.len().saturating_sub(1));
        let slice = state.body[start..=end].to_vec();
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", state.body.len())
                .parse()
                .unwrap(),
        );
        (AxumStatus::PARTIAL_CONTENT, headers, slice).into_response()
    }

    async fn spawn_server(state: ServerState) -> String {
        let app = Router::new().route("/file", get(handler)).with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}/file")
    }

    fn body() -> Arc<Vec<u8>> {
        Arc::new((0..100_000).map(|i| (i % 251) as u8).collect())
    }

    fn client() -> Client {
        Client::builder().build().unwrap()
    }

    #[tokio::test]
    async fn fetches_ranges() {
        let body = body();
        let url = spawn_server(ServerState {
            body: Arc::clone(&body),
            hits: Arc::new(AtomicUsize::new(0)),
            auth_header: Arc::new(std::sync::Mutex::new(None)),
            mode: Mode::Range,
        })
        .await;
        let source = HttpSource::new(client(), &url, None, None, body.len() as u64).unwrap();
        let data = source.read_range(1234, 4096).await.unwrap();
        assert_eq!(&data[..], &body[1234..1234 + 4096]);
    }

    #[tokio::test]
    async fn handles_server_ignoring_range() {
        let body = body();
        let url = spawn_server(ServerState {
            body: Arc::clone(&body),
            hits: Arc::new(AtomicUsize::new(0)),
            auth_header: Arc::new(std::sync::Mutex::new(None)),
            mode: Mode::IgnoreRange,
        })
        .await;
        let source = HttpSource::new(client(), &url, None, None, body.len() as u64).unwrap();
        let data = source.read_range(50_000, 2048).await.unwrap();
        assert_eq!(&data[..], &body[50_000..50_000 + 2048]);
    }

    #[tokio::test]
    async fn retries_after_429() {
        let body = body();
        let url = spawn_server(ServerState {
            body: Arc::clone(&body),
            hits: Arc::new(AtomicUsize::new(0)),
            auth_header: Arc::new(std::sync::Mutex::new(None)),
            mode: Mode::RateLimitOnce,
        })
        .await;
        let source = HttpSource::new(client(), &url, None, None, body.len() as u64).unwrap();
        let data = source.read_range(10, 512).await.unwrap();
        assert_eq!(&data[..], &body[10..10 + 512]);
    }

    #[tokio::test]
    async fn reports_bad_status_and_range() {
        let body = body();
        let url = spawn_server(ServerState {
            body: Arc::clone(&body),
            hits: Arc::new(AtomicUsize::new(0)),
            auth_header: Arc::new(std::sync::Mutex::new(None)),
            mode: Mode::Unsatisfiable,
        })
        .await;
        let source = HttpSource::new(client(), &url, None, None, body.len() as u64).unwrap();
        assert!(source.read_range(0, 16).await.is_err());

        let source = HttpSource::new(client(), "file:///tmp/x", None, None, 1)
            .err()
            .unwrap();
        assert!(source.contains("http"));
    }

    #[tokio::test]
    async fn sends_authorization_header() {
        let body = body();
        let auth_header = Arc::new(std::sync::Mutex::new(None));
        let url = spawn_server(ServerState {
            body: Arc::clone(&body),
            hits: Arc::new(AtomicUsize::new(0)),
            auth_header: Arc::clone(&auth_header),
            mode: Mode::Range,
        })
        .await;
        let source = HttpSource::new(
            client(),
            &url,
            Some("Bearer test-token".into()),
            Some(600),
            body.len() as u64,
        )
        .unwrap();
        let data = source.read_range(0, 128).await.unwrap();
        assert_eq!(&data[..], &body[..128]);
        assert_eq!(
            auth_header.lock().unwrap().as_deref(),
            Some("Bearer test-token")
        );
    }
}

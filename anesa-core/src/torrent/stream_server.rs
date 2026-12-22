//! Local HTTP streaming server for torrent files.
//!
//! Replaces the WebTorrent `createServer()` endpoint from
//! `hayase-torrent-client/index.ts`. Differences / hardening:
//! - Binds loopback only (`127.0.0.1:0`).
//! - Every URL contains a random per-session token, so unrelated local apps or
//!   web pages cannot enumerate/download torrent files from the server.
//! - Only files that exist in the torrent metadata are served; the route takes
//!   an infohash + numeric file id, never a filesystem path.
//! - Supports HTTP Range requests (required for seeking in video players).

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures::Stream;
use serde::Deserialize;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::io::ReaderStream;

use super::rqbit::RqbitBackend;
use super::subtitles::TapChunk;
use percent_encoding::percent_decode_str;

/// Bound concurrent stream/attachment responses so a misbehaving local
/// caller cannot exhaust file descriptors or attachment memory.
const MAX_CONCURRENT_STREAMS: usize = 16;

#[derive(Clone)]
struct StreamState {
    backend: Arc<RqbitBackend>,
    token: String,
    stream_slots: Arc<Semaphore>,
}

#[derive(Deserialize)]
struct StreamParams {
    token: String,
    hash: String,
    file_id: usize,
    filename: String,
}

#[derive(Deserialize)]
struct AttachmentParams {
    token: String,
    hash: String,
    file_id: usize,
    att_id: usize,
    filename: String,
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut diff = (a.len() ^ b.len()) as u64;
    let max = a.len().max(b.len());
    for i in 0..max {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as u64;
    }
    diff == 0
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, message.to_string()).into_response()
}

fn parse_range(raw: Option<&HeaderValue>, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(raw) = raw.and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    let Some(spec) = raw.strip_prefix("bytes=") else {
        return Ok(None);
    };
    // Only support a single range, like rqbit/WebTorrent.
    let Some((start, end)) = spec.split_once('-') else {
        return Err(());
    };
    let (start, end) = if start.is_empty() {
        // Suffix range: bytes=-N (always ends at EOF).
        let suffix: u64 = end.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        (len.saturating_sub(suffix), len)
    } else {
        let start: u64 = start.parse().map_err(|_| ())?;
        let end: u64 = if end.is_empty() {
            len
        } else {
            end.parse::<u64>()
                .map_err(|_| ())?
                .saturating_add(1)
                .min(len)
        };
        (start, end)
    };
    if start >= len || end <= start {
        return Err(());
    }
    Ok(Some((start, end)))
}

async fn stream_handler(
    State(state): State<StreamState>,
    Path(params): Path<StreamParams>,
    headers: HeaderMap,
) -> Response {
    if !constant_time_eq(&params.token, &state.token) {
        return error(StatusCode::FORBIDDEN, "Invalid stream token");
    }
    let permit = match state.stream_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "Too many active streams"),
    };

    let filename = percent_decode_str(&params.filename)
        .decode_utf8_lossy()
        .into_owned();

    let (metadata_name, len) = match state.backend.file_meta(&params.hash, params.file_id) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::NOT_FOUND, &e),
    };

    let display_name = if filename.is_empty() || filename == "file" {
        metadata_name
    } else {
        filename
    };

    let mime = mime_guess::from_path(&display_name)
        .first_or_octet_stream()
        .to_string();

    let mut response_headers = HeaderMap::new();
    // MIME types may come from untrusted torrent metadata; never panic on
    // invalid header bytes.
    let mime = mime.replace(['\r', '\n', '\0'], " ");
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Filenames are sanitized for the header (no CR/LF/quote injection).
    let safe_name: String = display_name
        .chars()
        .map(|c| {
            if c == '"' || c == '\\' || c == '\r' || c == '\n' {
                '_'
            } else {
                c
            }
        })
        .collect();
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"{safe_name}\"")) {
        response_headers.insert(header::CONTENT_DISPOSITION, v);
    }

    match parse_range(headers.get(header::RANGE), len) {
        Ok(Some((start, end))) => {
            let to_take = end - start;
            let stream = match state
                .backend
                .open_file_stream(&params.hash, params.file_id, Some((start, end)))
                .await
            {
                Ok(s) => s,
                Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e),
            };
            let stream = TapReader::new(
                stream,
                Arc::clone(&state.backend),
                params.hash.clone(),
                params.file_id,
                start,
                permit,
            );
            state
                .backend
                .ensure_subtitle_extractor(&params.hash, params.file_id);
            response_headers.insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&to_take.to_string()).unwrap(),
            );
            response_headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end - 1, len)).unwrap(),
            );
            let body = Body::from_stream(ReaderStream::with_capacity(stream, 64 * 1024));
            (StatusCode::PARTIAL_CONTENT, response_headers, body).into_response()
        }
        Ok(None) => {
            let stream = match state
                .backend
                .open_file_stream(&params.hash, params.file_id, None)
                .await
            {
                Ok(s) => s,
                Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e),
            };
            let stream = TapReader::new(
                stream,
                Arc::clone(&state.backend),
                params.hash.clone(),
                params.file_id,
                0,
                permit,
            );
            state
                .backend
                .ensure_subtitle_extractor(&params.hash, params.file_id);
            response_headers.insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&len.to_string()).unwrap(),
            );
            let body = Body::from_stream(ReaderStream::with_capacity(stream, 64 * 1024));
            (StatusCode::OK, response_headers, body).into_response()
        }
        Err(()) => {
            response_headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{len}")).unwrap(),
            );
            (StatusCode::RANGE_NOT_SATISFIABLE, response_headers).into_response()
        }
    }
}

async fn attachment_handler(
    State(state): State<StreamState>,
    Path(params): Path<AttachmentParams>,
) -> Response {
    if !constant_time_eq(&params.token, &state.token) {
        return error(StatusCode::FORBIDDEN, "Invalid attachment token");
    }
    let permit = match state.stream_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "Too many active streams"),
    };

    let Some(att) = state
        .backend
        .get_attachment(&params.hash, params.file_id, params.att_id)
        .await
    else {
        return error(StatusCode::NOT_FOUND, "Attachment not found");
    };

    let filename = percent_decode_str(&params.filename)
        .decode_utf8_lossy()
        .into_owned();
    let display_name = if filename.is_empty() || filename == "file" {
        att.name.clone()
    } else {
        filename
    };

    let mut response_headers = HeaderMap::new();
    let mime = if att.mime.is_empty() {
        mime_guess::from_path(&display_name)
            .first_or_octet_stream()
            .to_string()
    } else {
        att.mime
    };
    // MIME types may come from untrusted torrent metadata; never panic on
    // invalid header bytes.
    let mime = mime.replace(['\r', '\n', '\0'], " ");
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let safe_name: String = display_name
        .chars()
        .map(|c| {
            if c == '"' || c == '\\' || c == '\r' || c == '\n' {
                '_'
            } else {
                c
            }
        })
        .collect();
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"{safe_name}\"")) {
        response_headers.insert(header::CONTENT_DISPOSITION, v);
    }
    response_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&att.data.len().to_string()).unwrap(),
    );

    let body = Body::from_stream(PermitBytesStream {
        data: Bytes::from(att.data),
        offset: 0,
        permit: Some(permit),
    });
    (StatusCode::OK, response_headers, body).into_response()
}

/// Yield a buffered attachment while keeping its concurrency permit until the
/// response body is fully sent or dropped.
struct PermitBytesStream {
    data: Bytes,
    offset: usize,
    permit: Option<OwnedSemaphorePermit>,
}

impl Stream for PermitBytesStream {
    type Item = Result<Bytes, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.offset >= self.data.len() {
            self.permit.take();
            return Poll::Ready(None);
        }
        let end = (self.offset + 64 * 1024).min(self.data.len());
        let chunk = self.data.slice(self.offset..end);
        self.offset = end;
        Poll::Ready(Some(Ok(chunk)))
    }
}

/// Reader wrapper that mirrors every byte the player reads into the subtitle tap.
struct TapReader {
    inner: Box<dyn AsyncRead + Send + Unpin>,
    backend: Arc<RqbitBackend>,
    hash: String,
    file_id: usize,
    offset: u64,
    _permit: OwnedSemaphorePermit,
}

impl TapReader {
    fn new(
        inner: Box<dyn AsyncRead + Send + Unpin>,
        backend: Arc<RqbitBackend>,
        hash: String,
        file_id: usize,
        offset: u64,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            inner,
            backend,
            hash,
            file_id,
            offset,
            _permit: permit,
        }
    }
}

impl AsyncRead for TapReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let filled = buf.filled();
                let n = filled.len().saturating_sub(before);
                if n > 0 {
                    this.backend.publish_subtitle_tap(
                        &this.hash,
                        this.file_id,
                        TapChunk {
                            offset: this.offset,
                            data: filled[before..].to_vec(),
                        },
                    );
                    this.offset += n as u64;
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}
pub fn router(backend: Arc<RqbitBackend>, token: String) -> Router {
    let state = StreamState {
        backend,
        token,
        stream_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS)),
    };
    // The loopback server is consumed by Electron's main-process proxy and by
    // Android's native ExoPlayer; neither needs CORS. Deliberately expose no
    // cross-origin read access and only GET/HEAD (axum's get also serves HEAD).
    Router::new()
        .route(
            "/stream/{token}/{hash}/{file_id}/{filename}",
            get(stream_handler),
        )
        .route(
            "/attachment/{token}/{hash}/{file_id}/{att_id}/{filename}",
            get(attachment_handler),
        )
        .with_state(state)
}


#[cfg(test)]
mod tests {
    use super::{constant_time_eq, parse_range};

    #[test]
    fn token_compare_checks_content_and_length() {
        assert!(constant_time_eq("abcdef", "abcdef"));
        assert!(!constant_time_eq("abcdef", "abcdeg"));
        assert!(!constant_time_eq("abcdef", "abcde"));
        assert!(!constant_time_eq("", "a"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn range_parser_bounds_requests() {
        assert_eq!(parse_range(None, 100), Ok(None));
        let raw = axum::http::HeaderValue::from_static("bytes=10-19");
        assert_eq!(parse_range(Some(&raw), 100), Ok(Some((10, 20))));
        let open = axum::http::HeaderValue::from_static("bytes=90-");
        assert_eq!(parse_range(Some(&open), 100), Ok(Some((90, 100))));
        let suffix = axum::http::HeaderValue::from_static("bytes=-15");
        assert_eq!(parse_range(Some(&suffix), 100), Ok(Some((85, 100))));
        let bad = axum::http::HeaderValue::from_static("bytes=200-");
        assert_eq!(parse_range(Some(&bad), 100), Err(()));
    }
}

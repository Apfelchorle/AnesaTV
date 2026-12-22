//! Loopback sidecar for the AnimeTV Electron desktop shell.
//!
//! The sidecar is a child process of Electron. It binds `127.0.0.1:0`,
//! requires a random bearer token on every RPC/SSE request, and prints a
//! single `ANESA_READY {"port":...,"token":"..."}` line to stdout when ready.
//!
//! Endpoints:
//! * `POST /rpc` — `{"id": any, "method": string, "params": object}` returns
//!   `{"id": any, "ok": true, "value": ...}` or `{"id": any, "ok": false, "error": ...}`.
//! * `GET /events` — Server-Sent Events stream of `CoreEvent` JSON objects.

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use anesa_core::{Core, CoreConfig, CoreEvent};

#[derive(Clone)]
struct SidecarState {
    core: Arc<Core>,
    token: String,
}

#[derive(Debug, Deserialize)]
struct RpcRequest {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

struct Args {
    config_dir: PathBuf,
    data_dir: PathBuf,
    download_dir: PathBuf,
    port: u16,
    token: String,
    doh: Option<String>,
}

fn print_help() {
    eprintln!(
        "anesa-sidecar — AnimeTV torrent backend sidecar\n\n\
USAGE:\n  anesa-sidecar --config-dir <DIR> --data-dir <DIR> --download-dir <DIR> [OPTIONS]\n\n\
OPTIONS:\n\
  --config-dir <DIR>     Settings directory (contains settings.json)\n\
  --data-dir <DIR>       Application data directory (library/cache)\n\
  --download-dir <DIR>   Default torrent download directory\n\
  --port <PORT>          Loopback port to bind (default 0 = ephemeral)\n\
  --token <TOKEN>        Bearer token (default: $ANESA_SIDECAR_TOKEN or random)\n\
  --doh <URL>            DNS-over-HTTPS endpoint\n\
  --help                 Show this help\n\
  --version              Print version"
    );
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut config_dir: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut download_dir: Option<PathBuf> = None;
    let mut port: u16 = 0;
    let mut token: Option<String> = std::env::var("ANESA_SIDECAR_TOKEN")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let mut doh: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print_help();
                return Ok(None);
            }
            "--version" | "-V" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--config-dir" => {
                let value = args.next().ok_or("--config-dir requires a value")?;
                config_dir = Some(PathBuf::from(value));
            }
            "--data-dir" => {
                let value = args.next().ok_or("--data-dir requires a value")?;
                data_dir = Some(PathBuf::from(value));
            }
            "--download-dir" => {
                let value = args.next().ok_or("--download-dir requires a value")?;
                download_dir = Some(PathBuf::from(value));
            }
            "--port" => {
                let value = args.next().ok_or("--port requires a value")?;
                port = value.parse().map_err(|_| "invalid --port value")?;
            }
            "--token" => {
                let value = args.next().ok_or("--token requires a value")?;
                if !value.trim().is_empty() {
                    token = Some(value);
                }
            }
            "--doh" => {
                let value = args.next().ok_or("--doh requires a value")?;
                if !value.trim().is_empty() {
                    doh = Some(value);
                }
            }
            other => {
                if let Some(value) = other.strip_prefix("--config-dir=") {
                    config_dir = Some(PathBuf::from(value));
                } else if let Some(value) = other.strip_prefix("--data-dir=") {
                    data_dir = Some(PathBuf::from(value));
                } else if let Some(value) = other.strip_prefix("--download-dir=") {
                    download_dir = Some(PathBuf::from(value));
                } else if let Some(value) = other.strip_prefix("--port=") {
                    port = value.parse().map_err(|_| "invalid --port value")?;
                } else if let Some(value) = other.strip_prefix("--token=") {
                    if !value.trim().is_empty() {
                        token = Some(value.to_string());
                    }
                } else if let Some(value) = other.strip_prefix("--doh=") {
                    if !value.trim().is_empty() {
                        doh = Some(value.to_string());
                    }
                } else {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
    }

    let config_dir = config_dir.ok_or("--config-dir is required")?;
    let data_dir = data_dir.ok_or("--data-dir is required")?;
    let download_dir = download_dir.ok_or("--download-dir is required")?;
    let token = token.unwrap_or_else(random_token);
    if token.len() < 16 {
        return Err("sidecar token must be at least 16 characters".into());
    }

    Ok(Some(Args {
        config_dir,
        data_dir,
        download_dir,
        port,
        token,
        doh,
    }))
}

fn random_token() -> String {
    use std::fmt::Write as _;
    let bytes: [u8; 24] = rand::random();
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    token
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max = a.len().max(b.len());
    for index in 0..max {
        let x = a.get(index).copied().unwrap_or(0);
        let y = b.get(index).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(supplied) = value.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(supplied.as_bytes(), token.as_bytes())
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

async fn rpc_handler(
    State(state): State<SidecarState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorized(&headers, &state.token) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "ok": false, "error": "unauthorized" }),
        );
    }

    let request: RpcRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({ "ok": false, "error": format!("invalid request JSON: {error}") }),
            );
        }
    };

    match state.core.dispatch(&request.method, request.params).await {
        Ok(value) => json_response(
            StatusCode::OK,
            json!({ "id": request.id, "ok": true, "value": value }),
        ),
        Err(error) => json_response(
            StatusCode::OK,
            json!({ "id": request.id, "ok": false, "error": error }),
        ),
    }
}

fn event_stream(
    rx: broadcast::Receiver<CoreEvent>,
) -> impl Stream<Item = Result<Event, std::convert::Infallible>> {
    futures::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let data = serde_json::to_string(&event).unwrap_or_else(|_| "{}".into());
                    return Some((Ok(Event::default().data(data)), rx));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
}

async fn events_handler(State(state): State<SidecarState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.token) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "ok": false, "error": "unauthorized" }),
        );
    }
    let rx = state.core.subscribe();
    let stream = event_stream(rx);
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn health_handler() -> Response {
    json_response(StatusCode::OK, json!({ "ok": true, "service": "anesa-sidecar" }))
}

fn app(state: SidecarState) -> Router {
    Router::new()
        .route("/rpc", post(rpc_handler))
        .route("/events", get(events_handler))
        .route("/health", get(health_handler))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(state)
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return,
        Err(error) => {
            eprintln!("anesa-sidecar: {error}");
            std::process::exit(2);
        }
    };

    let core = match Core::start(CoreConfig {
        config_dir: args.config_dir,
        data_dir: args.data_dir,
        download_dir: args.download_dir,
        doh: args.doh,
    })
    .await
    {
        Ok(core) => core,
        Err(error) => {
            eprintln!("anesa-sidecar: failed to start core: {error}");
            std::process::exit(1);
        }
    };

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, args.port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("anesa-sidecar: failed to bind {addr}: {error}");
            std::process::exit(1);
        }
    };
    let port = match listener.local_addr() {
        Ok(local) => local.port(),
        Err(error) => {
            eprintln!("anesa-sidecar: failed to read bound port: {error}");
            std::process::exit(1);
        }
    };

    let state = SidecarState {
        core,
        token: args.token.clone(),
    };

    // Write the ready line before serving so Electron can connect immediately.
    println!(
        "ANESA_READY {}",
        json!({ "port": port, "token": args.token })
    );
    let _ = std::io::stdout().flush();

    let server = axum::serve(listener, app(state)).with_graceful_shutdown(shutdown_signal());
    if let Err(error) = server.await {
        eprintln!("anesa-sidecar: server stopped: {error}");
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

// Keep unused import warning away on non-test builds.
#[allow(dead_code)]
fn _assert_stream_ext(_: &dyn Fn() -> Box<dyn Stream<Item = ()> + Unpin>) {}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn constant_time_eq_checks_content_and_length() {
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"secret-token", b"secret-token\0"));
        assert!(!constant_time_eq(b"", b"\0"));
        assert!(!constant_time_eq(b"short", b"much-longer"));
        assert!(constant_time_eq(b"", b""));
    }
}

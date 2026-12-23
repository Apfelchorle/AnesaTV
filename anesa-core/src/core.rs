//! Transport-agnostic facade over the Anesa backend.
//!
//! `Core` owns the persisted settings, DoH-aware HTTP clients, the `librqbit`
//! torrent backend and an event broadcast channel. Android (JNI) and the
//! Electron sidecar both talk to it through the same JSON dispatch method, so
//! the command contract and validation live in one place.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use url::Url;

use crate::discover;
use crate::events::EVENT_TORRENT_SUBTITLE;
use crate::matching::{self, MatchQuery};
use crate::net::NetState;
use crate::security::{
    validate_download_dir, validate_infohash, validate_proxy_fetch_url,
    validate_remote_fetch_url, validate_torrent_identifier,
};
use crate::settings::SettingsState;
use crate::torrent::{
    start_rqbit, ClientSettings, SubtitleCue, SubtitleSubscription, TorrentBackend, TorrentSource,
    TorrentState,
};

/// Emitted when `torrent_download_progress` is invoked.
pub const EVENT_DOWNLOAD_PROGRESS: &str = "torrent://download-progress";

/// A backend event forwarded to UI layers (Android WebView, Electron renderer).
#[derive(Debug, Clone, Serialize)]
pub struct CoreEvent {
    pub event: String,
    pub payload: Value,
}

/// Directories required to start the core.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// Persistent settings directory (`settings.json` lives here).
    pub config_dir: PathBuf,
    /// Application data directory (torrent library/cache live under here).
    pub data_dir: PathBuf,
    /// Default download directory; overridden by a valid persisted `torrent_path`.
    pub download_dir: PathBuf,
    /// Initial DoH endpoint. When `None`, the persisted setting is used.
    pub doh: Option<String>,
}

impl CoreConfig {
    pub fn new(
        config_dir: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        download_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            config_dir: config_dir.into(),
            data_dir: data_dir.into(),
            download_dir: download_dir.into(),
            doh: None,
        }
    }
}

pub struct Core {
    settings: SettingsState,
    net: NetState,
    torrent: TorrentState,
    events: broadcast::Sender<CoreEvent>,
    engine_available: bool,
    default_download_dir: PathBuf,
}

impl Core {
    /// Start the backend. If the torrent engine fails to initialise, the core
    /// stays usable with the degraded stub backend (matching Anesa) and
    /// [`Core::engine_available`] reports `false`.
    pub async fn start(config: CoreConfig) -> Result<Arc<Self>, String> {
        std::fs::create_dir_all(&config.config_dir)
            .map_err(|e| format!("Failed to create config directory: {e}"))?;
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|e| format!("Failed to create data directory: {e}"))?;

        let settings = SettingsState::load(config.config_dir.join("settings.json"));
        let snapshot = settings.get();

        let mut download_dir = config.download_dir;
        if let Some(configured) = snapshot
            .torrent_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
        {
            if configured.is_absolute() && configured.is_dir() {
                download_dir = configured;
            }
        }
        if !download_dir.is_absolute() {
            return Err("Download directory must be an absolute path".into());
        }
        std::fs::create_dir_all(&download_dir)
            .map_err(|e| format!("Failed to create download directory: {e}"))?;

        let doh = config.doh.or_else(|| snapshot.doh.clone());
        let net = match NetState::new(doh.as_deref()) {
            Ok(net) => net,
            Err(error) => {
                log::warn!("Failed to configure DoH ({error}); falling back to system DNS");
                NetState::new(None)?
            }
        };

        let torrent_data_dir = config.data_dir.join("torrent");
        let library_path = torrent_data_dir.join("library.json");
        let cache_dir = torrent_data_dir.join("cache");

        let (torrent, engine_available) = match start_rqbit(
            snapshot.torrent_settings.clone(),
            download_dir.clone(),
            library_path,
            cache_dir,
            net.handle(),
        )
        .await
        {
            Ok(backend) => {
                log::info!("Torrent engine started");
                (TorrentState::new(backend), true)
            }
            Err(error) => {
                log::error!("Failed to start torrent engine, using degraded stub: {error}");
                (TorrentState::default(), false)
            }
        };

        let (events, _) = broadcast::channel(1024);
        Ok(Arc::new(Self {
            settings,
            net,
            torrent,
            events,
            engine_available,
            default_download_dir: download_dir,
        }))
    }

    /// Whether the real `librqbit` engine started (false means degraded stub).
    pub fn engine_available(&self) -> bool {
        self.engine_available
    }

    /// Subscribe to backend events (subtitle cues, progress, ...).
    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.events.subscribe()
    }

    /// Send a synthetic event to subscribers (used by transport adapters).
    pub fn publish_event(&self, event: &str, payload: Value) {
        let _ = self.events.send(CoreEvent {
            event: event.to_string(),
            payload,
        });
    }

    fn backend(&self) -> Arc<dyn TorrentBackend> {
        self.torrent.backend()
    }

    fn emit(&self, event: &str, payload: Value) {
        let _ = self.events.send(CoreEvent {
            event: event.to_string(),
            payload,
        });
    }

    /// Dispatch a JSON command. `params` must be an object (or null for
    /// argument-less methods). Returns the JSON value on success.
    pub async fn dispatch(&self, method: &str, params: Value) -> Result<Value, String> {
        let params = if params.is_null() { json!({}) } else { params };
        if !params.is_object() {
            return Err("Command parameters must be a JSON object".into());
        }

        match method {
            "version" => Ok(json!(env!("CARGO_PKG_VERSION"))),
            "status" => {
                let stream_port = self.torrent.backend().stream_port();
                let download_dir = self
                    .settings
                    .get()
                    .torrent_path
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| self.default_download_dir.to_string_lossy().into_owned());
                to_json(json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "engine": self.engine_available,
                    "streamPort": stream_port,
                    "downloadDir": download_dir,
                }))
            }
            "get_settings" => to_json(self.settings.get()),
            "update_settings" => {
                let raw = params
                    .get("settings")
                    .cloned()
                    .unwrap_or_else(|| params.clone());
                let settings: ClientSettings = serde_json::from_value(raw)
                    .map_err(|e| format!("Invalid torrent settings: {e}"))?;
                if !settings.nzb_domain.trim().is_empty() || !settings.nzb_login.trim().is_empty() {
                    log::warn!("NZB settings are stored but NZB support is not implemented");
                }
                self.torrent.backend().update_settings(&settings).await?;
                let updated = self
                    .settings
                    .update(|s| s.torrent_settings = settings.clone());
                to_json(updated)
            }
            "set_doh" => {
                let dns = opt_str(&params, &["dns"])?.unwrap_or_default();
                let trimmed = dns.trim();
                let doh = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                if let Some(endpoint) = doh.as_deref() {
                    if !endpoint.starts_with("https://") {
                        return Err("DoH endpoint must use https".into());
                    }
                    crate::security::validate_remote_fetch_url(endpoint)?;
                }
                self.net.set_doh(doh.as_deref())?;
                let updated = self.settings.update(|s| s.doh = doh.clone());
                to_json(updated)
            }
            "enable_cors" => {
                let urls = str_list(&params, &["urls"], false)?;
                let added = self.net.cors().add_urls(&urls)?;
                to_json(added)
            }
            "set_download_dir" => {
                let raw = req_str(&params, &["path"])?;
                let validated = validate_download_dir(&raw)?;
                let path_str = validated.to_string_lossy().into_owned();
                self.torrent
                    .backend()
                    .set_download_dir(&path_str)
                    .await?;
                let updated = self
                    .settings
                    .update(|s| s.torrent_path = Some(path_str.clone()));
                to_json(updated)
            }
            "add_torrent" => {
                let id = params
                    .get("id")
                    .ok_or_else(|| "Missing torrent identifier".to_string())?;
                let mut source = TorrentSource::from_json(id)?;
                if let TorrentSource::Url(url) = &source {
                    if url.starts_with("magnet:?") {
                        validate_torrent_identifier(url)?;
                    } else if url.starts_with("http://") || url.starts_with("https://") {
                        /* Fetch .torrent URLs ourselves: librqbit's internal
                           HTTP client bypasses the public-IP resolver. */
                        source = TorrentSource::Bytes(fetch_torrent_bytes(&self.net, url).await?);
                    } else {
                        validate_torrent_identifier(url)?;
                    }
                }
                let media_id = opt_i64(&params, &["media_id", "mediaId"])?.unwrap_or(0);
                let episode = opt_i64(&params, &["episode"])?.unwrap_or(0);
                let background =
                    opt_bool(&params, &["background"])?.unwrap_or(false);
                let files = self
                    .torrent
                    .backend()
                    .add_torrent(source, media_id, episode, background)
                    .await?;
                to_json(files)
            }
            "torrent_active" => to_json(self.backend().active_torrents().await?),
            "torrent_info" => {
                let hash = req_hash(&params)?;
                to_json(self.backend().torrent_info(&hash).await?)
            }
            "torrent_file_info" => {
                let hash = req_hash(&params)?;
                to_json(self.backend().file_info(&hash).await?)
            }
            "torrent_peer_info" => {
                let hash = req_hash(&params)?;
                to_json(self.backend().peer_info(&hash).await?)
            }
            "torrent_trackers" => {
                let hash = req_hash(&params)?;
                to_json(self.backend().trackers(&hash).await?)
            }
            "torrent_protocol_status" => {
                let hash = req_hash(&params)?;
                to_json(self.backend().protocol_status(&hash).await?)
            }
            "torrent_library" => to_json(self.backend().library().await?),
            "torrent_cached" => to_json(self.backend().cached_torrents().await?),
            "torrent_rescan" => {
                let hashes = checked_hashes(&params)?;
                self.backend().rescan_torrents(&hashes).await?;
                Ok(Value::Null)
            }
            "torrent_delete" => {
                let hashes = checked_hashes(&params)?;
                self.backend().delete_torrents(&hashes).await?;
                Ok(Value::Null)
            }
            "torrent_remove_background" => {
                let hashes = checked_hashes(&params)?;
                self.backend().remove_background_torrents(&hashes).await?;
                Ok(Value::Null)
            }
            "torrent_check_available_space" => {
                let path = opt_str(&params, &["path"])?;
                if let Some(ref p) = path {
                    validate_download_dir(p)?;
                }
                let available = self
                    .backend()
                    .check_available_space(path.as_deref())
                    .await?;
                to_json(available)
            }
            "torrent_check_incoming_connections" => {
                let port = opt_u64(&params, &["port"])?.unwrap_or(0);
                let port = u16::try_from(port).map_err(|_| "Invalid port".to_string())?;
                to_json(self.backend().check_incoming_connections(port).await?)
            }
            "torrent_create_nzb" => {
                let hash = req_hash(&params)?;
                let url = req_str(&params, &["url"])?;
                validate_remote_fetch_url(&url)?;
                self.backend().create_nzb(&hash, &url).await?;
                Ok(Value::Null)
            }
            "torrent_create_http_webseed" => {
                let hash = req_hash(&params)?;
                let url = req_str(&params, &["url"])?;
                validate_remote_fetch_url(&url)?;
                let authorization = opt_str(&params, &["authorization"])?;
                let file_index = opt_usize(&params, &["file_index", "fileIndex"])?;
                let rate_limit = opt_u64(&params, &["rate_limit", "rateLimit"])?;
                self.backend()
                    .create_http_webseed(
                        &hash,
                        &url,
                        authorization.as_deref(),
                        file_index,
                        rate_limit,
                    )
                    .await?;
                Ok(Value::Null)
            }
            "torrent_attachments" => {
                let hash = req_hash(&params)?;
                let id = req_usize(&params, &["id"])?;
                to_json(self.backend().attachments(&hash, id).await?)
            }
            "torrent_tracks" => {
                let hash = req_hash(&params)?;
                let id = req_usize(&params, &["id"])?;
                to_json(self.backend().tracks(&hash, id).await?)
            }
            "torrent_chapters" => {
                let hash = req_hash(&params)?;
                let id = req_usize(&params, &["id"])?;
                to_json(self.backend().chapters(&hash, id).await?)
            }
            "torrent_subtitles" => {
                let hash = req_hash(&params)?;
                let id = req_usize(&params, &["id"])?;
                let backend = self.backend();
                let events = self.events.clone();
                tokio::spawn(async move {
                    stream_embedded_subtitles(events, backend, hash, id).await;
                });
                Ok(Value::Null)
            }
            "torrent_update_peer_counts" => {
                let hashes = checked_hashes(&params)?;
                to_json(self.backend().update_peer_counts(&hashes).await?)
            }
            "torrent_download_progress" => {
                let raw = opt_f64(&params, &["percent"])?.unwrap_or(0.0);
                let percent = if raw.is_finite() {
                    raw.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                self.emit(EVENT_DOWNLOAD_PROGRESS, json!({ "percent": percent }));
                Ok(Value::Null)
            }
            "discover_search" => {
                let query = req_str(&params, &["query"])?;
                let source = opt_str(&params, &["source"])?.unwrap_or_else(|| "all".into());
                let limit = opt_usize(&params, &["limit"])?.unwrap_or(25);
                let clients = self.net.clients();
                let results = discover::search(&clients.proxy, &source, &query, limit).await?;
                to_json(results)
            }
            "discover_match" => {
                let titles = str_list(&params, &["titles"], true)?;
                if titles.is_empty() || !titles.iter().any(|title| title.trim().len() >= 3) {
                    return Err("No usable titles".into());
                }
                if titles.len() > MAX_MATCH_TITLES {
                    return Err("Too many titles".into());
                }
                if titles.iter().any(|title| title.len() > MAX_MATCH_TITLE_LEN) {
                    return Err("Title is too long".into());
                }
                let episode = opt_u32(&params, &["episode"])?.unwrap_or(1);
                let episode_count =
                    opt_u32(&params, &["episode_count", "episodeCount"])?.unwrap_or(0);
                let year = opt_u32(&params, &["year"])?.unwrap_or(0);
                let quality = opt_u32(&params, &["quality"])?.unwrap_or(0);
                if ![0, 360, 480, 720, 1080, 2160].contains(&quality) {
                    return Err("Invalid quality".into());
                }
                let format = opt_str(&params, &["format"])?.unwrap_or_default();
                let limit = opt_usize(&params, &["limit"])?.unwrap_or(10).clamp(1, 30);
                let clients = self.net.clients();
                let results = matching::search(
                    &clients.proxy,
                    &MatchQuery {
                        titles,
                        episode,
                        episode_count,
                        year,
                        format,
                        quality,
                        limit,
                    },
                )
                .await?;
                to_json(results)
            }
            "proxy_fetch" => {
                let raw_url = req_str(&params, &["url"])?;
                let url = validate_proxy_fetch_url(&raw_url)?;
                let method = proxy_method(&params)?;
                let headers = proxy_request_headers(params.get("headers"))?;
                let body = opt_str(&params, &["body"])?.unwrap_or_default();
                if body.len() > MAX_PROXY_REQUEST_BODY {
                    return Err("Proxy request body is too large".into());
                }
                if !body.is_empty() && method != Method::POST {
                    return Err("Only POST requests may include a body".into());
                }
                let clients = self.net.clients();
                let response = proxy_fetch(&clients.proxy, url, method, headers, body).await?;
                to_json(response)
            }
            other => Err(format!("Unknown method: {other}")),
        }
    }
}

async fn stream_embedded_subtitles(
    events: broadcast::Sender<CoreEvent>,
    backend: Arc<dyn TorrentBackend>,
    hash: String,
    id: usize,
) {
    let subscription: SubtitleSubscription = match backend.subtitle_stream(&hash, id).await {
        Ok(subscription) => subscription,
        Err(error) => {
            log::debug!("torrent_subtitles: {error}");
            return;
        }
    };
    let SubtitleSubscription { cues, mut receiver } = subscription;

    for cue in cues {
        emit_subtitle_cue(&events, &hash, id, cue);
    }
    loop {
        match receiver.recv().await {
            Ok(cue) => emit_subtitle_cue(&events, &hash, id, cue),
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    let _ = backend;
}

fn emit_subtitle_cue(
    events: &broadcast::Sender<CoreEvent>,
    hash: &str,
    id: usize,
    cue: SubtitleCue,
) {
    let payload = json!({
        "hash": hash,
        "id": id,
        "subtitle": {
            "text": cue.text,
            "time": cue.time,
            "duration": cue.duration,
        },
        "trackNumber": cue.track_number,
    });
    let _ = events.send(CoreEvent {
        event: EVENT_TORRENT_SUBTITLE.to_string(),
        payload,
    });
}

/// Torrent matching input bounds.
const MAX_MATCH_TITLES: usize = 12;
const MAX_MATCH_TITLE_LEN: usize = 200;

/// Renderer metadata/image proxy limits.
const MAX_PROXY_REQUEST_BODY: usize = 1024 * 1024;
const MAX_PROXY_RESPONSE_BODY: usize = 16 * 1024 * 1024;
const MAX_PROXY_REDIRECTS: usize = 5;
const MAX_PROXY_HEADER_BYTES: usize = 8 * 1024;

/// Request headers the renderer may forward through the metadata proxy.
const PROXY_REQUEST_HEADERS: &[&str] = &[
    "accept",
    "content-type",
    "authorization",
    "x-mal-client-id",
];

/// Response headers returned to the renderer; everything else is dropped.
const PROXY_RESPONSE_HEADERS: &[&str] =
    &["content-type", "cache-control", "etag", "last-modified"];

#[derive(Debug, Serialize)]
struct ProxyFetchResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    #[serde(rename = "bodyBase64")]
    body_base64: String,
}

fn proxy_method(params: &Value) -> Result<Method, String> {
    let raw = opt_str(params, &["method"])?.unwrap_or_else(|| "GET".into());
    match raw.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "HEAD" => Ok(Method::HEAD),
        other => Err(format!("Unsupported proxy method: {other}")),
    }
}

/// Keep only the metadata headers the UI legitimately needs, dropping
/// cookies, origin/referer, custom transport headers and anything unknown.
fn proxy_request_headers(raw: Option<&Value>) -> Result<Vec<(HeaderName, HeaderValue)>, String> {
    let Some(value) = raw else {
        return Ok(Vec::new());
    };
    let object = value
        .as_object()
        .ok_or_else(|| "Invalid proxy headers".to_string())?;
    let mut selected = BTreeMap::new();
    let mut total = 0usize;
    for (name, value) in object {
        let name = name.to_ascii_lowercase();
        if !PROXY_REQUEST_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let text = value
            .as_str()
            .ok_or_else(|| format!("Invalid proxy header: {name}"))?;
        if text.contains('\r') || text.contains('\n') {
            return Err("Invalid proxy header value".into());
        }
        total += name.len() + text.len();
        if total > MAX_PROXY_HEADER_BYTES {
            return Err("Proxy headers are too large".into());
        }
        selected.insert(name, text.to_string());
    }
    let mut headers = Vec::with_capacity(selected.len());
    for (name, value) in selected {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "Invalid proxy header name".to_string())?;
        let header_value =
            HeaderValue::from_str(&value).map_err(|_| "Invalid proxy header value".to_string())?;
        headers.push((header_name, header_value));
    }
    Ok(headers)
}

/// Fetch one allowlisted URL for the renderer, following redirects manually
/// so every hop is revalidated. Returns a binary-safe response.
async fn proxy_fetch(
    client: &reqwest::Client,
    mut url: Url,
    mut method: Method,
    mut headers: Vec<(HeaderName, HeaderValue)>,
    body: String,
) -> Result<ProxyFetchResponse, String> {
    let mut body = if body.is_empty() { None } else { Some(body) };
    for _ in 0..=MAX_PROXY_REDIRECTS {
        let mut request = client.request(method.clone(), url.clone());
        for (name, value) in &headers {
            request = request.header(name.clone(), value.clone());
        }
        if let Some(data) = body.as_ref() {
            request = request.body(data.clone());
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("Proxy fetch failed: {error}"))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "Redirect without Location".to_string())?;
            let previous_host = url.host_str().map(str::to_string);
            url = url
                .join(location)
                .map_err(|error| format!("Invalid redirect: {error}"))?;
            url = validate_proxy_fetch_url(url.as_str())?;
            // Never carry credentials or a request body to a different host.
            if url.host_str() != previous_host.as_deref() {
                headers.retain(|(name, _)| *name == reqwest::header::ACCEPT);
                body = None;
            }
            // Browser semantics: 303 becomes GET (HEAD stays HEAD), and
            // 301/302 turn POST into a bodiless GET.
            if status == StatusCode::SEE_OTHER {
                if method != Method::HEAD {
                    method = Method::GET;
                }
                body = None;
            } else if matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND)
                && method == Method::POST
            {
                method = Method::GET;
                body = None;
            }
            continue;
        }
        let mut out_headers = BTreeMap::new();
        for name in PROXY_RESPONSE_HEADERS {
            if let Some(value) = response.headers().get(*name) {
                if let Ok(text) = value.to_str() {
                    out_headers.insert((*name).to_string(), text.to_string());
                }
            }
        }
        if let Some(length) = response.content_length() {
            if length > MAX_PROXY_RESPONSE_BODY as u64 {
                return Err("Proxy response is too large".into());
            }
        }
        let mut response = response;
        let mut collected = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("Failed to read proxy response: {error}"))?
        {
            if collected.len() + chunk.len() > MAX_PROXY_RESPONSE_BODY {
                return Err("Proxy response is too large".into());
            }
            collected.extend_from_slice(&chunk);
        }
        let body_base64 = base64::engine::general_purpose::STANDARD.encode(&collected);
        return Ok(ProxyFetchResponse {
            status: status.as_u16(),
            headers: out_headers,
            body_base64,
        });
    }
    Err("Too many redirects".into())
}

/// Upper bound for a `.torrent` file fetched over HTTP.
const MAX_TORRENT_FILE: usize = 32 * 1024 * 1024;

/// Fetch a remote `.torrent` through the public-IP-filtered client, validating
/// every redirect hop, and return its bytes.
async fn fetch_torrent_bytes(net: &NetState, raw: &str) -> Result<Vec<u8>, String> {
    let clients = net.clients();
    let mut url = validate_remote_fetch_url(raw)?;
    for _ in 0..5 {
        let response = clients
            .proxy
            .get(url.clone())
            .send()
            .await
            .map_err(|error| format!("Failed to fetch torrent: {error}"))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "Redirect without Location".to_string())?;
            url = url
                .join(location)
                .map_err(|error| format!("Invalid redirect: {error}"))?;
            url = validate_remote_fetch_url(url.as_str())?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("Torrent download failed: HTTP {status}"));
        }
        if let Some(length) = response.content_length() {
            if length > MAX_TORRENT_FILE as u64 {
                return Err("Torrent file is too large".into());
            }
        }
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("Failed to read torrent: {error}"))?
        {
            if body.len() + chunk.len() > MAX_TORRENT_FILE {
                return Err("Torrent file is too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        if body.is_empty() {
            return Err("Torrent file is empty".into());
        }
        return Ok(body);
    }
    Err("Too many redirects".into())
}

fn to_json<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| format!("Failed to encode response: {e}"))
}

fn field<'a>(params: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| params.get(*name))
}

fn req_str(params: &Value, names: &[&str]) -> Result<String, String> {
    field(params, names)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("Missing or invalid {}", names[0]))
}

fn opt_str(params: &Value, names: &[&str]) -> Result<Option<String>, String> {
    match field(params, names) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("Invalid {}", names[0])),
    }
}

fn opt_i64(params: &Value, names: &[&str]) -> Result<Option<i64>, String> {
    match field(params, names) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|v| i64::try_from(v).ok()))
            .map(Some)
            .ok_or_else(|| format!("Invalid {}", names[0])),
        Some(_) => Err(format!("Invalid {}", names[0])),
    }
}

fn opt_u64(params: &Value, names: &[&str]) -> Result<Option<u64>, String> {
    match field(params, names) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("Invalid {}", names[0])),
        Some(_) => Err(format!("Invalid {}", names[0])),
    }
}

fn opt_usize(params: &Value, names: &[&str]) -> Result<Option<usize>, String> {
    match opt_u64(params, names)? {
        None => Ok(None),
        Some(value) => usize::try_from(value)
            .map(Some)
            .map_err(|_| format!("Invalid {}", names[0])),
    }
}

fn req_usize(params: &Value, names: &[&str]) -> Result<usize, String> {
    opt_usize(params, names)?.ok_or_else(|| format!("Missing {}", names[0]))
}

fn opt_u32(params: &Value, names: &[&str]) -> Result<Option<u32>, String> {
    match opt_u64(params, names)? {
        None => Ok(None),
        Some(value) => u32::try_from(value)
            .map(Some)
            .map_err(|_| format!("Invalid {}", names[0])),
    }
}

fn opt_bool(params: &Value, names: &[&str]) -> Result<Option<bool>, String> {
    match field(params, names) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("Invalid {}", names[0])),
    }
}

fn opt_f64(params: &Value, names: &[&str]) -> Result<Option<f64>, String> {
    match field(params, names) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("Invalid {}", names[0])),
        Some(_) => Err(format!("Invalid {}", names[0])),
    }
}

fn str_list(params: &Value, names: &[&str], required: bool) -> Result<Vec<String>, String> {
    match field(params, names) {
        None | Some(Value::Null) if !required => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("Invalid entry in {}", names[0]))
            })
            .collect(),
        _ => Err(format!("Missing or invalid {}", names[0])),
    }
}

fn req_hash(params: &Value) -> Result<String, String> {
    let hash = req_str(params, &["hash"])?;
    validate_infohash(&hash)?;
    Ok(hash)
}

fn checked_hashes(params: &Value) -> Result<Vec<String>, String> {
    let hashes = str_list(params, &["hashes"], false)?;
    for hash in &hashes {
        validate_infohash(hash)?;
    }
    Ok(hashes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dirs(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "anesa-core-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = root.join("config");
        let data = root.join("data");
        let downloads = root.join("downloads");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&downloads).unwrap();
        (config, data, downloads)
    }

    #[tokio::test]
    async fn argument_validation_rejects_bad_input() {
        let (config, data, downloads) = test_dirs("validation");
        let core = match Core::start(CoreConfig::new(&config, &data, &downloads)).await {
            Ok(core) => core,
            Err(error) => {
                // Some sandboxed test environments cannot bind sockets.
                eprintln!("skipping core test: {error}");
                return;
            }
        };

        assert!(core.dispatch("get_settings", json!({})).await.is_ok());
        assert!(core.dispatch("nope", json!({})).await.is_err());
        assert!(core.dispatch("torrent_info", json!({})).await.is_err());
        assert!(
            core.dispatch("torrent_info", json!({ "hash": "not-a-hash" }))
                .await
                .is_err()
        );
        assert!(
            core.dispatch("torrent_delete", json!({ "hashes": ["zz"] }))
                .await
                .is_err()
        );
        assert!(
            core.dispatch("torrent_create_http_webseed", json!({
                "hash": "0123456789abcdef0123456789abcdef01234567",
                "url": "http://127.0.0.1/seed"
            }))
            .await
            .is_err()
        );
        assert!(
            core.dispatch("set_doh", json!({ "dns": "not a url" }))
                .await
                .is_err()
        );
        assert!(
            core.dispatch("discover_search", json!({ "query": "  " }))
                .await
                .is_err()
        );
        // discover_match rejects incomplete/invalid queries before searching.
        assert!(core.dispatch("discover_match", json!({})).await.is_err());
        assert!(core
            .dispatch("discover_match", json!({ "titles": [] }))
            .await
            .is_err());
        assert!(core
            .dispatch("discover_match", json!({ "titles": ["x"] }))
            .await
            .is_err());
        assert!(core
            .dispatch(
                "discover_match",
                json!({ "titles": ["Frieren"], "quality": 123 })
            )
            .await
            .is_err());
        // proxy_fetch rejects bad targets/methods before any network access.
        assert!(core
            .dispatch("proxy_fetch", json!({ "url": "http://graphql.anilist.co/" }))
            .await
            .is_err());
        assert!(core
            .dispatch("proxy_fetch", json!({ "url": "https://example.com/" }))
            .await
            .is_err());
        assert!(core
            .dispatch(
                "proxy_fetch",
                json!({ "url": "https://graphql.anilist.co/", "method": "PUT" })
            )
            .await
            .is_err());
        assert!(core
            .dispatch(
                "proxy_fetch",
                json!({ "url": "https://graphql.anilist.co/", "body": "x" })
            )
            .await
            .is_err());
        assert!(core
            .dispatch("proxy_fetch", json!({
                "url": "https://graphql.anilist.co/",
                "method": "POST",
                "body": "x".repeat(MAX_PROXY_REQUEST_BODY + 1)
            }))
            .await
            .is_err());
        assert!(core
            .dispatch("set_download_dir", json!({ "path": "relative" }))
            .await
            .is_err());
        assert!(core
            .dispatch("torrent_create_nzb", json!({
                "hash": "0123456789abcdef0123456789abcdef01234567",
                "url": "http://10.0.0.1/file.nzb"
            }))
            .await
            .is_err());

        let _ = core
            .dispatch("torrent_download_progress", json!({ "percent": 0.5 }))
            .await;
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }

    #[tokio::test]
    async fn settings_roundtrip_and_status() {
        let (config, data, downloads) = test_dirs("settings");
        let core = match Core::start(CoreConfig::new(&config, &data, &downloads)).await {
            Ok(core) => core,
            Err(_) => return,
        };
        let value = core.dispatch("update_settings", json!({
            "settings": {
                "torrentSpeed": 12.5,
                "maxConns": 30,
                "torrentDht": true,
                "nzbDomain": ""
            }
        })).await.unwrap();
        assert_eq!(value["torrentSettings"]["torrentSpeed"], 12.5);
        let settings = core.dispatch("get_settings", json!({})).await.unwrap();
        assert_eq!(settings["torrentSettings"]["maxConns"], 30);
        assert!(settings["torrentSettings"]["torrentDht"].as_bool().unwrap());

        let status = core.dispatch("status", json!({})).await.unwrap();
        assert!(status["engine"].is_boolean());

        // Persisted settings survive a restart.
        drop(core);
        let core2 = Core::start(CoreConfig::new(&config, &data, &downloads))
            .await
            .unwrap();
        let settings2 = core2.dispatch("get_settings", json!({})).await.unwrap();
        assert_eq!(settings2["torrentSettings"]["maxConns"], 30);
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }

    #[test]
    fn proxy_helpers_validate_inputs() {
        assert_eq!(proxy_method(&json!({})).unwrap(), Method::GET);
        assert_eq!(proxy_method(&json!({ "method": "post" })).unwrap(), Method::POST);
        assert_eq!(proxy_method(&json!({ "method": "HEAD" })).unwrap(), Method::HEAD);
        assert!(proxy_method(&json!({ "method": "PUT" })).is_err());
        assert!(proxy_method(&json!({ "method": 1 })).is_err());

        let headers = proxy_request_headers(Some(&json!({
            "Accept": "application/json",
            "Cookie": "session=1",
            "Content-Type": "application/json",
            "Origin": "https://evil.example"
        })))
        .unwrap();
        let names: Vec<String> = headers
            .iter()
            .map(|(name, _)| name.as_str().to_string())
            .collect();
        assert_eq!(names, vec!["accept", "content-type"]);

        assert!(proxy_request_headers(Some(&json!({ "Accept": "ok\r\nInjected: 1" }))).is_err());
        assert!(proxy_request_headers(Some(&json!({ "Accept": "x".repeat(MAX_PROXY_HEADER_BYTES) })))
            .is_err());
        assert!(proxy_request_headers(Some(&json!({ "Accept": 1 }))).is_err());
        assert!(proxy_request_headers(Some(&json!("nope"))).is_err());
    }

    #[tokio::test]
    async fn proxy_fetch_returns_binary_response_and_revalidates_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                if request.starts_with("GET /redirect") {
                    socket
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/private\r\n\
                              Content-Length: 0\r\n\r\n",
                        )
                        .await
                        .unwrap();
                } else if request.starts_with("POST /post") {
                    assert!(request.ends_with("x=1"));
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await
                        .unwrap();
                } else {
                    assert!(request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer test"));
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\
                              Cache-Control: max-age=60\r\nSet-Cookie: session=1\r\n\
                              Content-Length: 3\r\n\r\n\x01\x02\x03",
                        )
                        .await
                        .unwrap();
                }
            }
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        let mut headers = Vec::new();
        headers.push((
            HeaderName::from_static("authorization"),
            HeaderValue::from_static("Bearer test"),
        ));

        let response = proxy_fetch(
            &client,
            Url::parse(&format!("http://{addr}/img")).unwrap(),
            Method::GET,
            headers.clone(),
            String::new(),
        )
        .await
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            response.headers.get("content-type").map(String::as_str),
            Some("image/png")
        );
        assert_eq!(
            response.headers.get("cache-control").map(String::as_str),
            Some("max-age=60")
        );
        assert!(!response.headers.contains_key("set-cookie"));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&response.body_base64)
                .unwrap(),
            vec![1, 2, 3]
        );

        // A redirect to a non-allowlisted http host is rejected before it is
        // followed.
        let redirect = proxy_fetch(
            &client,
            Url::parse(&format!("http://{addr}/redirect")).unwrap(),
            Method::GET,
            headers,
            String::new(),
        )
        .await;
        assert!(redirect.is_err());

        let posted = proxy_fetch(
            &client,
            Url::parse(&format!("http://{addr}/post")).unwrap(),
            Method::POST,
            Vec::new(),
            "x=1".to_string(),
        )
        .await
        .unwrap();
        assert_eq!(posted.status, 200);
        server.await.unwrap();
    }

    #[test]
    fn helpers_parse_fields() {
        let params = json!({
            "mediaId": 7,
            "file_count": 2,
            "background": true,
            "hashes": ["0123456789abcdef0123456789abcdef01234567"]
        });
        assert_eq!(opt_i64(&params, &["media_id", "mediaId"]).unwrap(), Some(7));
        assert_eq!(opt_bool(&params, &["background"]).unwrap(), Some(true));
        assert_eq!(checked_hashes(&params).unwrap().len(), 1);
        assert!(std::env::temp_dir().is_absolute());
    }
}

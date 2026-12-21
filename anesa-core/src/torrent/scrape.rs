//! Tracker scrape support.
//!
//! librqbit announces to trackers but does not expose scrape results. The
//! `native` contract needs per-tracker seed/leech counts for the torrent
//! overview and for extension search results, so this module implements the
//! two scrape transports used by upstream:
//!
//! * HTTP(S) scrape (BEP 48)
//! * UDP scrape (BEP 15)
//!
//! Only tracker URLs that came from torrent metadata or our small public
//! fallback list are queried. UDP hostnames are resolved through the same
//! DoH-aware [`HttpClients`] resolver used by the rest of the Rust backend,
//! and private/loopback addresses are rejected.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use bendy::decoding::{Decoder, FromBencode};
use bendy::value::Value;
use futures::future::join_all;
use tokio::net::UdpSocket;
use url::Url;

use crate::net::HttpClients;
use crate::torrent::TrackerStats;

/// A raw BitTorrent info-hash.
pub type InfoHash = [u8; 20];

/// Overall budget for one `trackers(hash)` call, matching upstream's 5 s wait.
const TRACKER_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for a single public fallback scrape request. Nyaa is frequently
/// unreachable; a short timeout lets the other trackers finish without waiting.
const PUBLIC_TRACKER_TIMEOUT: Duration = Duration::from_secs(2);

/// Overall budget for `updatePeerCounts`. The extension UI races this call
/// against a 3 s timeout, so returning partial counts is better than blocking
/// the search results. Working trackers usually finish well inside this.
const PUBLIC_SCRAPE_BUDGET: Duration = Duration::from_secs(5);

/// The UI batches up to ~1300 bytes of query string, like upstream.
const MAX_SCRAPE_URL_LEN: usize = 1300;

/// Defensive limit for tracker responses. Real scrape responses are tiny.
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Upper bound for a single scrape request.
const MAX_BATCH_HASHES: usize = 50;

/// Public HTTP trackers used for `updatePeerCounts` when the torrent is not in
/// the local library. Upstream uses only Nyaa; it is unreachable from our test
/// environment, so AniRena and NekoBT are kept as fallbacks.
const PUBLIC_SCRAPE_TRACKERS: &[&str] = &[
    "http://nyaa.tracker.wf:7777/announce",
    "http://tracker.anirena.com:80/announce",
    "https://tracker.nekoBT.to/api/tracker/public/announce",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapeEntry {
    pub hash: String,
    pub complete: u64,
    pub downloaded: u64,
    pub incomplete: u64,
}

/// Scrape every announce URL for one torrent. The returned map always contains
/// every input URL; failures are represented by `failed: true`.
pub async fn scrape_trackers(
    client: &reqwest::Client,
    clients: &HttpClients,
    announce_urls: &[String],
    info_hash: InfoHash,
) -> BTreeMap<String, TrackerStats> {
    let tasks = announce_urls.iter().map(|announce| {
        let announce = announce.clone();
        async move {
            let result = tokio::time::timeout(
                TRACKER_TIMEOUT,
                scrape_one(client, clients, &announce, info_hash),
            )
            .await;
            (announce, result)
        }
    });

    let mut out = BTreeMap::new();
    for (announce, result) in join_all(tasks).await {
        let stats = match result {
            Ok(Ok(entries)) => entries
                .into_iter()
                .find(|entry| entry.hash.eq_ignore_ascii_case(&hex20(&info_hash)))
                .map(|entry| TrackerStats {
                    complete: entry.complete,
                    downloaded: entry.downloaded,
                    incomplete: entry.incomplete,
                    failed: false,
                })
                .unwrap_or(TrackerStats {
                    failed: true,
                    ..Default::default()
                }),
            Ok(Err(error)) => {
                log::debug!("tracker scrape failed for {announce}: {error}");
                TrackerStats {
                    failed: true,
                    ..Default::default()
                }
            }
            Err(_) => TrackerStats {
                failed: true,
                ..Default::default()
            },
        };
        out.insert(announce, stats);
    }
    out
}

/// Scrape the public fallback trackers for extension result hashes. Hashes
/// that no tracker knows about are omitted; the UI keeps the extension's own
/// counts in that case. This matches upstream's "only cache successful scrape
/// results" behavior.
pub async fn scrape_public(client: &reqwest::Client, hashes: &[String]) -> Vec<ScrapeEntry> {
    let mut wanted = Vec::new();
    let mut seen = HashSet::new();
    for hash in hashes {
        let Some(info_hash) = parse_info_hash(hash) else {
            continue;
        };
        if seen.insert(info_hash) {
            wanted.push((hash.clone(), info_hash));
        }
    }
    if wanted.is_empty() {
        return Vec::new();
    }

    let all_hashes: Vec<InfoHash> = wanted.iter().map(|(_, hash)| *hash).collect();
    // Upstream hardcodes Nyaa. It is unreliable on our networks, so both known
    // anime trackers are also queried. Each tracker walks its own batches
    // concurrently with the others and is abandoned after its first failure;
    // a large search result therefore never pays one timeout per tracker per
    // batch. The 5 s budget bounds the whole call.
    let mut results: HashMap<InfoHash, ScrapeEntry> = HashMap::new();
    let attempts = PUBLIC_SCRAPE_TRACKERS
        .iter()
        .map(|announce| scrape_public_tracker(client, announce, &all_hashes));
    for entries in join_all(attempts).await {
        for entry in entries {
            let Some(info_hash) = parse_info_hash(&entry.hash) else {
                continue;
            };
            match results.get(&info_hash) {
                Some(existing) if peer_total(existing) >= peer_total(&entry) => {}
                _ => {
                    results.insert(info_hash, entry);
                }
            }
        }
    }

    wanted
        .into_iter()
        .filter_map(|(hash, info_hash)| {
            let mut entry = results.remove(&info_hash)?;
            // Preserve the caller's hash spelling so the extension cache keys
            // continue to match its search results.
            entry.hash = hash;
            Some(entry)
        })
        .collect()
}

async fn scrape_public_tracker(
    client: &reqwest::Client,
    announce: &str,
    hashes: &[InfoHash],
) -> Vec<ScrapeEntry> {
    let deadline = tokio::time::Instant::now() + PUBLIC_SCRAPE_BUDGET;
    let mut entries = Vec::new();
    for (index, batch) in build_batches(announce, hashes).into_iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        match tokio::time::timeout(
            PUBLIC_TRACKER_TIMEOUT,
            scrape_http(client, announce, &batch),
        )
        .await
        {
            Ok(Ok(batch_entries)) => entries.extend(batch_entries),
            Ok(Err(error)) => {
                log::debug!("public tracker scrape failed for {announce}: {error}");
                break;
            }
            Err(_) => {
                log::debug!("public tracker scrape timed out for {announce}");
                break;
            }
        }
    }
    entries
}

fn peer_total(entry: &ScrapeEntry) -> u64 {
    entry.complete.saturating_add(entry.incomplete)
}

async fn scrape_one(
    client: &reqwest::Client,
    clients: &HttpClients,
    announce: &str,
    info_hash: InfoHash,
) -> Result<Vec<ScrapeEntry>, String> {
    let url = Url::parse(announce).map_err(|error| format!("invalid tracker URL: {error}"))?;
    validate_tracker_url(clients, &url).await?;
    match url.scheme() {
        "http" | "https" => scrape_http(client, announce, &[info_hash]).await,
        "udp" => scrape_udp(clients, announce, &[info_hash], TRACKER_TIMEOUT).await,
        scheme => Err(format!("unsupported tracker scheme: {scheme}")),
    }
}

/// Reject tracker URLs whose host resolves to a private/loopback address.
/// reqwest's resolver enforces this for HTTP, but IP literals bypass DNS and
/// the UDP client needs an explicit resolution anyway.
async fn validate_tracker_url(clients: &HttpClients, url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https" | "udp") {
        return Err(format!("unsupported tracker scheme: {}", url.scheme()));
    }
    let host = url.host_str().ok_or("tracker URL has no host")?;
    let port = url
        .port_or_known_default()
        .ok_or("tracker URL has no port")?;
    clients.resolve_public(host, port).await?;
    Ok(())
}

/// Perform an HTTP(S) scrape (BEP 48).
pub(crate) async fn scrape_http(
    client: &reqwest::Client,
    announce: &str,
    hashes: &[InfoHash],
) -> Result<Vec<ScrapeEntry>, String> {
    let url = build_scrape_url(announce, hashes)?;
    let response = client
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|error| format!("scrape request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("scrape returned HTTP {}", response.status()));
    }
    let body = read_limited(response).await?;
    parse_scrape_response(&body)
}

/// Resolve a UDP tracker through the shared public resolver, then scrape it.
pub(crate) async fn scrape_udp(
    clients: &HttpClients,
    announce: &str,
    hashes: &[InfoHash],
    timeout: Duration,
) -> Result<Vec<ScrapeEntry>, String> {
    let url = Url::parse(announce).map_err(|error| format!("invalid tracker URL: {error}"))?;
    if url.scheme() != "udp" {
        return Err("not a UDP tracker URL".into());
    }
    let host = url.host_str().ok_or("UDP tracker URL has no host")?;
    let port = url.port().ok_or("UDP tracker URL has no port")?;
    let addresses = clients.resolve_public(host, port).await?;
    let address = addresses
        .into_iter()
        .find(SocketAddr::is_ipv4)
        .ok_or("UDP tracker resolved to no IPv4 address")?;
    scrape_udp_at(address, hashes, timeout).await
}

/// Low-level UDP scrape used by tests as well as [`scrape_udp`].
async fn scrape_udp_at(
    address: SocketAddr,
    hashes: &[InfoHash],
    timeout: Duration,
) -> Result<Vec<ScrapeEntry>, String> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    if hashes.len() > MAX_BATCH_HASHES {
        return Err("too many hashes for one UDP scrape".into());
    }

    let bind = if address.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind)
        .await
        .map_err(|error| format!("failed to bind UDP scrape socket: {error}"))?;
    socket
        .connect(address)
        .await
        .map_err(|error| format!("failed to connect UDP scrape socket: {error}"))?;

    let mut buffer = [0u8; 2048];
    let connection_id = udp_connect(&socket, &mut buffer, timeout).await?;

    let transaction_id = rand::random::<u32>();
    let mut request = Vec::with_capacity(16 + hashes.len() * 20);
    request.extend_from_slice(&connection_id.to_be_bytes());
    request.extend_from_slice(&2u32.to_be_bytes());
    request.extend_from_slice(&transaction_id.to_be_bytes());
    for hash in hashes {
        request.extend_from_slice(hash);
    }
    socket
        .send(&request)
        .await
        .map_err(|error| format!("failed to send UDP scrape: {error}"))?;

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("UDP scrape timed out".into());
        }
        let read = tokio::time::timeout(remaining, socket.recv(&mut buffer)).await;
        let length = match read {
            Ok(Ok(length)) => length,
            Ok(Err(error)) => return Err(format!("UDP scrape receive failed: {error}")),
            Err(_) => return Err("UDP scrape timed out".into()),
        };
        if length < 8 {
            continue;
        }
        let action = u32::from_be_bytes(buffer[0..4].try_into().unwrap());
        let received_transaction = u32::from_be_bytes(buffer[4..8].try_into().unwrap());
        if received_transaction != transaction_id {
            continue;
        }
        if action == 3 {
            let message = String::from_utf8_lossy(&buffer[8..length]);
            return Err(format!("UDP tracker error: {message}"));
        }
        if action != 2 {
            continue;
        }

        let count = ((length - 8) / 12).min(hashes.len());
        if count == 0 {
            return Err("UDP scrape returned no results".into());
        }
        let mut entries = Vec::with_capacity(count);
        for (index, hash) in hashes.iter().take(count).enumerate() {
            let offset = 8 + index * 12;
            entries.push(ScrapeEntry {
                hash: hex20(hash),
                complete: u32::from_be_bytes(buffer[offset..offset + 4].try_into().unwrap()) as u64,
                downloaded: u32::from_be_bytes(buffer[offset + 4..offset + 8].try_into().unwrap())
                    as u64,
                incomplete: u32::from_be_bytes(buffer[offset + 8..offset + 12].try_into().unwrap())
                    as u64,
            });
        }
        return Ok(entries);
    }
}

async fn udp_connect(
    socket: &UdpSocket,
    buffer: &mut [u8; 2048],
    timeout: Duration,
) -> Result<u64, String> {
    let attempt_timeout = (timeout / 3).max(Duration::from_millis(500));
    let mut last_error = String::from("UDP tracker connect failed");

    for _ in 0..3 {
        let transaction_id = rand::random::<u32>();
        let mut request = [0u8; 16];
        request[0..8].copy_from_slice(&0x41727101980u64.to_be_bytes());
        request[8..12].copy_from_slice(&0u32.to_be_bytes());
        request[12..16].copy_from_slice(&transaction_id.to_be_bytes());
        socket
            .send(&request)
            .await
            .map_err(|error| format!("failed to send UDP connect: {error}"))?;

        let read = tokio::time::timeout(attempt_timeout, socket.recv(buffer)).await;
        let length = match read {
            Ok(Ok(length)) => length,
            Ok(Err(error)) => {
                last_error = format!("UDP connect receive failed: {error}");
                continue;
            }
            Err(_) => {
                last_error = "UDP connect timed out".into();
                continue;
            }
        };
        if length < 16 {
            last_error = "UDP connect response was too short".into();
            continue;
        }
        let action = u32::from_be_bytes(buffer[0..4].try_into().unwrap());
        let received_transaction = u32::from_be_bytes(buffer[4..8].try_into().unwrap());
        if action == 3 {
            let message = String::from_utf8_lossy(&buffer[8..length]);
            return Err(format!("UDP tracker connect error: {message}"));
        }
        if action != 0 || received_transaction != transaction_id {
            last_error = "UDP connect response did not match".into();
            continue;
        }
        return Ok(u64::from_be_bytes(buffer[8..16].try_into().unwrap()));
    }

    Err(last_error)
}

fn parse_scrape_response(body: &[u8]) -> Result<Vec<ScrapeEntry>, String> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err("scrape response was too large".into());
    }
    let mut decoder = Decoder::new(body).with_max_depth(4);
    let object = decoder
        .next_object()
        .map_err(|error| format!("invalid scrape bencode: {error}"))?
        .ok_or("empty scrape response")?;
    let value = Value::decode_bencode_object(object)
        .map_err(|error| format!("invalid scrape bencode value: {error}"))?;
    let Value::Dict(dict) = value else {
        return Err("scrape response was not a dictionary".into());
    };

    if let Some(Value::Bytes(reason)) = dict.get(b"failure reason".as_slice()) {
        return Err(format!(
            "tracker refused scrape: {}",
            String::from_utf8_lossy(reason)
        ));
    }

    let Some(Value::Dict(files)) = dict.get(b"files".as_slice()) else {
        return Err("scrape response has no files dictionary".into());
    };

    let mut entries = Vec::with_capacity(files.len());
    for (key, value) in files {
        let hash = if key.len() == 20 {
            let mut bytes = [0u8; 20];
            bytes.copy_from_slice(key);
            hex20(&bytes)
        } else if key.len() == 40 {
            let Ok(text) = std::str::from_utf8(key) else {
                continue;
            };
            if !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            text.to_ascii_lowercase()
        } else {
            continue;
        };

        let Value::Dict(stats) = value else {
            continue;
        };
        entries.push(ScrapeEntry {
            hash,
            complete: integer(stats.get(b"complete".as_slice())),
            downloaded: integer(stats.get(b"downloaded".as_slice())),
            incomplete: integer(stats.get(b"incomplete".as_slice())),
        });
    }
    Ok(entries)
}

fn integer(value: Option<&Value<'_>>) -> u64 {
    match value {
        Some(Value::Integer(value)) if *value > 0 => *value as u64,
        _ => 0,
    }
}

fn build_scrape_url(announce: &str, hashes: &[InfoHash]) -> Result<String, String> {
    let mut url = Url::parse(announce).map_err(|error| format!("invalid tracker URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("not an HTTP tracker URL".into());
    }
    let path = url.path().trim_end_matches('/').to_string();
    let last = path.rsplit('/').next().unwrap_or_default();
    if last.is_empty() || !last.to_ascii_lowercase().contains("announce") {
        return Err("tracker URL has no announce path segment".into());
    }
    let replaced = replace_ignore_ascii_case(last, "announce", "scrape");
    let prefix = &path[..path.len() - last.len()];
    url.set_path(&format!("{prefix}{replaced}"));
    url.set_fragment(None);

    let mut query = filtered_query(url.query().unwrap_or_default());
    for hash in hashes {
        if !query.is_empty() {
            query.push('&');
        }
        query.push_str("info_hash=");
        query.push_str(&encode_query_value(hash));
    }
    url.set_query(Some(&query));
    Ok(url.to_string())
}

/// Announce URLs often carry peer-specific parameters (`info_hash`, `peer_id`,
/// `event`, ...). Those are meaningless for a scrape and duplicate `info_hash`
/// can confuse trackers, so strip them while preserving passkeys and other
/// tracker-specific parameters.
fn filtered_query(query: &str) -> String {
    const ANNOUNCE_ONLY: &[&str] = &[
        "info_hash",
        "peer_id",
        "port",
        "uploaded",
        "downloaded",
        "left",
        "event",
        "compact",
        "numwant",
        "key",
        "ip",
        "no_peer_id",
        "supportcrypto",
        "corrupt",
    ];

    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or_default();
            !ANNOUNCE_ONLY
                .iter()
                .any(|announce_key| key.eq_ignore_ascii_case(announce_key))
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn replace_ignore_ascii_case(input: &str, needle: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let Some(index) = lower.find(&needle_lower) else {
        return input.to_string();
    };
    let mut out = String::with_capacity(input.len() + replacement.len());
    out.push_str(&input[..index]);
    out.push_str(replacement);
    out.push_str(&input[index + needle.len()..]);
    out
}

fn encode_query_value(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub fn parse_info_hash(hash: &str) -> Option<InfoHash> {
    if hash.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for index in 0..20 {
        out[index] = u8::from_str_radix(&hash[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn hex20(bytes: &[u8; 20]) -> String {
    let mut out = String::with_capacity(40);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn build_batches(announce: &str, hashes: &[InfoHash]) -> Vec<Vec<InfoHash>> {
    let base_length = build_scrape_url(announce, &[])
        .map(|url| url.len())
        .unwrap_or(announce.len());
    // Each hash adds `info_hash=` plus 60 percent-encoded bytes and a separator.
    const PER_HASH: usize = "info_hash=".len() + 60 + 1;

    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut current_length = base_length;
    for hash in hashes {
        if batch.len() >= MAX_BATCH_HASHES
            || (!batch.is_empty() && current_length + PER_HASH > MAX_SCRAPE_URL_LEN)
        {
            batches.push(std::mem::take(&mut batch));
            current_length = base_length;
        }
        batch.push(*hash);
        current_length += PER_HASH;
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

async fn read_limited(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if let Some(length) = response.content_length() {
        if length > MAX_RESPONSE_BYTES as u64 {
            return Err("scrape response was too large".into());
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("failed to read scrape response: {error}"))?
    {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err("scrape response was too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::routing::get;
    use axum::Router;
    use tokio::net::TcpListener;

    use super::*;

    const HASH: [u8; 20] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        0xef, 0x01, 0x23, 0x45, 0x67,
    ];

    fn scrape_body(entries: &[(Vec<u8>, u64, u64, u64)]) -> Vec<u8> {
        let mut body = b"d5:filesd".to_vec();
        for (key, complete, downloaded, incomplete) in entries {
            body.extend_from_slice(format!("{}:", key.len()).as_bytes());
            body.extend_from_slice(key);
            body.extend_from_slice(
                format!("d8:completei{complete}e10:downloadedi{downloaded}e10:incompletei{incomplete}ee")
                    .as_bytes(),
            );
        }
        body.extend_from_slice(b"ee");
        body
    }

    async fn serve_http(body: Vec<u8>) -> String {
        let body = Arc::new(body);
        let app = Router::new().route(
            "/scrape",
            get(move || {
                let body = body.clone();
                async move { body.as_ref().clone() }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}/announce")
    }

    #[test]
    fn derives_scrape_urls_and_preserves_queries() {
        let url = build_scrape_url("http://tracker.example/announce?passkey=abc", &[HASH]).unwrap();
        assert!(url.starts_with("http://tracker.example/scrape?passkey=abc&info_hash="));

        let url = build_scrape_url("https://tracker.example/path/ANNOUNCE.php", &[HASH]).unwrap();
        assert!(url.starts_with("https://tracker.example/path/scrape.php?info_hash="));
    }

    #[test]
    fn strips_announce_only_query_parameters() {
        let url = build_scrape_url(
            "http://tracker.example/announce?passkey=abc&info_hash=deadbeef&event=started&port=6881",
            &[HASH],
        )
        .unwrap();
        assert!(url.contains("passkey=abc"));
        assert!(!url.contains("deadbeef"));
        assert!(!url.contains("event="));
        assert!(!url.contains("port="));
        assert_eq!(url.matches("info_hash=").count(), 1);
    }

    #[test]
    fn encodes_binary_hashes() {
        let encoded = encode_query_value(&HASH);
        assert!(encoded.len() <= 60);
        assert!(encoded.contains("%01"));
        assert!(encoded.contains("%23"));
        assert!(encoded.contains("%89"));
    }

    #[test]
    fn parses_raw_and_hex_keys() {
        let body = scrape_body(&[
            (HASH.to_vec(), 10, 20, 30),
            (hex20(&HASH).into_bytes(), 40, 50, 60),
        ]);
        let entries = parse_scrape_response(&body).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry.hash == hex20(&HASH)));
    }

    #[test]
    fn reports_tracker_failure_reason() {
        let body = b"d14:failure reason10:test errore".to_vec();
        let error = parse_scrape_response(&body).unwrap_err();
        assert!(error.contains("test error"));
    }

    #[test]
    fn batches_hashes_by_query_length() {
        let hashes = vec![HASH; 100];
        let batches = build_batches("http://tracker.example/announce", &hashes);
        assert!(batches.iter().all(|batch| !batch.is_empty()));
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 100);
        for batch in &batches {
            let url = build_scrape_url("http://tracker.example/announce", batch).unwrap();
            assert!(url.len() <= MAX_SCRAPE_URL_LEN);
        }
    }

    #[tokio::test]
    async fn scrapes_http_tracker() {
        let body = scrape_body(&[(HASH.to_vec(), 7, 8, 9)]);
        let announce = serve_http(body).await;
        let entries = scrape_http(&reqwest::Client::new(), &announce, &[HASH])
            .await
            .unwrap();
        assert_eq!(
            entries,
            vec![ScrapeEntry {
                hash: hex20(&HASH),
                complete: 7,
                downloaded: 8,
                incomplete: 9,
            }]
        );
    }

    #[tokio::test]
    async fn scrapes_udp_tracker() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let connection_id: u64 = 0x1122_3344_5566_7788;

        let task = tokio::spawn(async move {
            let mut buffer = [0u8; 2048];

            let (length, peer) = server.recv_from(&mut buffer).await.unwrap();
            assert_eq!(length, 16);
            assert_eq!(
                u64::from_be_bytes(buffer[0..8].try_into().unwrap()),
                0x41727101980
            );
            let transaction = u32::from_be_bytes(buffer[12..16].try_into().unwrap());
            let mut response = Vec::new();
            response.extend_from_slice(&0u32.to_be_bytes());
            response.extend_from_slice(&transaction.to_be_bytes());
            response.extend_from_slice(&connection_id.to_be_bytes());
            server.send_to(&response, peer).await.unwrap();

            let (length, peer) = server.recv_from(&mut buffer).await.unwrap();
            assert_eq!(length, 16 + 20);
            assert_eq!(
                u64::from_be_bytes(buffer[0..8].try_into().unwrap()),
                connection_id
            );
            assert_eq!(u32::from_be_bytes(buffer[8..12].try_into().unwrap()), 2);
            let transaction = u32::from_be_bytes(buffer[12..16].try_into().unwrap());
            let mut response = Vec::new();
            response.extend_from_slice(&2u32.to_be_bytes());
            response.extend_from_slice(&transaction.to_be_bytes());
            response.extend_from_slice(&11u32.to_be_bytes());
            response.extend_from_slice(&22u32.to_be_bytes());
            response.extend_from_slice(&33u32.to_be_bytes());
            server.send_to(&response, peer).await.unwrap();
        });

        let entries = scrape_udp_at(address, &[HASH], Duration::from_secs(2))
            .await
            .unwrap();
        task.await.unwrap();
        assert_eq!(
            entries,
            vec![ScrapeEntry {
                hash: hex20(&HASH),
                complete: 11,
                downloaded: 22,
                incomplete: 33,
            }]
        );
    }
}

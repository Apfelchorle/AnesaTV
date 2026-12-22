//! Sanitization of untrusted torrent identifiers before they reach librqbit.
//!
//! librqbit announces to every tracker found in a magnet link or `.torrent`
//! file. Its `udp://` tracker and DHT paths use raw UDP sockets that bypass
//! both the core's public-IP-filtered HTTP clients and the loopback SOCKS5
//! egress proxy. DHT is disabled in the session; this module strips every
//! non-HTTP(S) tracker (and all unrelated magnet parameters) so the only
//! tracker egress left is HTTP(S) through the filtering proxy.
//!
//! The `.torrent` rewriter copies all top-level bencode values verbatim,
//! especially `info`, preserving the info-hash while replacing only
//! `announce` / `announce-list`.

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;

use url::{Host, Url};

use crate::security::{is_public_ip, validate_infohash};

/// Fixed public HTTP(S) trackers used for discovery magnets and as a fallback
/// when an untrusted source contained only UDP/DHT trackers.
pub(crate) const PUBLIC_HTTP_TRACKERS: &[&str] = &[
    "http://nyaa.tracker.wf:7777/announce",
    "http://tracker.anirena.com:80/announce",
    "https://tracker.nekoBT.to/api/tracker/public/announce",
    "https://opentracker.io/announce",
    "https://tracker.torrent.eu.org:451/announce",
];

const MAX_MAGNET_LEN: usize = 64 * 1024;
const MAX_TRACKER_URL_LEN: usize = 2048;
const MAX_MAGNET_NAME_LEN: usize = 1024;
const MAX_MAGNET_SELECT_LEN: usize = 4096;
// Must match the HTTP fetch cap with headroom for the rewriter.
const MAX_TORRENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_BENCODE_DEPTH: usize = 64;

pub(crate) fn default_trackers() -> Vec<String> {
    PUBLIC_HTTP_TRACKERS
        .iter()
        .filter_map(|raw| sanitize_tracker_url(raw))
        .collect()
}

/// Validate a tracker URL for use by librqbit or scrape helpers. Only public
/// HTTP(S) endpoints are accepted; UDP trackers are dropped because librqbit
/// sends them outside the SOCKS5 egress proxy.
pub(crate) fn sanitize_tracker_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.len() > MAX_TRACKER_URL_LEN
        || raw.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if url.port() == Some(0) {
        return None;
    }
    match url.host()? {
        Host::Ipv4(ip) => {
            if !is_public_ip(IpAddr::V4(ip)) {
                return None;
            }
        }
        Host::Ipv6(ip) => {
            if !is_public_ip(IpAddr::V6(ip)) {
                return None;
            }
        }
        Host::Domain(domain) => {
            if domain.is_empty() || domain.len() > 253 {
                return None;
            }
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if !lower.contains('.')
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
            {
                return None;
            }
        }
    }
    // Fragments are never sent to the tracker and only confuse deduplication.
    url.set_fragment(None);
    Some(url.to_string())
}

fn sanitize_tracker_list(iter: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in iter {
        if let Some(tracker) = sanitize_tracker_url(&raw) {
            if seen.insert(tracker.clone()) {
                out.push(tracker);
            }
        }
    }
    out
}

fn encode_query_value(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Rebuild a magnet URI with only validated infohash, name, file selection and
/// HTTP(S) trackers. Unknown parameters (including `xs`/`ws` webseed hints)
/// and UDP trackers are removed.
pub(crate) fn sanitize_magnet(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Empty magnet URI".into());
    }
    if raw.len() > MAX_MAGNET_LEN {
        return Err("Magnet URI is too long".into());
    }
    let url = Url::parse(raw).map_err(|_| "Invalid magnet URI".to_string())?;
    if url.scheme() != "magnet" {
        return Err("Not a magnet URI".into());
    }

    let mut hashes: Vec<String> = Vec::new();
    let mut name: Option<String> = None;
    let mut select: Option<String> = None;
    let mut trackers: Vec<String> = Vec::new();
    let mut seen_trackers = HashSet::new();

    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "xt" => {
                let value = value.as_ref();
                let valid_prefix = {
                    let lower = value.to_ascii_lowercase();
                    lower.starts_with("urn:btih:") || lower.starts_with("urn:btmh:1220")
                };
                if valid_prefix
                    && value.len() <= 128
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b':' || byte == b'-')
                    && !hashes.iter().any(|existing| existing.eq_ignore_ascii_case(value))
                {
                    hashes.push(value.to_string());
                }
            }
            "dn" => {
                if name.is_none()
                    && !value.is_empty()
                    && value.len() <= MAX_MAGNET_NAME_LEN
                    && !value.chars().any(|ch| ch.is_control())
                {
                    name = Some(value.into_owned());
                }
            }
            "so" => {
                if select.is_none()
                    && !value.is_empty()
                    && value.len() <= MAX_MAGNET_SELECT_LEN
                    && value
                        .chars()
                        .all(|ch| ch.is_ascii_digit() || ch == ',' || ch == '-')
                {
                    select = Some(value.into_owned());
                }
            }
            "tr" => {
                if let Some(tracker) = sanitize_tracker_url(&value) {
                    if seen_trackers.insert(tracker.clone()) {
                        trackers.push(tracker);
                    }
                }
            }
            _ => {}
        }
    }

    if hashes.is_empty() {
        return Err("Magnet URI has no supported infohash".into());
    }
    if trackers.is_empty() {
        trackers = default_trackers();
    }

    let mut out = String::from("magnet:?");
    for (index, hash) in hashes.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        out.push_str("xt=");
        // Already validated to [A-Za-z0-9:-]; `urn:btih:` stays readable.
        out.push_str(hash);
    }
    if let Some(name) = &name {
        out.push_str("&dn=");
        out.push_str(&encode_query_value(name));
    }
    for tracker in &trackers {
        out.push_str("&tr=");
        out.push_str(&encode_query_value(tracker));
    }
    if let Some(select) = &select {
        out.push_str("&so=");
        out.push_str(select);
    }
    Ok(out)
}

/// Build a magnet URI for a bare 40/64-char infohash using the fixed public
/// HTTP(S) trackers (DHT is intentionally disabled).
pub(crate) fn magnet_from_hash(raw: &str) -> Result<String, String> {
    let hash = raw.trim().to_ascii_lowercase();
    validate_infohash(&hash)?;
    let xt = if hash.len() == 64 {
        format!("urn:btmh:1220{hash}")
    } else {
        format!("urn:btih:{hash}")
    };
    let mut magnet = format!("magnet:?xt={xt}");
    for tracker in default_trackers() {
        magnet.push_str("&tr=");
        magnet.push_str(&encode_query_value(&tracker));
    }
    Ok(magnet)
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

fn parse_bytes(buf: &[u8], pos: &mut usize) -> Result<(usize, usize), String> {
    let start = *pos;
    while *pos < buf.len() && buf[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos == start || *pos >= buf.len() || buf[*pos] != b':' {
        return Err("Invalid bencode string".into());
    }
    let len_text =
        std::str::from_utf8(&buf[start..*pos]).map_err(|_| "Invalid bencode length")?;
    let len: usize = len_text
        .parse()
        .map_err(|_| "Invalid bencode length".to_string())?;
    *pos += 1;
    let data_start = *pos;
    let data_end = data_start
        .checked_add(len)
        .ok_or_else(|| "Bencode string length overflow".to_string())?;
    if data_end > buf.len() {
        return Err("Truncated bencode string".into());
    }
    *pos = data_end;
    Ok((data_start, data_end))
}

fn skip_value(buf: &[u8], pos: &mut usize, depth: usize) -> Result<(), String> {
    if depth > MAX_BENCODE_DEPTH {
        return Err("Bencode nesting too deep".into());
    }
    let byte = *buf
        .get(*pos)
        .ok_or_else(|| "Truncated bencode value".to_string())?;
    match byte {
        b'i' => {
            let rest = &buf[*pos + 1..];
            let end = rest
                .iter()
                .position(|&b| b == b'e')
                .ok_or_else(|| "Unterminated bencode integer".to_string())?;
            *pos += end + 2;
            Ok(())
        }
        b'l' => {
            *pos += 1;
            loop {
                match *buf
                    .get(*pos)
                    .ok_or_else(|| "Unterminated bencode list".to_string())?
                {
                    b'e' => {
                        *pos += 1;
                        return Ok(());
                    }
                    _ => skip_value(buf, pos, depth + 1)?,
                }
            }
        }
        b'd' => {
            *pos += 1;
            loop {
                match *buf
                    .get(*pos)
                    .ok_or_else(|| "Unterminated bencode dictionary".to_string())?
                {
                    b'e' => {
                        *pos += 1;
                        return Ok(());
                    }
                    _ => {
                        parse_bytes(buf, pos)?;
                        skip_value(buf, pos, depth + 1)?;
                    }
                }
            }
        }
        b'0'..=b'9' => {
            parse_bytes(buf, pos)?;
            Ok(())
        }
        _ => Err("Invalid bencode value".into()),
    }
}

/// Parse the top-level dictionary preserving raw spans for every value and
/// rejecting duplicate keys (ambiguous between parsers). Keys are returned in
/// canonical byte order.
fn parse_top_dict(buf: &[u8]) -> Result<BTreeMap<Vec<u8>, Span>, String> {
    if buf.first() != Some(&b'd') {
        return Err("Torrent metadata is not a bencode dictionary".into());
    }
    let mut pos = 1;
    let mut entries = BTreeMap::new();
    let mut closed = false;
    while pos < buf.len() {
        if buf[pos] == b'e' {
            pos += 1;
            closed = true;
            break;
        }
        let (key_start, key_end) = parse_bytes(buf, &mut pos)?;
        let key = buf[key_start..key_end].to_vec();
        let value_start = pos;
        skip_value(buf, &mut pos, 1)?;
        if entries
            .insert(
                key,
                Span {
                    start: value_start,
                    end: pos,
                },
            )
            .is_some()
        {
            return Err("Duplicate top-level bencode key".into());
        }
    }
    if !closed || pos != buf.len() {
        return Err("Malformed torrent bencode".into());
    }
    Ok(entries)
}

fn decode_string(buf: &[u8], span: Span) -> Option<String> {
    let mut pos = span.start;
    let (start, end) = parse_bytes(buf, &mut pos).ok()?;
    if pos != span.end {
        return None;
    }
    String::from_utf8(buf[start..end].to_vec()).ok()
}

fn collect_list_strings(
    buf: &[u8],
    pos: &mut usize,
    end: usize,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), String> {
    if depth > 8 {
        return Err("Tracker list nested too deeply".into());
    }
    while *pos < end {
        match buf[*pos] {
            b'e' => {
                *pos += 1;
                return Ok(());
            }
            b'l' => {
                *pos += 1;
                collect_list_strings(buf, pos, end, depth + 1, out)?;
            }
            b'0'..=b'9' => {
                let (start, stop) = parse_bytes(buf, pos)?;
                if let Ok(text) = std::str::from_utf8(&buf[start..stop]) {
                    out.push(text.to_string());
                }
            }
            _ => skip_value(buf, pos, depth + 1)?,
        }
    }
    Err("Unterminated tracker list".into())
}

fn decode_announce_list(buf: &[u8], span: Span) -> Vec<String> {
    if buf.get(span.start) != Some(&b'l') {
        return Vec::new();
    }
    let mut pos = span.start + 1;
    let mut out = Vec::new();
    if collect_list_strings(buf, &mut pos, span.end, 0, &mut out).is_ok() && pos == span.end {
        out
    } else {
        Vec::new()
    }
}

fn encode_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

fn encode_announce_list(trackers: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'l');
    out.push(b'l');
    for tracker in trackers {
        encode_bytes(&mut out, tracker.as_bytes());
    }
    out.push(b'e');
    out.push(b'e');
    out
}

enum OutputValue {
    Raw(Span),
    Owned(Vec<u8>),
}

/// Strip non-HTTP(S) trackers from a `.torrent` while copying every other
/// top-level value verbatim (notably `info`, so the infohash is unchanged).
pub(crate) fn sanitize_torrent_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.is_empty() {
        return Err("Torrent metadata is empty".into());
    }
    if bytes.len() > MAX_TORRENT_BYTES {
        return Err("Torrent metadata is too large".into());
    }
    let entries = parse_top_dict(bytes)?;

    let mut raw_trackers = Vec::new();
    if let Some(span) = entries.get(b"announce".as_slice()) {
        if let Some(tracker) = decode_string(bytes, *span) {
            raw_trackers.push(tracker);
        }
    }
    if let Some(span) = entries.get(b"announce-list".as_slice()) {
        raw_trackers.extend(decode_announce_list(bytes, *span));
    }

    let mut trackers = sanitize_tracker_list(raw_trackers);
    if trackers.is_empty() {
        trackers = default_trackers();
    }

    let mut output: BTreeMap<Vec<u8>, OutputValue> = BTreeMap::new();
    for (key, span) in entries {
        if key == b"announce" || key == b"announce-list" {
            continue;
        }
        output.insert(key, OutputValue::Raw(span));
    }
    if !trackers.is_empty() {
        let mut announce = Vec::new();
        encode_bytes(&mut announce, trackers[0].as_bytes());
        output.insert(
            b"announce".to_vec(),
            OutputValue::Owned(announce),
        );
        output.insert(
            b"announce-list".to_vec(),
            OutputValue::Owned(encode_announce_list(&trackers)),
        );
    }

    let mut out = Vec::with_capacity(bytes.len() + 512);
    out.push(b'd');
    for (key, value) in output {
        encode_bytes(&mut out, &key);
        match value {
            OutputValue::Raw(span) => out.extend_from_slice(&bytes[span.start..span.end]),
            OutputValue::Owned(data) => out.extend_from_slice(&data),
        }
    }
    out.push(b'e');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn tracker_filter_accepts_only_public_http_urls() {
        assert!(sanitize_tracker_url("https://tracker.example.org/announce").is_some());
        assert!(sanitize_tracker_url("http://nyaa.tracker.wf:7777/announce").is_some());
        for raw in [
            "udp://tracker.example.org:1337/announce",
            "http://127.0.0.1:8080/announce",
            "http://10.0.0.2/announce",
            "http://[::1]/announce",
            "http://localhost/announce",
            "http://tracker.local/announce",
            "http://user:pass@tracker.example.org/announce",
            "https://tracker.example.org:0/announce",
            "wss://tracker.example.org/announce",
        ] {
            assert!(sanitize_tracker_url(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn magnet_strips_udp_and_unknown_parameters() {
        let raw = format!(
            "magnet:?xt=urn:btih:{HASH}&dn=Show&tr=udp%3A%2F%2Ftracker.example.org%3A1337&tr=http%3A%2F%2Ftracker.example.org%3A80%2Fannounce&ws=http%3A%2F%2Fevil.example%2Fx&x.pe=127.0.0.1%3A80"
        );
        let clean = sanitize_magnet(&raw).unwrap();
        assert!(!clean.contains("udp"));
        assert!(!clean.contains("evil.example"));
        assert!(!clean.contains("x.pe"));
        assert!(!clean.contains("127.0.0.1"));
        assert!(clean.contains("tracker.example.org"));
        assert!(clean.contains(HASH));
    }

    #[test]
    fn magnet_without_trackers_gets_public_defaults() {
        let raw = format!("magnet:?xt=urn:btih:{HASH}&tr=udp%3A%2F%2Ftracker.example.org%3A1337");
        let clean = sanitize_magnet(&raw).unwrap();
        assert!(!clean.contains("udp"));
        assert!(clean.contains("nyaa.tracker.wf"));
        assert!(sanitize_magnet("magnet:?dn=NoHash").is_err());
    }

    fn make_torrent(info: &[u8], announce: &[&str], announce_list: &[&str]) -> Vec<u8> {
        let mut out = b"d".to_vec();
        if let Some(first) = announce.first() {
            encode_bytes(&mut out, b"announce");
            encode_bytes(&mut out, first.as_bytes());
        }
        if !announce_list.is_empty() {
            encode_bytes(&mut out, b"announce-list");
            let owned: Vec<String> = announce_list.iter().map(|s| s.to_string()).collect();
            out.extend_from_slice(&encode_announce_list(&owned));
        }
        encode_bytes(&mut out, b"info");
        out.extend_from_slice(info);
        out.push(b'e');
        out
    }

    fn magnet_trackers(clean: &str) -> Vec<String> {
        Url::parse(clean)
            .unwrap()
            .query_pairs()
            .filter(|(key, _)| key == "tr")
            .map(|(_, value)| value.into_owned())
            .collect()
    }

    #[test]
    fn tracking_magnets_use_default_http_trackers() {
        let clean = magnet_from_hash(HASH).unwrap();
        let trackers = magnet_trackers(&clean);
        assert!(clean.starts_with("magnet:?xt=urn:btih:"));
        assert!(trackers
            .iter()
            .any(|tracker| tracker.contains("tracker.nekobt.to")));
        assert!(trackers.iter().all(|tracker| tracker.starts_with("http")));
        assert!(magnet_from_hash("not-a-hash").is_err());
    }

    #[test]
    fn torrent_rewrite_preserves_info_bytes_and_filters_trackers() {
        let info = b"d6:lengthi5e4:name4:test12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let torrent = make_torrent(
            info,
            &["udp://tracker.example.org:1337/announce"],
            &[
                "udp://tracker.example.org:1337/announce",
                "http://tracker.example.net/announce",
            ],
        );

        let clean = sanitize_torrent_bytes(&torrent).unwrap();
        assert!(clean.windows(info.len()).any(|window| window == info));
        let text = String::from_utf8_lossy(&clean);
        assert!(!text.contains("udp://"));
        assert!(text.contains("tracker.example.net"));
        // Still parses with our own structural reader.
        parse_top_dict(&clean).unwrap();
    }

    #[test]
    fn torrent_with_only_udp_trackers_gets_defaults() {
        let info = b"d4:name1:xe";
        let torrent = make_torrent(
            info,
            &["udp://tracker.example.org:1337/a"],
            &["udp://tracker.example.org:1337/a"],
        );
        let clean = sanitize_torrent_bytes(&torrent).unwrap();
        let text = String::from_utf8_lossy(&clean);
        assert!(!text.contains("udp://"));
        assert!(text.contains("nyaa.tracker.wf"));
        assert!(clean.windows(info.len()).any(|window| window == info));
    }

    #[test]
    fn rejects_malformed_or_duplicate_key_bencode() {
        assert!(sanitize_torrent_bytes(b"not-bencode").is_err());
        assert!(sanitize_torrent_bytes(b"d8:announce1:a8:announce1:be").is_err());
        assert!(sanitize_torrent_bytes(b"d4:info").is_err());
    }
}

//! Discovery search for torrent releases (Nyaa RSS and AnimeTosho).
//!
//! Both sources are fetched through the core's DoH-aware HTTP client. Nyaa is
//! queried through its public RSS endpoint (which includes the infohash,
//! size, seeders and leechers). AnimeTosho has no JSON API on the public
//! search page, so the result list is parsed from the HTML entries.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::security::validate_remote_fetch_url;
use crate::torrent::sanitize;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryResult {
    pub source: String,
    pub title: String,
    /// Page for the release on the source site.
    pub link: String,
    /// Magnet URI when one is available.
    pub magnet: Option<String>,
    /// Direct `.torrent` download URL when one is available.
    pub torrent_url: Option<String>,
    pub info_hash: Option<String>,
    /// Human readable size as shown by the source.
    pub size: String,
    pub size_bytes: Option<u64>,
    pub seeders: Option<u64>,
    pub leechers: Option<u64>,
    pub downloads: Option<u64>,
    pub category: Option<String>,
    pub published: Option<String>,
}

fn build_magnet(hash: &str, title: &str) -> String {
    let mut magnet = sanitize::magnet_from_hash(hash)
        .unwrap_or_else(|_| format!("magnet:?xt=urn:btih:{hash}"));
    let encoded = url::form_urlencoded::byte_serialize(title.as_bytes()).collect::<String>();
    if !encoded.is_empty() {
        magnet.push_str("&dn=");
        magnet.push_str(&encoded);
    }
    magnet
}

/// Search the selected source(s). `source` is `nyaa`, `animetosho` or `all`.
pub async fn search(
    client: &reqwest::Client,
    source: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<DiscoveryResult>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("Search query is empty".into());
    }
    if query.len() > 200 {
        return Err("Search query is too long".into());
    }
    let limit = limit.clamp(1, 50);
    let source = source.trim().to_ascii_lowercase();
    let (want_nyaa, want_tosho) = match source.as_str() {
        "" | "all" => (true, true),
        "nyaa" => (true, false),
        "animetosho" | "tosho" => (false, true),
        other => return Err(format!("Unknown discovery source: {other}")),
    };

    let mut results = Vec::new();
    let mut errors = Vec::new();

    if want_nyaa {
        match search_nyaa(client, query, limit).await {
            Ok(mut items) => results.append(&mut items),
            Err(error) => errors.push(format!("Nyaa: {error}")),
        }
    }
    if want_tosho {
        match search_animetosho(client, query, limit).await {
            Ok(mut items) => results.append(&mut items),
            Err(error) => errors.push(format!("AnimeTosho: {error}")),
        }
    }

    if results.is_empty() && !errors.is_empty() {
        return Err(errors.join("; "));
    }

    if want_nyaa && want_tosho {
        // Interleave the two sources by seeders, keeping deterministic order on ties.
        results.sort_by(|a, b| {
            b.seeders
                .unwrap_or(0)
                .cmp(&a.seeders.unwrap_or(0))
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.title.cmp(&b.title))
        });
    }
    results.truncate(limit);
    Ok(results)
}

async fn fetch_text(client: &reqwest::Client, mut url: Url, accept: &str) -> Result<String, String> {
    const MAX_REDIRECTS: usize = 5;
    for _ in 0..=MAX_REDIRECTS {
        validate_remote_fetch_url(url.as_str())?;
        let response = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, accept)
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                return Err(format!("HTTP {status} redirect without Location"));
            };
            url = url
                .join(location)
                .map_err(|e| format!("invalid redirect URL: {e}"))?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        const MAX_DISCOVER_BODY: usize = 8 * 1024 * 1024;
        let mut body = Vec::new();
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("failed to read response: {e}"))?
        {
            if body.len() + chunk.len() > MAX_DISCOVER_BODY {
                return Err("response too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        return String::from_utf8(body).map_err(|_| "response is not valid UTF-8".into());
    }
    Err("too many redirects".into())
}

pub async fn search_nyaa(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Result<Vec<DiscoveryResult>, String> {
    let mut url =
        Url::parse("https://nyaa.si/").map_err(|e| format!("invalid Nyaa URL: {e}"))?;
    url.query_pairs_mut()
        .append_pair("page", "rss")
        .append_pair("q", query)
        .append_pair("c", "1_2")
        .append_pair("f", "0");
    let xml = fetch_text(
        client,
        url,
        "application/rss+xml, application/xml;q=0.9, */*;q=0.8",
    )
    .await?;
    parse_nyaa_rss(&xml, limit)
}

pub fn parse_nyaa_rss(xml: &str, limit: usize) -> Result<Vec<DiscoveryResult>, String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    #[derive(Default)]
    struct Item {
        title: String,
        link: String,
        guid: String,
        published: String,
        seeders: Option<u64>,
        leechers: Option<u64>,
        downloads: Option<u64>,
        hash: String,
        category: String,
        size: String,
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_item = false;
    let mut current: Option<Item> = None;
    let mut current_tag = String::new();
    let mut text_buf = String::new();
    let mut results = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let raw = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let local = raw.rsplit(':').next().unwrap_or(&raw).to_string();
                if local == "item" {
                    in_item = true;
                    current = Some(Item::default());
                    current_tag.clear();
                    text_buf.clear();
                } else if in_item {
                    current_tag = local;
                    text_buf.clear();
                }
            }
            Ok(Event::Text(e)) => {
                if in_item && !current_tag.is_empty() {
                    if let Ok(decoded) = e.xml10_content() {
                        if let Ok(text) = quick_xml::escape::unescape(&decoded) {
                            text_buf.push_str(text.as_ref());
                        }
                    }
                }
            }
            Ok(Event::CData(e)) => {
                if in_item && !current_tag.is_empty() {
                    text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(e)) => {
                let raw = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let local = raw.rsplit(':').next().unwrap_or(&raw).to_string();
                if local == "item" {
                    if let Some(item) = current.take() {
                        if !item.title.is_empty() {
                            let hash = item.hash.trim().to_ascii_lowercase();
                            let (magnet, info_hash) = if hash.is_empty() {
                                (None, None)
                            } else {
                                (Some(build_magnet(&hash, &item.title)), Some(hash))
                            };
                            results.push(DiscoveryResult {
                                source: "nyaa".into(),
                                title: item.title,
                                link: item.link.clone(),
                                magnet,
                                torrent_url: item
                                    .link
                                    .starts_with("https://")
                                    .then_some(item.link)
                                    .or_else(|| item.guid.starts_with("https://").then_some(item.guid)),
                                info_hash,
                                size: item.size.clone(),
                                size_bytes: parse_size(&item.size),
                                seeders: item.seeders,
                                leechers: item.leechers,
                                downloads: item.downloads,
                                category: (!item.category.is_empty()).then_some(item.category),
                                published: (!item.published.is_empty()).then_some(item.published),
                            });
                        }
                    }
                    in_item = false;
                    current_tag.clear();
                    text_buf.clear();
                } else if in_item {
                    if let Some(item) = current.as_mut() {
                        let text = text_buf.trim().to_string();
                        match local.as_str() {
                            "title" => item.title = text,
                            "link" => item.link = text,
                            "guid" => item.guid = text,
                            "pubDate" => item.published = text,
                            "seeders" => item.seeders = text.parse().ok(),
                            "leechers" => item.leechers = text.parse().ok(),
                            "downloads" => item.downloads = text.parse().ok(),
                            "infoHash" => item.hash = text,
                            "category" => item.category = text,
                            "size" => item.size = text,
                            _ => {}
                        }
                    }
                    current_tag.clear();
                    text_buf.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("invalid RSS XML: {error}")),
            _ => {}
        }
        buf.clear();
    }

    results.truncate(limit);
    Ok(results)
}

pub async fn search_animetosho(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Result<Vec<DiscoveryResult>, String> {
    let mut url = Url::parse("https://animetosho.org/search")
        .map_err(|e| format!("invalid AnimeTosho URL: {e}"))?;
    url.query_pairs_mut().append_pair("q", query);
    let html = fetch_text(client, url, "text/html,application/xhtml+xml").await?;
    parse_animetosho_html(&html, limit)
}

struct ToshoRegexes {
    link: Regex,
    size: Regex,
    size_bytes: Regex,
    magnet: Regex,
    torrent: Regex,
    peers_title: Regex,
    peers_text: Regex,
    submitted: Regex,
    info_hash: Regex,
}

fn tosho_regexes() -> &'static ToshoRegexes {
    static REGEXES: OnceLock<ToshoRegexes> = OnceLock::new();
    REGEXES.get_or_init(|| ToshoRegexes {
        link: Regex::new(r#"(?s)<div class="link"><a href="([^"]+)"[^>]*>(.*?)</a></div>"#)
            .expect("valid link regex"),
        size: Regex::new(r#"(?s)<div class="size"[^>]*>(.*?)</div>"#).expect("valid size regex"),
        size_bytes: Regex::new(r#"title="Total file size: ([0-9,]+) bytes""#)
            .expect("valid size bytes regex"),
        magnet: Regex::new(r#"href="(magnet:[^"]+)""#).expect("valid magnet regex"),
        torrent: Regex::new(r#"<a href="([^"]+)"[^>]*class="dllink"[^>]*>Torrent</a>"#)
            .expect("valid torrent regex"),
        peers_title: Regex::new(r#"title="Seeders: ([0-9,]+) / Leechers: ([0-9,]+)""#)
            .expect("valid peers title regex"),
        peers_text: Regex::new(r#"\[([0-9,]+)&#8593;/([0-9,]+)&#8595;\]"#)
            .expect("valid peers text regex"),
        submitted: Regex::new(r#"title="Date/time submitted: ([^"]+)""#)
            .expect("valid submitted regex"),
        info_hash: Regex::new(r#"(?i)xt=urn:btih:([a-z0-9]+)"#)
            .expect("valid info hash regex"),
    })
}

pub fn parse_animetosho_html(html: &str, limit: usize) -> Result<Vec<DiscoveryResult>, String> {
    let re = tosho_regexes();
    let mut results = Vec::new();

    // Entries are separated by the `home_list_entry` div. Start at each match
    // and slice up to the next entry (or the end of the document).
    let marker = r#"<div class="home_list_entry"#;
    let mut starts: Vec<usize> = Vec::new();
    let mut cursor = 0;
    while let Some(pos) = html[cursor..].find(marker) {
        starts.push(cursor + pos);
        cursor += pos + marker.len();
    }

    for (index, start) in starts.iter().enumerate() {
        if results.len() >= limit {
            break;
        }
        let end = starts.get(index + 1).copied().unwrap_or(html.len());
        let block = &html[*start..end];

        let Some(link_caps) = re.link.captures(block) else {
            continue;
        };
        let link = decode_html_entities(&link_caps[1]);
        let title = strip_tags(&decode_html_entities(&link_caps[2]));
        if title.trim().is_empty() {
            continue;
        }

        let raw_magnet = re
            .magnet
            .captures(block)
            .map(|caps| decode_html_entities(&caps[1]));
        let torrent_url = re
            .torrent
            .captures(block)
            .map(|caps| decode_html_entities(&caps[1]));
        let info_hash = raw_magnet
            .as_deref()
            .and_then(|m| re.info_hash.captures(m))
            .map(|caps| caps[1].to_ascii_lowercase());
        // Keep discovery results consistent with the backend sanitizer:
        // HTTP(S)-only trackers, no unknown parameters.
        let magnet = raw_magnet
            .as_deref()
            .and_then(|raw| sanitize::sanitize_magnet(raw).ok());

        let size = re
            .size
            .captures(block)
            .map(|caps| strip_tags(&decode_html_entities(&caps[1])).trim().to_string())
            .unwrap_or_default();
        let size_bytes = re
            .size_bytes
            .captures(block)
            .and_then(|caps| caps[1].replace(',', "").parse::<u64>().ok());

        let peers = re
            .peers_title
            .captures(block)
            .or_else(|| re.peers_text.captures(block));
        let (seeders, leechers) = match peers {
            Some(caps) => (
                caps[1].replace(',', "").parse::<u64>().ok(),
                caps[2].replace(',', "").parse::<u64>().ok(),
            ),
            None => (None, None),
        };
        let published = re
            .submitted
            .captures(block)
            .map(|caps| decode_html_entities(&caps[1]));

        results.push(DiscoveryResult {
            source: "animetosho".into(),
            title: title.trim().to_string(),
            link,
            magnet,
            torrent_url,
            info_hash,
            size,
            size_bytes,
            seeders,
            leechers,
            downloads: None,
            category: None,
            published,
        });
    }

    Ok(results)
}

fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let Some(semi) = after.find(';').filter(|s| *s <= 12) else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|n| n.parse::<u32>().ok()))
                .and_then(char::from_u32),
        };
        if let Some(ch) = decoded {
            out.push(ch);
        } else {
            out.push_str(&after[..=semi]);
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Parse sizes like `6.6 GiB`, `700.1 MB` into bytes.
pub fn parse_size(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let split = raw
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(raw.len());
    let (number, unit) = raw.split_at(split);
    let value: f64 = number.trim().parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let unit = unit.trim().to_ascii_lowercase();
    let multiplier: f64 = match unit.as_str() {
        "b" | "" => 1.0,
        "kb" | "kib" => 1024.0,
        "mb" | "mib" => 1024.0 * 1024.0,
        "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((value * multiplier).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NYAA_FIXTURE: &str = r#"<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa" version="2.0">
      <channel><title>Nyaa</title>
        <item>
          <title>[SubsPlease] Frieren - 01 (1080p)</title>
          <link>https://nyaa.si/download/123.torrent</link>
          <guid isPermaLink="true">https://nyaa.si/view/123</guid>
          <pubDate>Sat, 12 Sep 2026 15:45:00 -0000</pubDate>
          <nyaa:seeders>51</nyaa:seeders>
          <nyaa:leechers>7</nyaa:leechers>
          <nyaa:downloads>2011</nyaa:downloads>
          <nyaa:infoHash>EF3E7AD1B12BDD9FC341691D8866CD1FA8374A4B</nyaa:infoHash>
          <nyaa:category>Anime - English-translated</nyaa:category>
          <nyaa:size>1.4 GiB</nyaa:size>
        </item>
      </channel></rss>"#;

    #[test]
    fn parses_nyaa_rss() {
        let items = parse_nyaa_rss(NYAA_FIXTURE, 10).unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.source, "nyaa");
        assert_eq!(item.title, "[SubsPlease] Frieren - 01 (1080p)");
        assert_eq!(item.seeders, Some(51));
        assert_eq!(item.leechers, Some(7));
        assert_eq!(item.downloads, Some(2011));
        assert_eq!(
            item.info_hash.as_deref(),
            Some("ef3e7ad1b12bdd9fc341691d8866cd1fa8374a4b")
        );
        assert!(item.magnet.as_deref().unwrap().starts_with("magnet:?xt=urn:btih:ef3e"));
        assert_eq!(item.torrent_url.as_deref(), Some("https://nyaa.si/download/123.torrent"));
        assert_eq!(item.size_bytes, Some((1.4 * 1024.0 * 1024.0 * 1024.0f64).round() as u64));
    }

    #[test]
    fn parses_animetosho_html() {
        let html = r#"<div class="home_list_entry home_list_entry_alt home_list_entry_compl_-1">
          <div class="date" title="Date/time submitted: 05/05/2026 20:50">20:50</div>
          <div class="size" title="Total file size: 33,343,733,854 bytes">31.05 GB</div>
          <div class="link"><a href="https://animetosho.org/view/test.n1">[9volt] Sousou no Frieren &amp; <wbr/>more</a></div>
          <div class="links"><a href="https://nyaa.si/download/1.torrent" class="dllink">Torrent</a>/<a href="magnet:?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01&amp;tr=udp%3A%2F%2Ftracker.example%3A1337">Magnet</a> <span title="Seeders: 12 / Leechers: 3">[12&#8593;/3&#8595;]</span></div>
        </div>"#;
        let items = parse_animetosho_html(html, 10).unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.source, "animetosho");
        assert_eq!(item.title, "[9volt] Sousou no Frieren & more");
        assert_eq!(item.seeders, Some(12));
        assert_eq!(item.leechers, Some(3));
        assert_eq!(item.size, "31.05 GB");
        assert_eq!(item.size_bytes, Some(33_343_733_854));
        assert_eq!(item.seeders, Some(12));
        assert_eq!(item.torrent_url.as_deref(), Some("https://nyaa.si/download/1.torrent"));
        assert_eq!(
            item.info_hash.as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef01")
        );
        assert_eq!(item.published.as_deref(), Some("05/05/2026 20:50"));
    }

    #[test]
    fn decodes_entities_and_strips_tags() {
        assert_eq!(decode_html_entities("a &amp; b &#x41; &#66;"), "a & b A B");
        assert_eq!(strip_tags("hello <b>world</b>"), "hello world");
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("1 GiB"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_size("512.5 MB"), Some((512.5 * 1024.0 * 1024.0) as u64));
        assert_eq!(parse_size("bogus"), None);
    }
}

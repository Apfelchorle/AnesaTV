//! Rank torrent releases for an AniList/MAL anime episode.
//!
//! The UI has a single torrent source: it knows an anime's titles and the
//! selected episode, searches the public indexes through [`crate::discover`],
//! and needs a short ranked list of releases that plausibly contain it. The
//! release-title parser and the scoring rules here are deliberately pure and
//! unit tested; only [`search`] touches the network.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;
use tokio::time::Instant;

use crate::discover::{self, DiscoveryResult};

const MAX_QUERIES: usize = 3;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_TITLES_USED: usize = 3;
const RESULTS_PER_QUERY: usize = 25;
const MAX_QUERY_LEN: usize = 190;

/// What the UI is looking for.
#[derive(Debug, Clone)]
pub struct MatchQuery {
    pub titles: Vec<String>,
    pub episode: u32,
    pub episode_count: u32,
    pub year: u32,
    pub format: String,
    pub quality: u32,
    pub limit: usize,
}

impl MatchQuery {
    pub fn is_movie(&self) -> bool {
        let format = self.format.trim().to_ascii_uppercase();
        format == "MOVIE" || self.episode_count == 1
    }
}

/// One ranked release.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchResult {
    pub title: String,
    pub link: String,
    pub magnet: Option<String>,
    pub torrent_url: Option<String>,
    pub info_hash: Option<String>,
    pub size: String,
    pub size_bytes: Option<u64>,
    pub seeders: Option<u64>,
    pub leechers: Option<u64>,
    pub parsed: ParsedRelease,
    pub score: f64,
    pub reasons: Vec<String>,
}

/// Fields extracted from a release title.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedRelease {
    pub title: String,
    pub episode: Option<u32>,
    pub episode_end: Option<u32>,
    pub batch: bool,
    pub season: Option<u32>,
    pub year: Option<u32>,
    pub resolution: Option<u32>,
    pub group: Option<String>,
    pub source: Option<String>,
    pub audio: Option<String>,
}

// ---------------------------------------------------------------------------
// Release title parsing
// ---------------------------------------------------------------------------

fn re_group() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*\[([^\]]{1,64})\]").unwrap())
}

fn re_resolution() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(\d{3,4})p\b|\b(4k)\b").unwrap())
}

fn re_year() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(19\d{2}|20\d{2})\b").unwrap())
}

fn re_season() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bS(\d{1,2})\b|\bSeason\s*(\d{1,2})\b|\b(\d{1,2})(?:st|nd|rd|th)\s+Season\b")
            .unwrap()
    })
}

fn re_se() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bS\d{1,2}E(\d{1,4})(?:v\d)?\b").unwrap())
}

fn re_range() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\s\[\(])(\d{1,4})(?:v\d)?\s*[-~]\s*(\d{1,4})(?:v\d)?(?:[\s\]\)]|$)")
            .unwrap()
    })
}

fn re_dash_episode() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s-\s(\d{1,4})(?:v\d)?(?:\s|\[|\(|$)").unwrap())
}

fn re_ep_word() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bE(?:P|pisode)?\s*(\d{1,4})(?:v\d)?\b").unwrap())
}

fn re_bracket_episode() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\s*(\d{1,4})(?:v\d)?\s*\]").unwrap())
}

fn re_trailing_episode() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:^|\s)(\d{1,4})(?:v\d)?\s*(?:\[|\(|$)").unwrap())
}

fn re_brackets() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)").unwrap())
}

fn re_junk() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?ix)\b(
                batch|complete|uncensored|repack|v2|v3|
                x264|x265|h264|h265|hevc|avc|av1|10bit|8bit|
                aac|ac3|eac3|flac|opus|mp3|ddp|5\.1|2\.0|
                web|webdl|web-dl|webrip|bluray|blu-ray|bd|bdrip|brrip|dvd|dvdrip|tv|tvrip|hdrip|
                multi|multisub|dual|audio|dub|sub|subbed|dubbed|hardsub|softsub|raw|
                eng|english|jpn|japanese|jap
            )\b",
        )
        .unwrap()
    })
}

fn re_source() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(blu-?ray|bd(?:rip)?|web-?dl|webrip|web|tv|dvd)\b").unwrap())
}

fn re_audio() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(dual[\s-]?audio|multi[\s-]?audio|dub(?:bed)?|raw)\b").unwrap())
}

fn cap_u32(caps: &regex::Captures, index: usize) -> Option<u32> {
    caps.get(index).and_then(|m| m.as_str().parse::<u32>().ok())
}

fn plausible_episode(value: u32) -> bool {
    value > 0
        && value < 1900
        && !matches!(value, 360 | 480 | 720 | 1080 | 2160)
}

/// Find the first episode marker: `(start, episode, end?, is_range)`.
fn find_episode(text: &str) -> Option<(usize, u32, Option<u32>, bool)> {
    if let Some(caps) = re_se().captures(text) {
        if let (Some(episode), Some(m)) = (cap_u32(&caps, 1), caps.get(0)) {
            return Some((m.start(), episode, None, false));
        }
    }
    if let Some(caps) = re_range().captures(text) {
        if let (Some(start), Some(end), Some(m)) =
            (cap_u32(&caps, 1), cap_u32(&caps, 2), caps.get(0))
        {
            if end >= start && plausible_episode(start) && plausible_episode(end) {
                return Some((m.start(), start, Some(end), end > start));
            }
        }
    }
    if let Some(caps) = re_dash_episode().captures(text) {
        if let (Some(episode), Some(m)) = (cap_u32(&caps, 1), caps.get(0)) {
            if plausible_episode(episode) {
                return Some((m.start(), episode, None, false));
            }
        }
    }
    if let Some(caps) = re_ep_word().captures(text) {
        if let (Some(episode), Some(m)) = (cap_u32(&caps, 1), caps.get(0)) {
            if plausible_episode(episode) {
                return Some((m.start(), episode, None, false));
            }
        }
    }
    if let Some(caps) = re_bracket_episode().captures(text) {
        if let (Some(episode), Some(m)) = (cap_u32(&caps, 1), caps.get(0)) {
            if plausible_episode(episode) {
                return Some((m.start(), episode, None, false));
            }
        }
    }
    if let Some(caps) = re_trailing_episode().captures(text) {
        if let (Some(episode), Some(m)) = (cap_u32(&caps, 1), caps.get(0)) {
            if plausible_episode(episode) {
                return Some((m.start(), episode, None, false));
            }
        }
    }
    None
}

fn strip_video_extension(text: &str) -> &str {
    const EXTS: &[&str] = &[
        ".mkv", ".mp4", ".avi", ".ts", ".m2ts", ".webm", ".mov", ".m4v", ".ogv", ".flv",
    ];
    let lower = text.to_ascii_lowercase();
    for ext in EXTS {
        if lower.ends_with(ext) {
            return &text[..text.len() - ext.len()];
        }
    }
    text
}

fn clean_title(text: &str, season: Option<u32>) -> String {
    let mut value = re_brackets().replace_all(text, " ").to_string();
    value = re_resolution().replace_all(&value, " ").to_string();
    value = re_year().replace_all(&value, " ").to_string();
    value = re_source().replace_all(&value, " ").to_string();
    value = re_audio().replace_all(&value, " ").to_string();
    value = re_junk().replace_all(&value, " ").to_string();
    if let Some(season) = season {
        for marker in [
            format!("S{season:02}"),
            format!("S{season}"),
            format!("Season {season}"),
            format!("{season}nd Season"),
            format!("{season}rd Season"),
            format!("{season}th Season"),
            format!("{season}st Season"),
        ] {
            value = value.replace(&marker, " ");
        }
    }
    value = value.replace(['.', '_'], " ");
    let trimmed = value
        .trim_matches(|c: char| !c.is_alphanumeric())
        .trim()
        .to_string();
    trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse a release or file name into the fields used for ranking.
pub fn parse_release(name: &str) -> ParsedRelease {
    let mut parsed = ParsedRelease::default();
    let mut text = name.trim().to_string();

    if let Some(caps) = re_group().captures(&text) {
        parsed.group = caps
            .get(1)
            .map(|m| m.as_str().trim().to_string())
            .filter(|group| !group.is_empty());
        if let Some(whole) = caps.get(0) {
            text = text[whole.end()..].trim().to_string();
        }
    }
    text = strip_video_extension(&text).replace('_', " ");

    if let Some(caps) = re_resolution().captures(&text) {
        let value = caps
            .get(1)
            .map(|m| m.as_str().to_string())
            .or_else(|| caps.get(2).map(|m| m.as_str().to_string()))
            .unwrap_or_default()
            .to_ascii_lowercase();
        parsed.resolution = match value.as_str() {
            "2160" | "4k" => Some(2160),
            "1080" => Some(1080),
            "720" => Some(720),
            "480" => Some(480),
            "360" => Some(360),
            _ => None,
        };
    }
    if let Some(caps) = re_year().captures(&text) {
        parsed.year = cap_u32(&caps, 1);
    }
    if let Some(caps) = re_season().captures(&text) {
        for index in 1..=3 {
            if let Some(season) = cap_u32(&caps, index) {
                parsed.season = Some(season);
                break;
            }
        }
    }
    if let Some(caps) = re_source().captures(&text) {
        parsed.source = caps.get(1).map(|m| {
            let source = m.as_str().to_ascii_uppercase();
            if source.starts_with("BLU") || source.starts_with("BD") {
                "BD".to_string()
            } else if source.starts_with("WEB") {
                "WEB".to_string()
            } else if source.starts_with("TV") {
                "TV".to_string()
            } else {
                "DVD".to_string()
            }
        });
    }
    if let Some(caps) = re_audio().captures(&text) {
        let audio = caps.get(1).map(|m| m.as_str().to_ascii_lowercase()).unwrap_or_default();
        parsed.audio = Some(if audio.contains("dual") || audio.contains("multi") {
            "multi".to_string()
        } else if audio.starts_with("dub") {
            "dub".to_string()
        } else {
            "raw".to_string()
        });
    }

    let mut title_end = text.len();
    if let Some((start, episode, end, is_range)) = find_episode(&text) {
        parsed.episode = Some(episode);
        parsed.episode_end = end;
        parsed.batch = is_range;
        title_end = start;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("batch") || lower.contains("complete") {
        parsed.batch = true;
    }

    let title = clean_title(&text[..title_end.min(text.len())], parsed.season);
    parsed.title = if title.is_empty() {
        clean_title(&text, parsed.season)
    } else {
        title
    };
    parsed
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

fn normalize_title(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Similarity in `0.0..=1.0`, favouring title recall over exact token order.
fn title_similarity(query: &str, release: &str) -> f64 {
    let query = normalize_title(query);
    let release = normalize_title(release);
    if query.is_empty() || release.is_empty() {
        return 0.0;
    }
    if query == release {
        return 1.0;
    }
    let query_words: HashSet<&str> = query.split_whitespace().collect();
    let release_words: HashSet<&str> = release.split_whitespace().collect();
    if release.contains(&query) || query.contains(&release) {
        return 0.9;
    }
    if query_words.is_empty() {
        return 0.0;
    }
    let intersection = query_words.intersection(&release_words).count() as f64;
    let union = query_words.union(&release_words).count() as f64;
    let recall = intersection / query_words.len() as f64;
    let jaccard = if union > 0.0 { intersection / union } else { 0.0 };
    (0.55 * recall + 0.45 * jaccard).min(0.85)
}

fn rank(query: &MatchQuery, item: &DiscoveryResult) -> Option<MatchResult> {
    let parsed = parse_release(&item.title);
    let similarity = query
        .titles
        .iter()
        .map(|title| title_similarity(title, &parsed.title))
        .fold(0.0, f64::max);
    if similarity < 0.5 {
        return None;
    }

    let mut score = similarity * 0.6;
    let mut reasons = vec![format!("title {similarity:.2}")];

    if query.is_movie() {
        score += 0.2;
    } else {
        let start = parsed.episode;
        let end = parsed.episode_end.or(start).unwrap_or(0);
        match start {
            Some(episode) if episode == query.episode => {
                score += 0.3;
                reasons.push("exact episode".into());
            }
            Some(_) if parsed.batch && start.unwrap_or(0) <= query.episode && end >= query.episode => {
                /* Valid, but a whole batch is a worse fit for one episode. */
                score += 0.2 - 0.08;
                reasons.push("batch contains episode".into());
            }
            None if parsed.batch => {
                score += 0.1 - 0.08;
                reasons.push("batch without episode number".into());
            }
            _ => return None,
        }
    }

    if query.year > 0 {
        if let Some(year) = parsed.year {
            if year == query.year {
                score += 0.05;
                reasons.push("year matches".into());
            } else if year.abs_diff(query.year) <= 1 {
                score += 0.02;
            } else {
                score -= 0.15;
            }
        }
    }

    if query.quality > 0 {
        match parsed.resolution {
            Some(resolution) if resolution == query.quality => {
                score += 0.1;
                reasons.push("preferred quality".into());
            }
            Some(resolution) if resolution > query.quality => score += 0.04,
            Some(_) => score -= 0.06,
            None => {}
        }
    }

    if let Some(seeders) = item.seeders {
        score += ((seeders as f64 + 1.0).ln() / 50.0).min(0.2);
        if seeders == 0 {
            score -= 0.1;
        }
    }

    if let Some(size) = item.size_bytes {
        let episodes = parsed
            .episode_end
            .unwrap_or(parsed.episode.unwrap_or(1))
            .saturating_sub(parsed.episode.unwrap_or(1))
            + 1;
        let per_episode = if parsed.batch && episodes > 1 {
            size / u64::from(episodes)
        } else {
            size
        };
        if per_episode < 30 * 1024 * 1024 {
            score -= 0.15;
        } else if per_episode > 4 * 1024 * 1024 * 1024 {
            score -= 0.1;
        }
    }

    if parsed.audio.as_deref() == Some("raw") {
        score -= 0.05;
    }

    score = (score * 1000.0).round() / 1000.0;

    Some(MatchResult {
        title: item.title.clone(),
        link: item.link.clone(),
        magnet: item.magnet.clone(),
        torrent_url: item.torrent_url.clone(),
        info_hash: item.info_hash.clone(),
        size: item.size.clone(),
        size_bytes: item.size_bytes,
        seeders: item.seeders,
        leechers: item.leechers,
        parsed,
        score,
        reasons,
    })
}

fn push_query(out: &mut Vec<String>, value: String) {
    let value = value.trim().to_string();
    if value.len() < 3 || value.len() > MAX_QUERY_LEN {
        return;
    }
    if !out.iter().any(|existing| existing == &value) {
        out.push(value);
    }
}

fn build_queries(query: &MatchQuery) -> Vec<String> {
    let mut out = Vec::new();
    for title in query.titles.iter().take(MAX_TITLES_USED) {
        let title = title.trim();
        if title.len() < 3 {
            continue;
        }
        if !query.is_movie() && query.episode > 0 {
            push_query(&mut out, format!("{title} {:02}", query.episode));
        }
        push_query(&mut out, title.to_string());
        if out.len() >= MAX_QUERIES {
            break;
        }
    }
    out.truncate(MAX_QUERIES);
    out
}

/// Search the public indexes and return the best releases for the query.
pub async fn search(
    client: &reqwest::Client,
    query: &MatchQuery,
) -> Result<Vec<MatchResult>, String> {
    let queries = build_queries(query);
    if queries.is_empty() {
        return Err("No usable titles for torrent search".into());
    }

    let deadline = Instant::now() + SEARCH_TIMEOUT;
    let mut seen = HashSet::new();
    let mut collected: Vec<DiscoveryResult> = Vec::new();
    let mut last_error: Option<String> = None;
    for search_query in queries {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_error = Some("Torrent search timed out".into());
            break;
        }
        match tokio::time::timeout(
            remaining,
            discover::search(client, "all", &search_query, RESULTS_PER_QUERY),
        )
        .await
        {
            Ok(Ok(items)) => {
                for item in items {
                    let key = item
                        .info_hash
                        .clone()
                        .unwrap_or_else(|| item.link.clone());
                    if seen.insert(key) {
                        collected.push(item);
                    }
                }
            }
            Ok(Err(error)) => last_error = Some(error),
            Err(_) => {
                last_error = Some("Torrent search timed out".into());
                break;
            }
        }
    }

    let mut ranked: Vec<MatchResult> = collected
        .iter()
        .filter_map(|item| rank(query, item))
        .collect();
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)))
    });
    ranked.truncate(query.limit.clamp(1, 30));

    if ranked.is_empty() {
        if let Some(error) = last_error {
            return Err(format!("No matching torrents ({error})"));
        }
    }
    Ok(ranked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, seeders: u64) -> DiscoveryResult {
        DiscoveryResult {
            source: "nyaa".into(),
            title: title.into(),
            link: format!("https://nyaa.si/view/{seeders}"),
            magnet: Some(format!("magnet:?xt=urn:btih:{:040x}", seeders)),
            torrent_url: None,
            info_hash: Some(format!("{:040x}", seeders)),
            size: "1.0 GiB".into(),
            size_bytes: Some(1024 * 1024 * 1024),
            seeders: Some(seeders),
            leechers: Some(1),
            downloads: None,
            category: None,
            published: None,
        }
    }

    fn query() -> MatchQuery {
        MatchQuery {
            titles: vec!["Sousou no Frieren".into(), "Frieren".into()],
            episode: 5,
            episode_count: 28,
            year: 2023,
            format: "TV".into(),
            quality: 1080,
            limit: 10,
        }
    }

    #[test]
    fn parses_common_release_names() {
        let parsed = parse_release("[SubsPlease] Frieren - 01 (1080p) [ABCD1234].mkv");
        assert_eq!(parsed.title, "Frieren");
        assert_eq!(parsed.episode, Some(1));
        assert_eq!(parsed.resolution, Some(1080));
        assert_eq!(parsed.group.as_deref(), Some("SubsPlease"));
        assert!(!parsed.batch);

        let parsed = parse_release("[Group] Sousou no Frieren S01 (01-28) [1080p]");
        assert!(parsed.batch);
        assert_eq!(parsed.episode, Some(1));
        assert_eq!(parsed.episode_end, Some(28));
        assert_eq!(parsed.season, Some(1));
        assert_eq!(parsed.resolution, Some(1080));

        let parsed = parse_release("Frieren Beyond Journeys End - 12 [720p]");
        assert_eq!(parsed.episode, Some(12));
        assert_eq!(parsed.resolution, Some(720));

        let parsed = parse_release("[Group] One Piece 1000-1100 [1080p]");
        assert_eq!(parsed.episode, Some(1000));
        assert_eq!(parsed.episode_end, Some(1100));
        assert!(parsed.batch);

        let parsed = parse_release("[Group] Kimi no Na wa (2016) [BD 1080p]");
        assert_eq!(parsed.title, "Kimi no Na wa");
        assert_eq!(parsed.year, Some(2016));
        assert_eq!(parsed.episode, None);
    }

    #[test]
    fn ranks_exact_episode_over_batch() {
        let query = query();
        let exact = rank(&query, &item("[Group] Frieren - 05 [1080p]", 10)).unwrap();
        let batch = rank(&query, &item("[Group] Frieren (01-28) [1080p]", 500)).unwrap();
        assert!(exact.score > 0.5);
        assert!(exact.score > batch.score, "{} vs {}", exact.score, batch.score);

        let wrong = rank(&query, &item("[Group] Frieren - 07 [1080p]", 100));
        assert!(wrong.is_none());
    }

    #[test]
    fn rejects_unrelated_titles() {
        assert!(rank(&query(), &item("[Group] Naruto - 05 [1080p]", 100)).is_none());
    }

    #[test]
    fn builds_bounded_queries() {
        let mut query = query();
        query.titles = vec![
            "Sousou no Frieren".into(),
            "Frieren".into(),
            "Frieren: Beyond Journey's End".into(),
            "Ignored Extra Title".into(),
        ];
        let queries = build_queries(&query);
        assert!(queries.contains(&"Sousou no Frieren 05".to_string()));
        assert!(queries.contains(&"Sousou no Frieren".to_string()));
        assert!(queries.len() <= MAX_QUERIES);
        assert!(queries.iter().all(|query| query.len() <= MAX_QUERY_LEN));
    }
}

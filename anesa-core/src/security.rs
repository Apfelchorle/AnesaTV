//! Security helpers: strict URL allowlisting, path validation, and spawn hardening.
//!
//! Mirrors and hardens behavior from `hayase-electron/src/main/ipc.ts`:
//! - Electron used `url.startsWith(whitelisted)` which is vulnerable to prefix confusion.
//! - Player spawning only accepted `http://localhost:` URLs; keep that, but parse strictly.

use std::path::{Component, Path, PathBuf};
use url::{Host, Url};

/// Origins permitted for `shell.openExternal`-style navigation.
/// Keep in sync with interface expectations; prefer exact hosts over prefixes.
const ALLOWED_EXTERNAL_HOSTS: &[&str] = &[
    "anilist.co",
    "github.com",
    "myanimelist.net",
    "miru.watch",
    "hayase.app",
    "hayase.watch",
    "thewiki.moe",
    "kitsu.app",
];

/// Exact hosts the renderer may reach through the `proxy_fetch` RPC.
///
/// The UI is served from a strict same-origin CSP, so metadata APIs and the
/// cover images they return are fetched by the Rust core instead. Keep this an
/// exact-host list: no wildcards, no subdomains, no provider or app hosts.
const PROXY_FETCH_HOSTS: &[&str] = &[
    "graphql.anilist.co",
    "api.aniskip.com",
    "api.ani.zip",
    "api.myanimelist.net",
    "s4.anilist.co",
    "cdn.myanimelist.net",
    "api-cdn.myanimelist.net",
    "raw.githubusercontent.com",
    "artworks.thetvdb.com",
];

/// Subpaths that are explicitly allowed on multi-purpose hosts (e.g. GitHub sponsors only).
fn is_allowed_path(host: &str, path: &str) -> bool {
    match host {
        "github.com" => {
            path.starts_with("/Apfelchorle") || path.starts_with("/sponsors/ThaUnknown/")
        }
        // AniList/MAL/Kitsu links are intentionally broad for auth/profile flows.
        "anilist.co" | "myanimelist.net" | "kitsu.app" => true,
        // Project sites: allow any path, but only over https.
        "miru.watch" | "hayase.app" | "hayase.watch" | "thewiki.moe" => true,
        _ => false,
    }
}

/// Strict external URL validation.
/// - Requires `https` (no `http`, `file`, `javascript`, custom schemes).
/// - Requires an exact host match (subdomains rejected unless listed).
/// - Rejects credentials in URL.
/// - Enforces path rules for shared hosts.
pub fn validate_external_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "Invalid URL".to_string())?;

    if url.scheme() != "https" {
        return Err("Only https URLs may be opened externally".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with credentials are not allowed".into());
    }

    let host = match url.host() {
        Some(Host::Domain(d)) => d.to_ascii_lowercase(),
        _ => return Err("Only domain hosts are allowed".into()),
    };

    if !ALLOWED_EXTERNAL_HOSTS.iter().any(|h| *h == host) {
        return Err(format!("Host not allowed: {host}"));
    }
    if !is_allowed_path(&host, url.path()) {
        return Err("Path not allowed for this host".into());
    }

    Ok(url)
}

/// Validate a player-spawn URL: must be plain HTTP to loopback only.
/// Matches Electron behavior (`url.startsWith('http://localhost:')`) but parses the URL.
pub fn validate_player_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "Invalid player URL".to_string())?;

    if url.scheme() != "http" {
        return Err("Player URL must use http".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Player URL must not contain credentials".into());
    }

    let host_ok = match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if !host_ok {
        return Err("Player URL must target localhost/loopback".into());
    }
    // Require an explicit port to avoid ambiguous defaults.
    if url.port().is_none() {
        return Err("Player URL must include a port".into());
    }

    Ok(url)
}

/// Validate a user-selected download directory.
/// - Must be absolute.
/// - Must not be a filesystem root (mirrors Electron's root-directory guard).
/// - Must exist and be a directory.
/// - Rejects traversal components and NUL bytes.
pub fn validate_download_dir(raw: &str) -> Result<PathBuf, String> {
    if raw.contains('\0') {
        return Err("Invalid path".into());
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err("Download path must be absolute".into());
    }
    if path.parent().is_none() {
        return Err("Cannot use a filesystem root as download location".into());
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Path traversal is not allowed".into());
    }
    let meta = std::fs::metadata(&path).map_err(|_| "Download path does not exist".to_string())?;
    if !meta.is_dir() {
        return Err("Download path must be a directory".into());
    }
    Ok(path)
}

/// Validate an executable path selected for external playback.
/// - Absolute, exists, is a file (or macOS `.app` bundle directory).
/// - Rejects traversal/NUL.
pub fn validate_player_executable(raw: &str) -> Result<PathBuf, String> {
    if raw.contains('\0') {
        return Err("Invalid executable path".into());
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err("Player path must be absolute".into());
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Path traversal is not allowed".into());
    }
    let meta =
        std::fs::metadata(&path).map_err(|_| "Player executable does not exist".to_string())?;

    #[cfg(target_os = "macos")]
    {
        if meta.is_dir() && path.extension().and_then(|e| e.to_str()) == Some("app") {
            return Ok(path);
        }
    }

    if !meta.is_file() {
        return Err("Player path must be a file".into());
    }
    Ok(path)
}

/// Resolve the actual executable inside a macOS `.app` bundle, mirroring Electron behavior.
pub fn resolve_macos_app(path: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if path.extension().and_then(|e| e.to_str()) == Some("app") {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            return path.join("Contents").join("MacOS").join(name);
        }
    }
    path.to_path_buf()
}

/// Validate a raw infohash (40 or 64 hex chars).
pub fn validate_infohash(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    let is_hex = trimmed.len() == 40 || trimmed.len() == 64;
    if is_hex && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("Invalid infohash format".into())
    }
}

/// Reject unexpected torrent identifiers before they reach the backend.
/// Accepts 40/64-char hex infohashes or magnet URIs (backend performs deeper validation).
pub fn validate_torrent_identifier(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty torrent identifier".into());
    }
    if trimmed.starts_with("magnet:?") {
        // Ensure it has an xt=urn:btih parameter; do not fully parse here.
        if !trimmed.to_ascii_lowercase().contains("xt=urn:btih:") {
            return Err("Magnet URI missing btih infohash".into());
        }
        return Ok(());
    }
    validate_infohash(trimmed)
}

/// Validate a remote URL used for NZB/webseed fetching (SSRF defense).
/// - Requires `http` or `https`.
/// - Rejects credentials.
/// - Blocks literal loopback/private/link-local IP hosts.
/// - Hostname-based private resolution checks belong in the fetcher (DNS rebinding defense).
pub fn validate_remote_fetch_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "Invalid URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http(s) URLs may be fetched".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with credentials are not allowed".into());
    }

    if let Some(host) = url.host() {
        let allowed = match host {
            Host::Ipv4(ip) => is_public_ip(std::net::IpAddr::V4(ip)),
            Host::Ipv6(ip) => is_public_ip(std::net::IpAddr::V6(ip)),
            Host::Domain(_) => true,
        };
        if !allowed {
            return Err("Private/loopback addresses are not allowed".into());
        }
    }

    Ok(url)
}

/// Validate a metadata/image URL for the renderer proxy.
///
/// On top of [`validate_remote_fetch_url`] this requires https, a DNS hostname
/// (no IP literals), the default port, and an exact match against
/// [`PROXY_FETCH_HOSTS`]. Redirect hops are validated with the same function.
pub fn validate_proxy_fetch_url(raw: &str) -> Result<Url, String> {
    let url = validate_remote_fetch_url(raw)?;
    if url.scheme() != "https" {
        return Err("Proxy fetch requires https".into());
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err("Proxy fetch requires the default https port".into());
    }
    let host = match url.host() {
        Some(Host::Domain(domain)) => domain.trim_end_matches('.').to_ascii_lowercase(),
        Some(Host::Ipv4(_)) | Some(Host::Ipv6(_)) => {
            return Err("Proxy fetch requires a DNS hostname".into())
        }
        None => return Err("Proxy fetch URL is missing a host".into()),
    };
    if !PROXY_FETCH_HOSTS.iter().any(|allowed| *allowed == host) {
        return Err(format!("Host not allowed for proxy fetch: {host}"));
    }
    Ok(url)
}

/// Returns true only for globally routable unicast addresses.
///
/// This is the shared SSRF boundary for every Rust-side network client, the
/// librqbit SOCKS5 egress filter and the torrent P2P blocklist. Keeping one
/// conservative predicate avoids drift where one path allows a special-use
/// prefix another path blocks.
pub(crate) fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ipv4) => is_public_ipv4(ipv4),
        std::net::IpAddr::V6(ipv6) => is_public_ipv6(ipv6),
    }
}

fn is_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    !(o[0] == 0 // 0.0.0.0/8 "this network"
        || o[0] == 10 // 10.0.0.0/8 private
        || o[0] == 127 // 127.0.0.0/8 loopback
        || (o[0] == 100 && (64..=127).contains(&o[1])) // 100.64.0.0/10 CGNAT
        || (o[0] == 169 && o[1] == 254) // 169.254.0.0/16 link-local
        || (o[0] == 172 && (16..=31).contains(&o[1])) // 172.16.0.0/12 private
        || (o[0] == 192 && o[1] == 168) // 192.168.0.0/16 private
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2)) // 192.0.0.0/24, 192.0.2.0/24
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 192.88.99.0/24 6to4 relay
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // 198.18.0.0/15 benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // 198.51.100.0/24 documentation
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // 203.0.113.0/24 documentation
        || o[0] >= 224) // multicast (224/4) and reserved/broadcast (240/4)
}

/// Reject IPv6 forms that can reach private/loopback IPv4 space, local
/// networks or special-use space. Only global unicast (2000::/3) is accepted,
/// minus Teredo, ORCHID, 6to4 and documentation prefixes.
fn is_public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let seg = ip.segments();
    if (seg[0] & 0xe000) != 0x2000 {
        return false;
    }
    if seg[0] == 0x2002 // 6to4
        // IETF Protocol Assignments (Teredo, benchmarking, AMT, AS112,
        // ORCHID/ORCHIDv2, DRIP, PCP/TURN anycast, ...).
        || (seg[0] == 0x2001 && seg[1] <= 0x01ff)
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
        || (seg[0] == 0x3fff && (seg[1] & 0xf000) == 0) // documentation
    {
        return false;
    }
    true
}

/// Entry for the librqbit P2P blocklist file, covering exactly the
/// non-public ranges rejected by [`is_public_ip`].
pub(crate) const P2P_BLOCKLIST_RANGES: &[(&str, &str)] = &[
    ("0.0.0.0", "0.255.255.255"),
    ("10.0.0.0", "10.255.255.255"),
    ("100.64.0.0", "100.127.255.255"),
    ("127.0.0.0", "127.255.255.255"),
    ("169.254.0.0", "169.254.255.255"),
    ("172.16.0.0", "172.31.255.255"),
    ("192.0.0.0", "192.0.0.255"),
    ("192.0.2.0", "192.0.2.255"),
    ("192.88.99.0", "192.88.99.255"),
    ("192.168.0.0", "192.168.255.255"),
    ("198.18.0.0", "198.19.255.255"),
    ("198.51.100.0", "198.51.100.255"),
    ("203.0.113.0", "203.0.113.255"),
    ("224.0.0.0", "255.255.255.255"),
    // Everything outside global unicast 2000::/3 is non-public.
    ("::", "1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
    ("2001::", "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff"),
    ("2001:db8::", "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff"),
    ("2002::", "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
    ("3fff::", "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff"),
    ("4000::", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_prefix_confusion() {
        assert!(validate_external_url("https://hayase.app.evil.example/").is_err());
        assert!(validate_external_url("https://hayase.app/").is_ok());
    }

    #[test]
    fn rejects_non_https_and_credentials() {
        assert!(validate_external_url("http://hayase.app/").is_err());
        assert!(validate_external_url("https://user:pass@hayase.app/").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn github_only_sponsors_path() {
        assert!(validate_external_url("https://github.com/sponsors/ThaUnknown/").is_ok());
        assert!(validate_external_url("https://github.com/evil/repo").is_err());
    }

    #[test]
    fn player_url_loopback_only() {
        assert!(validate_player_url("http://localhost:7344/video").is_ok());
        assert!(validate_player_url("http://127.0.0.1:7344/video").is_ok());
        assert!(validate_player_url("http://evil.example:7344/video").is_err());
        assert!(validate_player_url("https://localhost:7344/video").is_err());
        assert!(validate_player_url("http://localhost/video").is_err());
    }

    #[test]
    fn torrent_identifier_shapes() {
        assert!(validate_torrent_identifier("0123456789abcdef0123456789abcdef01234567").is_ok());
        assert!(validate_torrent_identifier("magnet:?xt=urn:btih:abc&dn=x").is_ok());
        assert!(validate_torrent_identifier("https://example.com/a.torrent").is_err());
        assert!(validate_torrent_identifier("nope").is_err());
    }

    #[test]
    fn proxy_fetch_is_exact_host_https() {
        assert!(validate_proxy_fetch_url("https://graphql.anilist.co/").is_ok());
        assert!(validate_proxy_fetch_url("https://api.aniskip.com/v2/skip-times/1/1").is_ok());
        assert!(validate_proxy_fetch_url("https://s4.anilist.co/file/anilistcdn/x.jpg").is_ok());
        assert!(validate_proxy_fetch_url("https://cdn.myanimelist.net/images/anime/1.jpg").is_ok());
        assert!(validate_proxy_fetch_url(
            "https://raw.githubusercontent.com/Apfelchorle/AnesaTV/main/tools/ppic/ppic.json"
        )
        .is_ok());
        assert!(validate_proxy_fetch_url(
            "https://artworks.thetvdb.com/banners/episodes/123/evl-456.jpg"
        )
        .is_ok());
        assert!(validate_proxy_fetch_url("http://graphql.anilist.co/").is_err());
        assert!(validate_proxy_fetch_url("https://graphql.anilist.co.evil.example/").is_err());
        assert!(validate_proxy_fetch_url("https://evil.example/").is_err());
        assert!(validate_proxy_fetch_url("https://sub.graphql.anilist.co/").is_err());
        assert!(validate_proxy_fetch_url("https://user:pass@graphql.anilist.co/").is_err());
        assert!(validate_proxy_fetch_url("https://graphql.anilist.co:8443/").is_err());
        assert!(validate_proxy_fetch_url("https://127.0.0.1/").is_err());
        assert!(validate_proxy_fetch_url("https://[::1]/").is_err());
        assert!(validate_proxy_fetch_url("file:///etc/passwd").is_err());
        assert!(validate_proxy_fetch_url("not a url").is_err());
    }

    #[test]
    fn remote_fetch_blocks_private_hosts() {
        assert!(validate_remote_fetch_url("https://example.com/a.nzb").is_ok());
        assert!(validate_remote_fetch_url("http://127.0.0.1:8080/a.nzb").is_err());
        assert!(validate_remote_fetch_url("http://192.168.1.10/a.nzb").is_err());
        assert!(validate_remote_fetch_url("file:///etc/passwd").is_err());
        // IPv6 forms that reach local/private IPv4 space or local networks.
        assert!(validate_remote_fetch_url("http://[::ffff:127.0.0.1]/a").is_err());
        assert!(validate_remote_fetch_url("http://[fd00::1]/a").is_err());
        assert!(validate_remote_fetch_url("http://[fe80::1]/a").is_err());
        assert!(validate_remote_fetch_url("http://[2002:7f00:1::]/a").is_err());
        assert!(validate_remote_fetch_url("http://[64:ff9b::7f00:1]/a").is_err());
    }
}

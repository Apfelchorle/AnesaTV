//! DNS-over-HTTPS resolver for the Rust HTTP clients.
//!
//! Electron configures Chromium's host resolver with
//! `app.configureHostResolver`. Tauri does not expose that API, so the setting is
//! applied to every Rust-side HTTP client instead. Requests made directly by the
//! webview still use the operating-system resolver; anything that must honour the
//! setting goes through the Rust proxy.
//!
//! The resolver uses the JSON DoH API (`application/dns-json`). Known providers
//! are bootstrapped through a fixed IP so they work even when the system resolver
//! is blocked; unknown endpoints fall back to the system resolver for the DoH
//! hostname itself. Queries fall back to the system resolver on transport errors,
//! but not on a valid NXDOMAIN/NODATA answer.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::Deserialize;
use url::Url;

const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MIN_TTL: Duration = Duration::from_secs(30);
const MAX_TTL: Duration = Duration::from_secs(3600);
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;

/// Bootstrap addresses for the providers users are most likely to select.
/// The endpoint hostname is pinned to one of these with `ClientBuilder::resolve`,
/// which keeps TLS SNI and certificate validation on the real hostname.
const BOOTSTRAP: &[(&str, &str)] = &[
    ("cloudflare-dns.com", "1.1.1.1"),
    ("one.one.one.one", "1.1.1.1"),
    ("dns.google", "8.8.8.8"),
    ("dns.quad9.net", "9.9.9.9"),
    ("doh.opendns.com", "208.67.222.222"),
];

#[derive(Debug, Clone)]
struct CacheEntry {
    addresses: Vec<IpAddr>,
    expires: Instant,
}

struct Inner {
    endpoint: Url,
    client: reqwest::Client,
    cache: Mutex<HashMap<(String, bool), CacheEntry>>,
}

/// A `reqwest` DNS resolver backed by a DoH JSON endpoint.
#[derive(Clone)]
pub struct DohResolver {
    inner: Arc<Inner>,
}

impl DohResolver {
    pub fn new(endpoint: &str) -> Result<Self, String> {
        let endpoint = Url::parse(endpoint).map_err(|error| format!("Invalid DoH URL: {error}"))?;
        if endpoint.scheme() != "https" {
            return Err("DoH URL must use https".into());
        }
        if endpoint.host_str().is_none() {
            return Err("DoH URL is missing a host".into());
        }
        if !endpoint.username().is_empty() || endpoint.password().is_some() {
            return Err("DoH URL must not contain credentials".into());
        }
        if endpoint.port().is_some_and(|port| port != 443) {
            return Err("DoH URL must use the default https port".into());
        }

        let host = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
        let mut builder = reqwest::Client::builder()
            .timeout(QUERY_TIMEOUT)
            .connect_timeout(QUERY_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("anesa-doh/0.1");

        // Pin known provider hostnames to an address so DoH can bootstrap even
        // when the system resolver is blocked. TLS still uses the hostname.
        if let Some(ip) = bootstrap_ip(&host) {
            builder = builder.resolve(&host, SocketAddr::new(ip, 443));
        }

        let client = builder
            .build()
            .map_err(|error| format!("Failed to build DoH client: {error}"))?;

        Ok(Self {
            inner: Arc::new(Inner {
                endpoint,
                client,
                cache: Mutex::new(HashMap::new()),
            }),
        })
    }
}

impl Resolve for DohResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let inner = self.inner.clone();
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addresses = inner.resolve_host(&host).await?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

impl Inner {
    async fn resolve_host(&self, host: &str) -> Result<Vec<SocketAddr>, BoxError> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, 0)]);
        }
        if is_local_name(host) {
            return system_resolve(host).await;
        }

        let mut addresses = Vec::new();
        let mut transport_error = None;

        let (ipv4, ipv6) = tokio::join!(
            self.lookup(host, "A", false),
            self.lookup(host, "AAAA", true)
        );
        for result in [ipv4, ipv6] {
            match result {
                Ok(ips) => addresses.extend(ips.into_iter().map(|ip| SocketAddr::new(ip, 0))),
                Err(error) => {
                    if transport_error.is_none() {
                        transport_error = Some(error);
                    }
                }
            }
        }

        if addresses.is_empty() {
            if let Some(error) = transport_error {
                log::debug!("DoH lookup for {host} failed ({error}); using system resolver");
                return system_resolve(host).await;
            }
        }

        Ok(addresses)
    }

    async fn lookup(
        &self,
        host: &str,
        record_type: &str,
        ipv6: bool,
    ) -> Result<Vec<IpAddr>, BoxError> {
        let key = (host.to_string(), ipv6);
        if let Some(addresses) = self.cached(&key) {
            return Ok(addresses);
        }

        let mut url = self.endpoint.clone();
        url.query_pairs_mut()
            .append_pair("name", host)
            .append_pair("type", record_type);

        let response = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/dns-json")
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(std::io::Error::other(format!("DoH HTTP {}", response.status())).into());
        }

        let body: DnsResponse = response.json().await?;
        let (addresses, ttl) = parse_response(&body, if ipv6 { TYPE_AAAA } else { TYPE_A })?;
        self.store(key, addresses.clone(), ttl);
        Ok(addresses)
    }

    fn cached(&self, key: &(String, bool)) -> Option<Vec<IpAddr>> {
        let cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
        cache
            .get(key)
            .filter(|entry| entry.expires > Instant::now())
            .map(|entry| entry.addresses.clone())
    }

    fn store(&self, key: (String, bool), addresses: Vec<IpAddr>, ttl: Duration) {
        let mut cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        cache.retain(|_, entry| entry.expires > now);
        cache.insert(
            key,
            CacheEntry {
                addresses,
                expires: now + ttl,
            },
        );
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Deserialize)]
struct DnsResponse {
    #[serde(rename = "Status")]
    status: i32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DnsAnswer>,
}

#[derive(Debug, Deserialize)]
struct DnsAnswer {
    #[serde(rename = "type")]
    record_type: u16,
    #[serde(rename = "TTL", default)]
    ttl: u32,
    data: String,
}

/// Parse a DoH JSON response for one record type.
///
/// Returns the addresses and a cache TTL. NXDOMAIN (status 3) and NODATA answers
/// are cached briefly as empty results so repeated lookups do not hammer the
/// provider, and so a valid negative answer does not silently fall back to the
/// system resolver.
fn parse_response(body: &DnsResponse, record_type: u16) -> Result<(Vec<IpAddr>, Duration), String> {
    match body.status {
        0 => {
            let mut addresses = Vec::new();
            let mut ttl = u32::MAX;
            for answer in &body.answer {
                if answer.record_type != record_type {
                    continue;
                }
                if let Ok(ip) = answer.data.parse::<IpAddr>() {
                    addresses.push(ip);
                    ttl = ttl.min(answer.ttl);
                }
            }

            let ttl = if addresses.is_empty() {
                NEGATIVE_TTL
            } else {
                Duration::from_secs(
                    ttl.min(MAX_TTL.as_secs() as u32)
                        .max(MIN_TTL.as_secs() as u32) as u64,
                )
            };
            Ok((addresses, ttl))
        }
        3 => Ok((Vec::new(), NEGATIVE_TTL)),
        status => Err(format!("DoH query failed with status {status}")),
    }
}

fn bootstrap_ip(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    BOOTSTRAP
        .iter()
        .find(|(name, _)| *name == host)
        .and_then(|(_, ip)| ip.parse().ok())
}

fn is_local_name(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.ends_with(".local")
        || host.ends_with(".localhost")
}

async fn system_resolve(host: &str) -> Result<Vec<SocketAddr>, BoxError> {
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, 0))
        .await
        .map_err(|error| std::io::Error::other(format!("system DNS lookup failed: {error}")))?
        .collect();
    if addresses.is_empty() {
        return Err(std::io::Error::other("system DNS returned no addresses").into());
    }
    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(json: &str) -> DnsResponse {
        serde_json::from_str(json).expect("valid DNS JSON")
    }

    #[test]
    fn parses_a_records_and_clamps_ttl() {
        let body = response(
            r#"{"Status":0,"Answer":[
                {"name":"example.com","type":5,"TTL":300,"data":"alias.example.com."},
                {"name":"example.com","type":1,"TTL":0,"data":"93.184.216.34"}
            ]}"#,
        );
        let (addresses, ttl) = parse_response(&body, TYPE_A).unwrap();
        assert_eq!(addresses, vec!["93.184.216.34".parse::<IpAddr>().unwrap()]);
        assert_eq!(ttl, MIN_TTL);
    }

    #[test]
    fn parses_aaaa_records_only() {
        let body = response(
            r#"{"Status":0,"Answer":[
                {"name":"example.com","type":1,"TTL":60,"data":"93.184.216.34"},
                {"name":"example.com","type":28,"TTL":120,"data":"2606:2800:220:1:248:1893:25c8:1946"}
            ]}"#,
        );
        let (addresses, ttl) = parse_response(&body, TYPE_AAAA).unwrap();
        assert_eq!(
            addresses,
            vec!["2606:2800:220:1:248:1893:25c8:1946"
                .parse::<IpAddr>()
                .unwrap()]
        );
        assert_eq!(ttl, Duration::from_secs(120));
    }

    #[test]
    fn clamps_large_ttl() {
        let body = response(
            r#"{"Status":0,"Answer":[{"name":"example.com","type":1,"TTL":999999,"data":"93.184.216.34"}]}"#,
        );
        let (_, ttl) = parse_response(&body, TYPE_A).unwrap();
        assert_eq!(ttl, MAX_TTL);
    }

    #[test]
    fn caches_nxdomain_as_negative() {
        let body = response(r#"{"Status":3}"#);
        let (addresses, ttl) = parse_response(&body, TYPE_A).unwrap();
        assert!(addresses.is_empty());
        assert_eq!(ttl, NEGATIVE_TTL);
    }

    #[test]
    fn caches_nodata_as_negative() {
        let body = response(r#"{"Status":0,"Answer":[]}"#);
        let (addresses, ttl) = parse_response(&body, TYPE_A).unwrap();
        assert!(addresses.is_empty());
        assert_eq!(ttl, NEGATIVE_TTL);
    }

    #[test]
    fn rejects_dns_error_status() {
        let body = response(r#"{"Status":2}"#);
        assert!(parse_response(&body, TYPE_A).is_err());
    }

    #[test]
    fn validates_endpoint() {
        assert!(DohResolver::new("https://cloudflare-dns.com/dns-query").is_ok());
        assert!(DohResolver::new("https://1.1.1.1/dns-query").is_ok());
        assert!(DohResolver::new("http://cloudflare-dns.com/dns-query").is_err());
        assert!(DohResolver::new("https://user:pass@cloudflare-dns.com/dns-query").is_err());
        assert!(DohResolver::new("https://cloudflare-dns.com:8443/dns-query").is_err());
    }

    #[test]
    fn bootstraps_known_providers() {
        assert_eq!(
            bootstrap_ip("cloudflare-dns.com"),
            Some("1.1.1.1".parse().unwrap())
        );
        assert_eq!(bootstrap_ip("dns.google"), Some("8.8.8.8".parse().unwrap()));
        assert_eq!(bootstrap_ip("example.com"), None);
    }

    #[tokio::test]
    #[ignore = "live network"]
    async fn resolves_with_cloudflare() {
        let resolver = DohResolver::new("https://cloudflare-dns.com/dns-query").unwrap();
        let name: Name = "example.com".parse().unwrap();
        let addresses: Vec<SocketAddr> = resolver.resolve(name).await.unwrap().collect();
        assert!(!addresses.is_empty());
    }
}

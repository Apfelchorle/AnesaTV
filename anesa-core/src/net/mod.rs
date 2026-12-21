//! Network plumbing shared by the Rust-side HTTP clients.
//!
//! Two concerns live here:
//!
//! * **DNS** — when DoH is enabled, every Rust client uses [`doh::DohResolver`].
//!   When it is disabled, a small system resolver implements the same trait so
//!   the client construction path stays identical.
//! * **CORS** — the proxy starts with a fixed allowlist and can be extended at
//!   runtime by `enableCORS` for extension-provided hosts.
//!
//! Both resolvers are wrapped in [`PublicResolver`], which drops loopback,
//! private, link-local, and other non-public addresses. The proxy is not a
//! general-purpose SSRF tool, even for hosts an extension asked to enable.

pub mod doh;
pub mod nat;
pub mod probe;

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Client;
use url::Url;

const MAX_DYNAMIC_CORS_HOSTS: usize = 32;

/// HTTP clients used by commands. Rebuilt when the DoH setting changes so the
/// new resolver applies to subsequent requests.
pub struct HttpClients {
    pub proxy: Client,
    pub updater: Client,
    resolver: Arc<dyn Resolve>,
}

/// Cheap, cloneable handle to the current [`HttpClients`]. Background tasks
/// (tracker scrape, incoming-connection probe) hold this instead of a snapshot
/// so a runtime DoH change takes effect on the next request.
#[derive(Clone)]
pub struct NetHandle {
    clients: Arc<RwLock<Arc<HttpClients>>>,
}

impl NetHandle {
    pub fn clients(&self) -> Arc<HttpClients> {
        self.clients
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

/// Managed Tauri state for Rust-side networking.
pub struct NetState {
    clients: Arc<RwLock<Arc<HttpClients>>>,
    cors: Arc<CorsAllowlist>,
}

impl NetState {
    pub fn new(doh: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            clients: Arc::new(RwLock::new(Arc::new(HttpClients::build(doh)?))),
            cors: Arc::new(CorsAllowlist::default()),
        })
    }

    pub fn clients(&self) -> Arc<HttpClients> {
        self.handle().clients()
    }

    pub fn handle(&self) -> NetHandle {
        NetHandle {
            clients: self.clients.clone(),
        }
    }

    /// Replace the clients with ones using the new resolver. Returns an error
    /// without changing the active clients if the DoH URL is invalid.
    pub fn set_doh(&self, doh: Option<&str>) -> Result<(), String> {
        let clients = HttpClients::build(doh)?;
        *self
            .clients
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Arc::new(clients);
        Ok(())
    }

    pub fn cors(&self) -> Arc<CorsAllowlist> {
        self.cors.clone()
    }
}

impl HttpClients {
    pub(crate) fn build(doh: Option<&str>) -> Result<Self, String> {
        let resolver = build_resolver(doh)?;

        let proxy = Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            // Redirects are followed manually so every hop is revalidated.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("AnimeTV/anesa-core/", env!("CARGO_PKG_VERSION")))
            .dns_resolver(resolver.clone())
            .build()
            .map_err(|error| format!("Failed to build proxy HTTP client: {error}"))?;

        let updater = Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .user_agent("anesa-updater")
            .dns_resolver(resolver.clone())
            .build()
            .map_err(|error| format!("Failed to build updater HTTP client: {error}"))?;

        Ok(Self {
            proxy,
            updater,
            resolver,
        })
    }

    /// Resolve a host with the active resolver while enforcing the public-IP
    /// filter. IP literals bypass DNS but are still checked. This is used by
    /// protocols that do not go through reqwest, notably UDP trackers and the
    /// DHT probe.
    pub async fn resolve_public(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !is_public_ip(ip) {
                return Err(format!("refusing non-public address: {host}"));
            }
            return Ok(vec![SocketAddr::new(ip, port)]);
        }

        let name: Name = host
            .parse()
            .map_err(|_| format!("invalid DNS name: {host}"))?;
        let addresses = self
            .resolver
            .resolve(name)
            .await
            .map_err(|error| format!("DNS resolution failed for {host}: {error}"))?;
        let resolved: Vec<SocketAddr> = addresses
            .map(|address| SocketAddr::new(address.ip(), port))
            .collect();
        if resolved.is_empty() {
            return Err(format!(
                "DNS resolution returned no public address for {host}"
            ));
        }
        Ok(resolved)
    }
}

fn build_resolver(doh: Option<&str>) -> Result<Arc<dyn Resolve>, String> {
    let base: Arc<dyn Resolve> = match doh.map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => Arc::new(doh::DohResolver::new(url)?),
        None => Arc::new(SystemResolver),
    };
    Ok(Arc::new(PublicResolver { inner: base }))
}

/// Resolver used when DoH is disabled. `tokio` performs the blocking
/// `getaddrinfo` call on its blocking pool.
struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|error| {
                    std::io::Error::other(format!("system DNS lookup failed: {error}"))
                })?
                .collect();
            if addresses.is_empty() {
                return Err(std::io::Error::other("system DNS returned no addresses").into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Wraps a resolver and removes addresses that must never be reached by the
/// proxy. The proxy only talks to public metadata/extension hosts.
struct PublicResolver {
    inner: Arc<dyn Resolve>,
}

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let inner = self.inner.clone();
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = inner
                .resolve(name)
                .await?
                .filter(|address| is_public_ip(address.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(
                    std::io::Error::other("host resolves only to non-public addresses").into(),
                );
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ipv4) => {
            let octets = ipv4.octets();
            !(ipv4.is_private()
                || ipv4.is_loopback()
                || ipv4.is_link_local()
                || ipv4.is_broadcast()
                || ipv4.is_documentation()
                || ipv4.is_unspecified()
                || ipv4.is_multicast()
                || octets[0] == 0
                || octets[0] >= 240
                // Carrier-grade NAT (100.64.0.0/10).
                || (octets[0] == 100 && (64..=127).contains(&octets[1])))
        }
        IpAddr::V6(ipv6) => {
            if let Some(ipv4) = ipv6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(ipv4));
            }
            !(ipv6.is_loopback()
                || ipv6.is_unspecified()
                || ipv6.is_multicast()
                || ipv6.is_unique_local()
                || ipv6.is_unicast_link_local())
        }
    }
}

/// Runtime allowlist for extension-provided CORS hosts. The fixed first-party
/// list stays in `proxy.rs`; this only holds hosts added by `enableCORS`.
#[derive(Default)]
pub struct CorsAllowlist {
    hosts: RwLock<HashSet<String>>,
}

impl CorsAllowlist {
    pub fn contains(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.hosts
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&host)
    }

    /// Validate and add exact hosts. Returns the hosts that were newly added.
    /// Validation happens before any insertion so a bad URL cannot leave the
    /// allowlist partially updated.
    pub fn add_urls(&self, urls: &[String]) -> Result<Vec<String>, String> {
        let validated: Vec<String> = urls
            .iter()
            .map(|raw| validate_cors_url(raw))
            .collect::<Result<_, _>>()?;

        let mut hosts = self
            .hosts
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let mut new_hosts = Vec::new();

        for host in validated {
            if hosts.contains(&host) || new_hosts.contains(&host) {
                continue;
            }
            new_hosts.push(host);
        }

        if hosts.len() + new_hosts.len() > MAX_DYNAMIC_CORS_HOSTS {
            return Err(format!(
                "Too many CORS hosts enabled (maximum {MAX_DYNAMIC_CORS_HOSTS})"
            ));
        }

        for host in &new_hosts {
            hosts.insert(host.clone());
        }

        Ok(new_hosts)
    }
}

fn validate_cors_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw).map_err(|_| format!("Invalid CORS URL: {raw}"))?;
    if url.scheme() != "https" {
        return Err(format!("CORS URL must use https: {raw}"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("CORS URL must not contain credentials: {raw}"));
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(format!("CORS URL must use the default https port: {raw}"));
    }

    let host = match url.host() {
        Some(url::Host::Domain(domain)) => domain.to_ascii_lowercase(),
        Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_)) => {
            return Err(format!(
                "CORS URL must use a DNS hostname, not an IP address: {raw}"
            ));
        }
        None => return Err(format!("CORS URL is missing a host: {raw}")),
    };
    let host = host.trim_end_matches('.').to_string();

    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".localhost")
        || !host.contains('.')
        || host.contains('*')
    {
        return Err(format!("CORS URL host is not a public domain: {raw}"));
    }

    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ip_filter_rejects_non_public_ranges() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.10.10",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                !is_public_ip(ip.parse().unwrap()),
                "{ip} should be rejected"
            );
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

    #[test]
    fn cors_allowlist_accepts_exact_https_hosts() {
        let cors = CorsAllowlist::default();
        let added = cors
            .add_urls(&[
                "https://cdn.example.com/file.mkv".into(),
                "https://cdn.example.com/other".into(),
            ])
            .unwrap();
        assert_eq!(added, vec!["cdn.example.com"]);
        assert!(cors.contains("cdn.example.com"));
        assert!(cors.contains("CDN.EXAMPLE.COM"));
        assert!(!cors.contains("example.com"));
    }

    #[test]
    fn cors_allowlist_rejects_unsafe_urls() {
        let cors = CorsAllowlist::default();
        for url in [
            "http://cdn.example.com/file",
            "https://127.0.0.1/file",
            "https://[::1]/file",
            "https://localhost/file",
            "https://printer.local/file",
            "https://user:pass@cdn.example.com/file",
            "https://cdn.example.com:8443/file",
            "https://intranet/file",
            "https://*.example.com/file",
        ] {
            assert!(
                cors.add_urls(&[url.into()]).is_err(),
                "{url} should be rejected"
            );
        }
    }

    #[test]
    fn cors_allowlist_is_capped() {
        let cors = CorsAllowlist::default();
        let urls: Vec<String> = (0..MAX_DYNAMIC_CORS_HOSTS)
            .map(|index| format!("https://host{index}.example.com/"))
            .collect();
        assert_eq!(cors.add_urls(&urls).unwrap().len(), MAX_DYNAMIC_CORS_HOSTS);
        assert!(cors
            .add_urls(&["https://one-too-many.example.com/".into()])
            .is_err());
    }

    #[tokio::test]
    #[ignore = "live network"]
    async fn doh_client_reaches_public_host() {
        let clients = HttpClients::build(Some("https://cloudflare-dns.com/dns-query")).unwrap();
        let response = clients
            .updater
            .get("https://example.com/")
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
    }
}

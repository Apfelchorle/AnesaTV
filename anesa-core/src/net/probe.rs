//! Incoming-connection reachability probe.
//!
//! Upstream starts a DHT node, asks the router for a NAT-PMP/UPnP mapping,
//! announces a test infohash and waits up to 30 seconds for another node to
//! send it a `get_peers` or `announce_peer` request. Receiving such a request
//! proves that the mapped UDP port is reachable from the public internet.
//!
//! `mainline` 8.0.1 exposes `RequestFilter` but does not re-export the request
//! enum variants needed to pattern-match the request type, so the filter
//! classifies the `Debug` representation instead. The strings it looks for
//! (`GetPeers(`, `AnnouncePeer(`) are stable across the 8.x series and the
//! filter ignores requests from non-public source addresses.

use std::net::{IpAddr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use futures::future::join_all;
use mainline::{Dht, Id, RequestFilter, RequestSpecific, ServerSettings};
use tokio::sync::mpsc;

use super::nat;
use super::HttpClients;

/// Matching upstream's 30-second wait.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

const PROBE_LEASE: Duration = Duration::from_secs(2 * 60);

/// Upstream's test infohash is 39 hex characters (19 bytes), so it cannot be
/// announced as a valid 20-byte BitTorrent infohash. Appending a zero keeps
/// the same prefix while giving `mainline` a valid SHA-1-sized id.
const TEST_INFOHASH: [u8; 20] = [
    0xdd, 0x82, 0x55, 0xec, 0xd7, 0xca, 0x55, 0xfb, 0x0b, 0xbf, 0x81, 0x32, 0x3d, 0x87, 0x06, 0x2d,
    0xb1, 0xf6, 0xd1, 0xc0,
];

const BOOTSTRAP_NODES: &[(&str, u16)] = &[
    ("router.bittorrent.com", 6881),
    ("dht.transmissionbt.com", 6881),
    ("dht.libtorrent.org", 25401),
    ("relay.pkarr.org", 6881),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub reachable: bool,
    /// The UDP port the DHT actually bound to. May differ from the requested
    /// port when the requested one was already in use.
    pub port: u16,
}

#[derive(Debug, Clone)]
struct ProbeFilter {
    tx: mpsc::UnboundedSender<SocketAddrV4>,
}

impl RequestFilter for ProbeFilter {
    fn allow_request(&self, request: &RequestSpecific, from: SocketAddrV4) -> bool {
        if !crate::net::is_public_ip(IpAddr::V4(*from.ip())) {
            return true;
        }

        let summary = format!("{request:?}");
        if is_probe_request(&summary) {
            let _ = self.tx.send(from);
        }
        true
    }
}

fn is_probe_request(debug: &str) -> bool {
    debug.contains("GetPeers(") || debug.contains("AnnouncePeer(")
}

/// Run a single reachability probe. Concurrent calls are serialized by the
/// backend because they all try to map the same port and start a DHT node.
pub async fn check_incoming_connections(
    clients: &HttpClients,
    requested_port: u16,
    timeout: Duration,
) -> ProbeOutcome {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let filter = ProbeFilter { tx };

    let Some(dht) = build_probe_dht(clients, requested_port, filter).await else {
        return ProbeOutcome {
            reachable: false,
            port: 0,
        };
    };

    let dht_async = dht.clone().as_async();
    let actual_port = dht_async.info().await.local_addr().port();

    let mapping = nat::map_ports(actual_port, PROBE_LEASE).await;
    if !mapping.enabled() {
        log::debug!(
            "Incoming probe on port {actual_port}: no automatic mapping; \
             a manual forward may still make the probe succeed"
        );
    }

    let test_id = Id::from_bytes(TEST_INFOHASH).expect("test infohash has 20 bytes");
    let announce_dht = dht_async.clone();
    let announce = tokio::spawn(async move {
        if let Err(error) = announce_dht.announce_peer(test_id, Some(actual_port)).await {
            log::debug!("DHT test announce failed: {error}");
        }
    });

    // The wait starts after setup, matching upstream's 30 s DHT window.
    let reachable = matches!(tokio::time::timeout(timeout, rx.recv()).await, Ok(Some(_)));

    announce.abort();
    drop(dht);
    if reachable {
        log::info!("Incoming connections reachable on UDP port {actual_port}");
    } else {
        log::debug!("No incoming DHT request observed on UDP port {actual_port}");
    }

    ProbeOutcome {
        reachable,
        port: actual_port,
    }
}

async fn build_probe_dht(
    clients: &HttpClients,
    requested_port: u16,
    filter: ProbeFilter,
) -> Option<Dht> {
    let bootstrap = resolve_bootstrap(clients).await;
    let mut ports = vec![requested_port];
    if requested_port != 0 {
        // The torrent session may already have the UDP socket bound.
        ports.push(0);
    }

    for port in ports {
        let mut builder = Dht::builder();
        builder.server_mode();
        builder.server_settings(ServerSettings {
            filter: Box::new(filter.clone()),
            ..Default::default()
        });
        builder.port(port);
        if !bootstrap.is_empty() {
            builder.bootstrap(&bootstrap);
        }
        match builder.build() {
            Ok(dht) => return Some(dht),
            Err(error) => {
                log::debug!("Failed to bind DHT probe on UDP port {port}: {error}");
            }
        }
    }
    None
}

async fn resolve_bootstrap(clients: &HttpClients) -> Vec<SocketAddrV4> {
    let resolutions = BOOTSTRAP_NODES
        .iter()
        .map(|(host, port)| clients.resolve_public(host, *port));
    let mut out = Vec::new();
    for addresses in join_all(resolutions).await {
        let Ok(addresses) = addresses else {
            continue;
        };
        for address in addresses {
            if let SocketAddr::V4(address) = address {
                out.push(address);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_probe_request_types() {
        assert!(is_probe_request(
            "RequestSpecific { request_type: GetPeers(GetPeersRequestArguments { .. }) }"
        ));
        assert!(is_probe_request(
            "RequestSpecific { request_type: Put(PutRequest { put_request_type: AnnouncePeer(AnnouncePeerRequestArguments { .. }) }) }"
        ));
        assert!(!is_probe_request("RequestSpecific { request_type: Ping }"));
        assert!(!is_probe_request(
            "RequestSpecific { request_type: FindNode(FindNodeRequestArguments { .. }) }"
        ));
    }

    #[test]
    fn rejects_non_public_sources() {
        for ip in ["127.0.0.1", "192.168.1.5", "10.0.0.1", "169.254.1.1"] {
            assert!(!crate::net::is_public_ip(IpAddr::V4(ip.parse().unwrap())));
        }
        assert!(crate::net::is_public_ip(IpAddr::V4(
            "8.8.8.8".parse().unwrap()
        )));
    }

    #[tokio::test]
    async fn no_incoming_request_times_out() {
        let (_tx, mut rx) = mpsc::unbounded_channel::<SocketAddrV4>();
        assert!(tokio::time::timeout(Duration::from_millis(25), rx.recv())
            .await
            .is_err());
    }

    #[tokio::test]
    #[ignore = "live DHT/network"]
    async fn live_probe_reports_reachability() {
        let clients = HttpClients::build(Some("https://cloudflare-dns.com/dns-query")).unwrap();
        let outcome = check_incoming_connections(&clients, 0, PROBE_TIMEOUT).await;
        assert!(outcome.port > 0);
    }
}

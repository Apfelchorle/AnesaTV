//! NAT-PMP and UPnP port mapping.
//!
//! The Electron backend let `nat-api` create both clients and reported
//! `nat = UPnP && PMP`. In practice most routers implement only one of the
//! two protocols, so this module tracks each protocol/transport independently
//! and reports NAT as available when at least one mapping was installed. The
//! mappings are refreshed while the app runs; a one-hour lease bounds the
//! damage if the process exits without cleaning up.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use igd_next::aio::tokio::search_gateway;
use igd_next::{GatewayIpVersion, PortMappingProtocol, SearchOptions};
use natpmp::{new_tokio_natpmp_with, Protocol, Response};
use tokio::sync::RwLock;

/// Lease requested from the router. Kept short enough that stale mappings from
/// a crashed process expire quickly, long enough that a 30-minute refresh is
/// never close to expiry.
pub const DEFAULT_LEASE: Duration = Duration::from_secs(60 * 60);

const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);
const NATPMP_TIMEOUT: Duration = Duration::from_secs(3);
const UPNP_SEARCH_TIMEOUT: Duration = Duration::from_secs(3);
const UPNP_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of the most recent mapping attempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NatStatus {
    pub natpmp_tcp: bool,
    pub natpmp_udp: bool,
    pub upnp_tcp: bool,
    pub upnp_udp: bool,
    pub external_port: u16,
}

impl NatStatus {
    /// Whether automatic forwarding is available through at least one
    /// mechanism. `forwarding` in [`crate::torrent::ProtocolStatus`] is the
    /// stronger claim that an inbound peer was actually observed.
    pub fn enabled(&self) -> bool {
        self.natpmp_tcp || self.natpmp_udp || self.upnp_tcp || self.upnp_udp
    }
}

/// Shared mapping state read by `protocolStatus`.
#[derive(Clone, Default)]
pub struct NatState {
    inner: Arc<RwLock<NatStatus>>,
}

impl NatState {
    pub async fn snapshot(&self) -> NatStatus {
        *self.inner.read().await
    }

    pub async fn publish(&self, status: NatStatus) {
        *self.inner.write().await = status;
    }
}

/// Which transports to map and how the mapping is labelled in the router UI.
#[derive(Debug, Clone, Copy)]
pub struct MappingOptions {
    pub tcp: bool,
    pub udp: bool,
    pub label: &'static str,
}

impl MappingOptions {
    pub const TORRENT: Self = Self {
        tcp: true,
        udp: true,
        label: "Anesa torrent",
    };
    pub const REMOTE_ACCESS: Self = Self {
        tcp: true,
        udp: false,
        label: "Anesa remote access",
    };
}

/// Try both NAT-PMP and UPnP, mapping TCP and UDP on the same external port.
/// Failures are logged at debug level; a protocol that does not exist on the
/// current network is normal.
pub async fn map_ports(port: u16, lease: Duration) -> NatStatus {
    map_ports_with(port, lease, MappingOptions::TORRENT).await
}

/// Like [`map_ports`], but only for the requested transports and with a
/// custom description shown in the router's port-forwarding table.
pub async fn map_ports_with(port: u16, lease: Duration, options: MappingOptions) -> NatStatus {
    if port == 0 || (!options.tcp && !options.udp) {
        return NatStatus::default();
    }

    let lease_secs = lease.as_secs().clamp(60, u32::MAX as u64) as u32;
    let (natpmp, upnp) = tokio::join!(
        map_natpmp(port, lease_secs, options),
        map_upnp(port, lease_secs, options)
    );

    let status = NatStatus {
        natpmp_tcp: natpmp.0,
        natpmp_udp: natpmp.1,
        upnp_tcp: upnp.0,
        upnp_udp: upnp.1,
        external_port: if natpmp.0 || natpmp.1 || upnp.0 || upnp.1 {
            port
        } else {
            0
        },
    };

    if status.enabled() {
        log::info!(
            "Port mapping on {port}: natpmp tcp={} udp={}, upnp tcp={} udp={}",
            status.natpmp_tcp,
            status.natpmp_udp,
            status.upnp_tcp,
            status.upnp_udp
        );
    } else {
        log::debug!("No NAT-PMP or UPnP mapping available for port {port}");
    }

    status
}

/// Refresh the mapping for the torrent listen port for as long as the app is
/// running.
pub fn spawn_keepalive(state: NatState, port: u16) {
    if port == 0 {
        return;
    }

    tokio::spawn(async move {
        loop {
            let status = map_ports(port, DEFAULT_LEASE).await;
            let delay = if status.enabled() {
                KEEPALIVE_INTERVAL
            } else {
                RETRY_INTERVAL
            };
            state.publish(status).await;
            tokio::time::sleep(delay).await;
        }
    });
}

/// Returns `(tcp, udp)` mapping state for NAT-PMP.
async fn map_natpmp(port: u16, lease_secs: u32, options: MappingOptions) -> (bool, bool) {
    let gateway = match tokio::time::timeout(
        NATPMP_TIMEOUT,
        tokio::task::spawn_blocking(natpmp::get_default_gateway),
    )
    .await
    {
        Ok(Ok(Ok(gateway))) => gateway,
        Ok(Ok(Err(error))) => {
            log::debug!("NAT-PMP gateway discovery failed: {error}");
            return (false, false);
        }
        Ok(Err(error)) => {
            log::debug!("NAT-PMP gateway discovery task failed: {error}");
            return (false, false);
        }
        Err(_) => {
            log::debug!("NAT-PMP gateway discovery timed out");
            return (false, false);
        }
    };

    let udp = async {
        if options.udp {
            map_natpmp_protocol(gateway, Protocol::UDP, port, lease_secs).await
        } else {
            false
        }
    };
    let tcp = async {
        if options.tcp {
            map_natpmp_protocol(gateway, Protocol::TCP, port, lease_secs).await
        } else {
            false
        }
    };
    let (udp, tcp) = tokio::join!(udp, tcp);
    (tcp, udp)
}

/// One client per protocol. A shared client can read the late response for a
/// timed-out request when the next protocol starts, reporting the wrong
/// transport. Separate sockets keep responses attributable.
async fn map_natpmp_protocol(
    gateway: Ipv4Addr,
    protocol: Protocol,
    port: u16,
    lease_secs: u32,
) -> bool {
    let client = match tokio::time::timeout(NATPMP_TIMEOUT, new_tokio_natpmp_with(gateway)).await {
        Ok(Ok(client)) => client,
        Ok(Err(error)) => {
            log::debug!("NAT-PMP client setup failed: {error}");
            return false;
        }
        Err(_) => {
            log::debug!("NAT-PMP client setup timed out");
            return false;
        }
    };

    let attempt = async {
        client
            .send_port_mapping_request(protocol, port, port, lease_secs)
            .await?;
        let response = client.read_response_or_retry().await?;
        Ok::<bool, natpmp::Error>(matches!(
            (protocol, response),
            (Protocol::UDP, Response::UDP(_)) | (Protocol::TCP, Response::TCP(_))
        ))
    };

    match tokio::time::timeout(NATPMP_TIMEOUT, attempt).await {
        Ok(Ok(mapped)) => mapped,
        Ok(Err(error)) => {
            log::debug!("NAT-PMP {protocol:?} mapping failed: {error}");
            false
        }
        Err(_) => {
            log::debug!("NAT-PMP {protocol:?} mapping timed out");
            false
        }
    }
}

/// Returns `(tcp, udp)` mapping state for UPnP.
async fn map_upnp(port: u16, lease_secs: u32, options: MappingOptions) -> (bool, bool) {
    let mut search = SearchOptions::default();
    search.timeout = Some(UPNP_SEARCH_TIMEOUT);
    search.single_search_timeout = Some(UPNP_SEARCH_TIMEOUT);
    search.gateway_ip_version = GatewayIpVersion::V4;

    let gateway = match tokio::time::timeout(UPNP_SEARCH_TIMEOUT, search_gateway(search)).await {
        Ok(Ok(gateway)) => gateway,
        Ok(Err(error)) => {
            log::debug!("UPnP gateway discovery failed: {error}");
            return (false, false);
        }
        Err(_) => {
            log::debug!("UPnP gateway discovery timed out");
            return (false, false);
        }
    };

    let Some(local) = local_ipv4() else {
        log::debug!("UPnP mapping skipped: no local IPv4 address");
        return (false, false);
    };
    let local_addr = SocketAddr::new(IpAddr::V4(local), port);

    let tcp = async {
        if !options.tcp {
            return None;
        }
        Some(
            tokio::time::timeout(
                UPNP_REQUEST_TIMEOUT,
                gateway.add_port(
                    PortMappingProtocol::TCP,
                    port,
                    local_addr,
                    lease_secs,
                    &format!("{} TCP", options.label),
                ),
            )
            .await,
        )
    };
    let udp = async {
        if !options.udp {
            return None;
        }
        Some(
            tokio::time::timeout(
                UPNP_REQUEST_TIMEOUT,
                gateway.add_port(
                    PortMappingProtocol::UDP,
                    port,
                    local_addr,
                    lease_secs,
                    &format!("{} UDP", options.label),
                ),
            )
            .await,
        )
    };
    let (tcp, udp) = tokio::join!(tcp, udp);

    let tcp = matches!(tcp, Some(Ok(Ok(()))));
    let udp = matches!(udp, Some(Ok(Ok(()))));
    if options.tcp && !tcp {
        log::debug!("UPnP TCP mapping failed for port {port}");
    }
    if options.udp && !udp {
        log::debug!("UPnP UDP mapping failed for port {port}");
    }
    (tcp, udp)
}

fn local_ipv4() -> Option<Ipv4Addr> {
    // Does not send packets; connect() only selects a routing interface.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nat_status_requires_at_least_one_mapping() {
        assert!(!NatStatus::default().enabled());
        assert!(NatStatus {
            natpmp_tcp: true,
            ..Default::default()
        }
        .enabled());
        assert!(NatStatus {
            upnp_udp: true,
            ..Default::default()
        }
        .enabled());
        assert!(!NatStatus {
            external_port: 6881,
            ..Default::default()
        }
        .enabled());
    }

    #[tokio::test]
    async fn zero_port_is_not_mapped() {
        assert_eq!(map_ports(0, DEFAULT_LEASE).await, NatStatus::default());
    }
}

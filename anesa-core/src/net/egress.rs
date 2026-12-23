//! Loopback SOCKS5 egress filter for the librqbit torrent session.
//!
//! librqbit accepts a SOCKS5 proxy for both HTTP(S) tracker requests and all
//! outgoing peer connections. We point it at this small local server instead
//! of letting it connect directly. The proxy:
//!
//! * binds `127.0.0.1:0` (loopback only, ephemeral port);
//! * handles CONNECT only (no BIND / UDP ASSOCIATE);
//! * resolves domain names through the core's DoH-aware public resolver, then
//!   connects to the vetted IP literal so DNS rebinding cannot swap in a
//!   private address between check and connect;
//! * rejects every non-public destination using [`crate::security::is_public_ip`];
//! * caps concurrent connections and handshake/connect time.
//!
//! Tracker responses, PEX peers and webseed-ish metadata are untrusted input;
//! this filter ensures they can only ever reach globally routable hosts.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{is_public_ip, NetHandle};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONCURRENT_CONNECTIONS: usize = 128;
const MAX_DOMAIN_LEN: usize = 255;
const MAX_RESOLVED_ADDRS: usize = 16;

/// Running loopback SOCKS5 proxy. Dropping it cancels the accept loop and all
/// active relay tasks.
pub struct FilteringSocksProxy {
    port: u16,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl FilteringSocksProxy {
    pub async fn start(net: NetHandle) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|error| format!("Failed to bind egress filter proxy: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("Failed to read egress filter proxy address: {error}"))?
            .port();
        let shutdown = CancellationToken::new();
        let slots = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = task_shutdown.cancelled() => break,
                    result = listener.accept() => result,
                };
                let (stream, peer) = match accepted {
                    Ok(value) => value,
                    Err(error) => {
                        log::debug!("egress proxy accept failed: {error}");
                        continue;
                    }
                };
                let permit = match slots.clone().try_acquire_owned() {
                    Ok(permit) => permit,
                    Err(_) => {
                        drop(stream);
                        continue;
                    }
                };
                if !peer.ip().is_loopback() {
                    continue;
                }
                let net = net.clone();
                let connection_shutdown = task_shutdown.child_token();
                tokio::spawn(async move {
                    let _permit = permit;
                    let result = tokio::select! {
                        _ = connection_shutdown.cancelled() => Ok(()),
                        result = handle_connection(stream, net) => result,
                    };
                    if let Err(error) = result {
                        log::debug!("egress proxy connection ended: {error}");
                    }
                });
            }
        });
        Ok(Self {
            port,
            shutdown,
            task,
        })
    }

    /// SOCKS5 URL with proxy-side name resolution (`socks5h`).
    pub fn url(&self) -> String {
        format!("socks5h://127.0.0.1:{}", self.port)
    }

    #[cfg(test)]
    fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for FilteringSocksProxy {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

enum Destination {
    Ip(IpAddr),
    Domain(String),
}

async fn read_timeout(stream: &mut TcpStream, buf: &mut [u8]) -> std::io::Result<()> {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read_exact(buf)).await {
        Ok(result) => result.map(|_| ()),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "SOCKS5 handshake timed out",
        )),
    }
}

async fn send_reply(stream: &mut TcpStream, code: u8) -> std::io::Result<()> {
    // VER=5, REP=code, RSV=0, ATYP=IPv4, BND.ADDR=0.0.0.0, BND.PORT=0
    stream
        .write_all(&[0x05, code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await
}

async fn reject_and_close(stream: &mut TcpStream, code: u8) -> std::io::Result<()> {
    send_reply(stream, code).await?;
    // Half-close after the reply and drain any request bytes the client already
    // sent. Closing a socket with unread data triggers a TCP RST (notably on
    // Windows), which can make the client lose the SOCKS error reply.
    let _ = stream.shutdown().await;
    let mut discard = [0u8; 256];
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            match stream.read(&mut discard).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
    Ok(())
}

fn reply_code_for(error: &str) -> u8 {
    if error == "blocked" {
        0x02 // connection not allowed by ruleset
    } else {
        0x05 // connection refused
    }
}

async fn handle_connection(mut stream: TcpStream, net: NetHandle) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);

    let mut greeting = [0u8; 2];
    read_timeout(&mut stream, &mut greeting).await?;
    if greeting[0] != 0x05 || greeting[1] == 0 {
        return Ok(());
    }
    let mut methods = vec![0u8; greeting[1] as usize];
    read_timeout(&mut stream, &mut methods).await?;
    if !methods.contains(&0x00) {
        stream.write_all(&[0x05, 0xff]).await?;
        return Ok(());
    }
    stream.write_all(&[0x05, 0x00]).await?;

    let mut header = [0u8; 4];
    read_timeout(&mut stream, &mut header).await?;
    if header[0] != 0x05 {
        return Ok(());
    }
    let command = header[1];
    let address_type = header[3];
    if command != 0x01 {
        // Only CONNECT is supported; BIND and UDP ASSOCIATE are refused.
        reject_and_close(&mut stream, 0x07).await?;
        return Ok(());
    }

    let destination = match address_type {
        0x01 => {
            let mut raw = [0u8; 4];
            read_timeout(&mut stream, &mut raw).await?;
            Destination::Ip(IpAddr::V4(std::net::Ipv4Addr::from(raw)))
        }
        0x04 => {
            let mut raw = [0u8; 16];
            read_timeout(&mut stream, &mut raw).await?;
            Destination::Ip(IpAddr::V6(std::net::Ipv6Addr::from(raw)))
        }
        0x03 => {
            let mut len = [0u8; 1];
            read_timeout(&mut stream, &mut len).await?;
            if len[0] == 0 || len[0] as usize > MAX_DOMAIN_LEN {
                reject_and_close(&mut stream, 0x02).await?;
                return Ok(());
            }
            let mut name = vec![0u8; len[0] as usize];
            read_timeout(&mut stream, &mut name).await?;
            let Ok(name) = String::from_utf8(name) else {
                reject_and_close(&mut stream, 0x02).await?;
                return Ok(());
            };
            if name.is_empty() || name.bytes().any(|b| b <= 0x20 || b == 0x7f) {
                reject_and_close(&mut stream, 0x02).await?;
                return Ok(());
            }
            Destination::Domain(name)
        }
        _ => {
            reject_and_close(&mut stream, 0x08).await?;
            return Ok(());
        }
    };

    let mut port_bytes = [0u8; 2];
    read_timeout(&mut stream, &mut port_bytes).await?;
    let port = u16::from_be_bytes(port_bytes);
    if port == 0 {
        reject_and_close(&mut stream, 0x02).await?;
        return Ok(());
    }

    let mut upstream = match connect_destination(&net, &destination, port).await {
        Ok(stream) => stream,
        Err(error) => {
            reject_and_close(&mut stream, reply_code_for(&error)).await?;
            return Ok(());
        }
    };
    send_reply(&mut stream, 0x00).await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
    Ok(())
}

async fn connect_destination(
    net: &NetHandle,
    destination: &Destination,
    port: u16,
) -> Result<TcpStream, String> {
    let candidates: Vec<SocketAddr> = match destination {
        Destination::Ip(ip) => {
            if !is_public_ip(*ip) {
                return Err("blocked".into());
            }
            vec![SocketAddr::new(*ip, port)]
        }
        Destination::Domain(host) => {
            let clients = net.clients();
            let resolved = tokio::time::timeout(
                CONNECT_TIMEOUT,
                clients.resolve_public(host, port),
            )
            .await
            .map_err(|_| "blocked".to_string())?
            .map_err(|_| "blocked".to_string())?;
            if resolved.is_empty() {
                return Err("blocked".into());
            }
            resolved
                .into_iter()
                .filter(|addr| is_public_ip(addr.ip()))
                .take(MAX_RESOLVED_ADDRS)
                .collect()
        }
    };
    if candidates.is_empty() {
        return Err("blocked".into());
    }
    for address in candidates {
        if let Ok(Ok(stream)) =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await
        {
            return Ok(stream);
        }
    }
    Err("refused".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetState;

    async fn start_proxy() -> FilteringSocksProxy {
        let state = NetState::new(None).expect("net state");
        FilteringSocksProxy::start(state.handle())
            .await
            .expect("proxy")
    }

    async fn greet(proxy: &FilteringSocksProxy) -> TcpStream {
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port()))
            .await
            .unwrap();
        client.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut reply = [0u8; 2];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [0x05, 0x00]);
        client
    }

    async fn reply_for(client: &mut TcpStream, request: &[u8]) -> u8 {
        client.write_all(request).await.unwrap();
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[0], 0x05);
        reply[1]
    }

    #[tokio::test]
    async fn rejects_loopback_and_localhost_destinations() {
        let proxy = start_proxy().await;

        let mut client = greet(&proxy).await;
        // CONNECT 127.0.0.1:80
        let code = reply_for(&mut client, &[5, 1, 0, 1, 127, 0, 0, 1, 0, 80]).await;
        assert_eq!(code, 0x02);

        let mut client = greet(&proxy).await;
        // CONNECT localhost:80
        let mut request = vec![5, 1, 0, 3, 9];
        request.extend_from_slice(b"localhost");
        request.extend_from_slice(&[0, 80]);
        let code = reply_for(&mut client, &request).await;
        assert_eq!(code, 0x02);

        let mut client = greet(&proxy).await;
        // CONNECT [::1]:80
        let mut request = vec![5, 1, 0, 4];
        request.extend_from_slice(&[0u8; 15]);
        request.push(1);
        request.extend_from_slice(&[0, 80]);
        let code = reply_for(&mut client, &request).await;
        assert_eq!(code, 0x02);
    }

    #[tokio::test]
    async fn rejects_non_connect_and_unknown_address_types() {
        let proxy = start_proxy().await;

        let mut client = greet(&proxy).await;
        let code = reply_for(&mut client, &[5, 2, 0, 1, 1, 1, 1, 1, 0, 80]).await;
        assert_eq!(code, 0x07);

        let mut client = greet(&proxy).await;
        let code = reply_for(&mut client, &[5, 1, 0, 0x09, 0, 80]).await;
        assert_eq!(code, 0x08);
    }

    #[tokio::test]
    async fn rejects_clients_without_no_auth_method() {
        let proxy = start_proxy().await;
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port()))
            .await
            .unwrap();
        client.write_all(&[0x05, 0x01, 0x02]).await.unwrap();
        let mut reply = [0u8; 2];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [0x05, 0xff]);
    }
}

pub(crate) mod ss;
pub(crate) mod trojan;

use super::socks::UdpSession;
use bifrost_admin::{AdminState, TrafficType};
use shadowsocks::relay::socks5::Address;
use std::sync::atomic::Ordering;
use std::{io, net::SocketAddr, sync::Arc};
#[cfg(test)]
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

fn target(host: &str, port: u16) -> io::Result<Address> {
    let host = host.trim_matches(['[', ']']);
    if host.is_empty() || host.len() > u8::MAX as usize || port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid destination",
        ));
    }
    Ok(match host.parse() {
        Ok(ip) => Address::SocketAddress(SocketAddr::new(ip, port)),
        Err(_) => Address::DomainNameAddress(host.to_owned(), port),
    })
}

pub(crate) struct UdpFlow {
    pub(crate) rx: mpsc::Receiver<Vec<u8>>,
    pub(crate) session: UdpSession,
    pub(crate) admin: Option<Arc<AdminState>>,
}

impl UdpFlow {
    async fn reply(&self, from: &Address, destination: &Address, data: &[u8]) -> io::Result<()> {
        // sing-box can restore the original domain on return. Preserve that
        // SOCKS5 address without doing a second DNS lookup on this machine.
        if matches!(from, Address::DomainNameAddress(..)) && from != destination {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unexpected UDP reply domain",
            ));
        }
        let packet = super::socks::UdpRelay::build_udp_response(from, data);
        self.session
            .relay_socket
            .send_to(&packet, self.session.client_addr)
            .await?;
        let len = data.len() as u64;
        let received = self
            .session
            .bytes_received
            .fetch_add(len, Ordering::Relaxed)
            + len;
        if let Some(state) = &self.admin {
            state
                .metrics_collector
                .add_bytes_received_by_type(TrafficType::Socks5, len);
            state.update_traffic_by_id(&self.session.req_id, move |record| {
                record.response_size = received as usize;
                record.download_bytes = received as usize;
            });
        }
        Ok(())
    }
}

// Also runs when the relay cancels the worker or an upstream handshake fails.
impl Drop for UdpFlow {
    fn drop(&mut self) {
        if let Some(state) = &self.admin {
            state
                .metrics_collector
                .decrement_connections_by_type(TrafficType::Socks5);
        }
    }
}

#[cfg(test)]
async fn test_flow() -> (UdpFlow, mpsc::Sender<Vec<u8>>, UdpSocket) {
    let (tx, rx) = mpsc::channel(8);
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = peer.local_addr().unwrap();
    (
        UdpFlow {
            rx,
            session: UdpSession::new(client, socket),
            admin: None,
        },
        tx,
        peer,
    )
}

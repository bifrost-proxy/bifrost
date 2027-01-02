mod accept;
mod device;
pub(crate) mod inspect;
mod meter;
pub(crate) mod multiplex;
mod private_reply_io;
mod routing;
pub(crate) mod sniff;
pub(crate) mod ss;
pub(crate) mod trojan;
pub(crate) mod tunnels;

use super::socks::UdpSession;
use crate::runtime::ProxyRuntime as AdminState;
use bifrost_traffic::TrafficType;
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

pub(crate) enum Downstream {
    Socks(Box<UdpSession>, Option<Arc<AdminState>>),
    Encrypted(
        mpsc::Sender<(Address, Vec<u8>)>,
        Option<bifrost_traffic::usage::Meter>,
    ),
}

pub(crate) struct UdpFlow {
    pub(crate) rx: mpsc::Receiver<Vec<u8>>,
    pub(crate) downstream: Downstream,
}

impl UdpFlow {
    pub(crate) fn socks(
        rx: mpsc::Receiver<Vec<u8>>,
        session: UdpSession,
        admin: Option<Arc<AdminState>>,
    ) -> Self {
        Self {
            rx,
            downstream: Downstream::Socks(Box::new(session), admin),
        }
    }

    fn sent(&self, size: usize) {
        if let Downstream::Socks(session, admin) = &self.downstream {
            session.sent(admin.as_deref(), size);
        } else if let Downstream::Encrypted(_, Some(m)) = &self.downstream {
            m.add(size as u64, 0);
        }
    }

    async fn reply(&self, from: &Address, destination: &Address, data: &[u8]) -> io::Result<()> {
        // sing-box can restore the original domain on return. Preserve that
        // SOCKS5 address without doing a second DNS lookup on this machine.
        if matches!(from, Address::DomainNameAddress(..)) && from != destination {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unexpected UDP reply domain",
            ));
        }
        let (session, admin) = match &self.downstream {
            Downstream::Encrypted(tx, meter) => {
                tx.send((from.clone(), data.to_vec()))
                    .await
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
                if let Some(m) = meter {
                    m.add(0, data.len() as u64);
                }
                return Ok(());
            }
            Downstream::Socks(session, admin) => (session, admin),
        };
        let packet = super::socks::UdpRelay::build_udp_response(from, data);
        session
            .relay_socket
            .send_to(&packet, session.client_addr)
            .await?;
        let len = data.len() as u64;
        let received = session.bytes_received.fetch_add(len, Ordering::Relaxed) + len;
        if let Some(state) = admin {
            state
                .metrics_collector
                .add_bytes_received_by_type(TrafficType::Socks5, len);
            state.update_traffic_by_id(&session.req_id, move |record| {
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
        if let Downstream::Socks(_, Some(state)) = &self.downstream {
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
        UdpFlow::socks(rx, UdpSession::new(client, socket), None),
        tx,
        peer,
    )
}

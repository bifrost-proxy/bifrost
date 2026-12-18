pub(crate) mod ss;
pub(crate) mod trojan;

use shadowsocks::relay::socks5::Address;
use std::{io, net::SocketAddr, sync::Arc};
use tokio::{net::UdpSocket, sync::mpsc};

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
    pub(crate) socket: Arc<UdpSocket>,
    pub(crate) client: SocketAddr,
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
        self.socket.send_to(&packet, self.client).await?;
        Ok(())
    }
}

#[cfg(test)]
async fn test_flow() -> (UdpFlow, mpsc::Sender<Vec<u8>>, UdpSocket) {
    let (tx, rx) = mpsc::channel(8);
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client = peer.local_addr().unwrap();
    (UdpFlow { rx, socket, client }, tx, peer)
}

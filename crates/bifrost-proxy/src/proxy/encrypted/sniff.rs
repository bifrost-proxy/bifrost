//! Bounded routing hints. Only the authenticated inspection path can opt into HTTP decoding.
use bytes::Buf;
use rustls::server::Acceptor;
use std::{io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};

const LIMIT: usize = 16 * 1024;

#[cfg(test)]
fn tls_name(data: &[u8]) -> Result<Option<String>, ()> {
    hello(data, false).map(|info| info.map(|(name, _)| name))
}
fn hello(mut data: &[u8], quic: bool) -> Result<Option<(String, bool)>, ()> {
    let mut acceptor = Acceptor::default();
    while !data.is_empty() {
        if acceptor.read_tls(&mut data).map_err(|_| ())? == 0 {
            break;
        }
        if let Some(hello) = acceptor.accept().map_err(|_| ())? {
            let client = hello.client_hello();
            let http = match client.alpn() {
                Some(mut list) if quic => list.any(|p| p == b"h3"),
                Some(mut list) => list.any(|p| matches!(p, b"h2" | b"http/1.1")),
                None => !quic,
            };
            return Ok(Some((client.server_name().ok_or(())?.to_owned(), http)));
        }
    }
    Ok(None)
}

fn http_name(data: &[u8]) -> Result<Option<String>, ()> {
    if !data[0].is_ascii_uppercase() {
        return Err(());
    }
    let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let headers = std::str::from_utf8(&data[..end]).map_err(|_| ())?;
    let host = headers
        .split("\r\n")
        .skip(1)
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("host").then_some(value.trim())
        })
        .ok_or(())?;
    let authority = host
        .parse::<hyper::http::uri::Authority>()
        .map_err(|_| ())?;
    Ok(Some(authority.host().to_owned()))
}

// Keep the prefix outside the timeout so partial reads are always replayed.
#[cfg(test)]
async fn tcp_name(
    reader: &mut (impl AsyncRead + Unpin),
    prefix: &mut Vec<u8>,
    standard_port: bool,
) -> io::Result<Option<String>> {
    Ok(tcp_hint(reader, prefix, standard_port)
        .await?
        .map(|(name, _)| name))
}
pub(super) async fn tcp_hint(
    reader: &mut (impl AsyncRead + Unpin),
    prefix: &mut Vec<u8>,
    standard_port: bool,
) -> io::Result<Option<(String, bool)>> {
    tokio::time::timeout(Duration::from_millis(500), async {
        let mut buf = [0; 2048];
        while prefix.len() < LIMIT {
            // Server-first protocols on additional ports should not wait
            // through the entire fragmented ClientHello budget.
            let n = if !standard_port && prefix.is_empty() {
                match tokio::time::timeout(Duration::from_millis(100), reader.read(&mut buf)).await
                {
                    Ok(result) => result?,
                    Err(_) => return Ok(None),
                }
            } else {
                reader.read(&mut buf).await?
            };
            if n == 0 {
                break;
            }
            prefix.extend_from_slice(&buf[..n]);
            let result = if prefix[0] == 22 {
                hello(prefix, false)
            } else {
                http_name(prefix).map(|name| name.map(|n| (n, true)))
            };
            match result {
                Ok(None) => continue,
                other => return Ok(other.ok().flatten()),
            }
        }
        Ok(None)
    })
    .await
    .unwrap_or(Ok(None))
}

fn varint(input: &mut &[u8]) -> Option<usize> {
    let width = 1 << (*input.first()? >> 6);
    let field = input.get(..width)?;
    let value = field[1..]
        .iter()
        .fold(u64::from(field[0] & 63), |v, b| (v << 8) | u64::from(*b));
    input.advance(width);
    usize::try_from(value).ok()
}

// Only the public QUIC Initial carries a routing hint. Work on a bounded
// copy so the original packet, including any coalesced packets, is untouched.
fn initial(datagram: &[u8]) -> Option<(&[u8], Vec<u8>)> {
    use rustls::{crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256, quic::Version, Side};
    if datagram.len() < 1200 || datagram[0] & 0xc0 != 0xc0 {
        return None;
    }
    let version = match (datagram[0] & 0x30, &datagram[1..5]) {
        (0, [0, 0, 0, 1]) => Version::V1,
        (0x10, [0x6b, 0x33, 0x43, 0xcf]) => Version::V2,
        _ => return None,
    };
    let mut rest = &datagram[5..];
    let len = usize::from(rest.get_u8());
    if !(8..=20).contains(&len) {
        return None;
    }
    let dcid = rest.get(..len)?;
    rest.advance(len);
    let src = usize::from(rest.get_u8());
    rest = rest.get(src..)?;
    let token = varint(&mut rest)?;
    rest = rest.get(token..)?;
    let length = varint(&mut rest)?;
    let offset = datagram.len() - rest.len();
    let end = offset.checked_add(length)?;
    if end > LIMIT || length < 20 {
        return None;
    }
    let mut packet = datagram.get(..end)?.to_vec();
    let keys = TLS13_AES_128_GCM_SHA256
        .tls13()?
        .quic_suite()?
        .keys(dcid, Side::Server, version)
        .remote;
    let (head, body) = packet.split_at_mut(offset);
    let (pn, sample) = body.split_at_mut(4);
    keys.header
        .decrypt_in_place(&sample[..16], &mut head[0], pn)
        .ok()?;
    let size = usize::from(head[0] & 3) + 1;
    let number = pn[..size]
        .iter()
        .fold(0u64, |v, b| (v << 8) | u64::from(*b));
    let (header, body) = packet.split_at_mut(offset + size);
    let frames = keys.packet.decrypt_in_place(number, header, body).ok()?;
    Some((dcid, frames.to_vec()))
}

// Keep fragments scoped to one destination and client DCID. Original packets
// are released in arrival order only after the name decision is complete.
#[derive(Default)]
struct Fragments {
    dcid: Vec<u8>,
    crypto: Vec<u8>,
    present: Vec<bool>,
    held: Vec<Vec<u8>>,
    started: Option<tokio::time::Instant>,
}

impl Fragments {
    fn append(&mut self, mut frames: &[u8]) -> Option<()> {
        while !frames.is_empty() {
            match varint(&mut frames)? {
                0 | 1 => continue,
                6 => {
                    let start = varint(&mut frames)?;
                    let len = varint(&mut frames)?;
                    let end = start.checked_add(len)?;
                    if end > LIMIT {
                        return None;
                    }
                    let data = frames.get(..len)?;
                    if end > self.crypto.len() {
                        self.crypto.resize(end, 0);
                        self.present.resize(end, false);
                    }
                    self.crypto[start..end].copy_from_slice(data);
                    self.present[start..end].fill(true);
                    frames.advance(len);
                }
                _ => break,
            }
        }
        Some(())
    }

    fn name(&self) -> Result<Option<(String, bool)>, ()> {
        if self.crypto.len() < 4 || !self.present[..4].iter().all(|v| *v) {
            return Ok(None);
        }
        let len = 4 + self.crypto[1..4]
            .iter()
            .fold(0usize, |v, b| (v << 8) | usize::from(*b));
        if self.crypto[0] != 1 || len > LIMIT {
            return Err(());
        }
        if self.present.len() < len || !self.present[..len].iter().all(|v| *v) {
            return Ok(None);
        }
        let mut record = vec![22, 3, 3];
        record.extend_from_slice(&(len as u16).to_be_bytes());
        record.extend_from_slice(&self.crypto[..len]);
        hello(&record, true)
    }
}

type QuicRoute<'a> = (Option<&'a str>, Vec<Vec<u8>>, bool);

pub(super) struct QuicHints<K = std::net::SocketAddr> {
    names: std::collections::HashMap<K, String>,
    pending: std::collections::HashMap<K, Fragments>,
}
impl<K> Default for QuicHints<K> {
    fn default() -> Self {
        Self {
            names: Default::default(),
            pending: Default::default(),
        }
    }
}

impl<K: Clone + Eq + std::hash::Hash> QuicHints<K> {
    pub(super) fn inspect(&mut self, peer: K, packet: &[u8]) -> Option<QuicRoute<'_>> {
        let mut h3_initial = false;
        let mut release = Vec::new();
        if !self.pending.is_empty() {
            self.pending.retain(|_, state| {
                state
                    .started
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
            });
        }
        if let Some((dcid, frames)) = initial(packet) {
            if self.pending.len() >= 8 && !self.pending.contains_key(&peer) {
                return None;
            }
            let state = self.pending.entry(peer.clone()).or_default();
            if state.dcid != dcid {
                *state = Fragments {
                    dcid: dcid.to_vec(),
                    started: Some(tokio::time::Instant::now()),
                    ..Default::default()
                };
            }
            state.append(&frames)?;
            match state.name() {
                Ok(None) => {
                    if state.held.len() >= 7
                        || state.held.iter().map(Vec::len).sum::<usize>() + packet.len() > LIMIT
                    {
                        self.pending.remove(&peer);
                    } else {
                        state.held.push(packet.to_vec());
                    }
                    return None;
                }
                Ok(Some((name, h3))) => {
                    h3_initial = h3;
                    if self.names.len() >= super::routing::MAX_UDP_PEERS
                        && !self.names.contains_key(&peer)
                    {
                        return None;
                    }
                    self.names.insert(peer.clone(), name);
                }
                Err(()) => {
                    self.names.remove(&peer);
                }
            }
            release = self.pending.remove(&peer)?.held;
        } else if self.pending.contains_key(&peer) {
            return None;
        }
        Some((
            self.names.get(&peer).map(String::as_str),
            release,
            h3_initial,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;

    fn config() -> rustls::ClientConfig {
        crate::ensure_crypto_provider();
        rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth()
    }

    #[tokio::test(start_paused = true)]
    async fn additional_ports_bound_the_server_first_wait() {
        let (_tx, mut rx) = tokio::io::duplex(256);
        let mut prefix = Vec::new();
        let start = tokio::time::Instant::now();
        assert!(tcp_name(&mut rx, &mut prefix, false)
            .await
            .unwrap()
            .is_none());
        assert!(prefix.is_empty());
        assert!(start.elapsed() < Duration::from_millis(150));
    }

    #[tokio::test(start_paused = true)]
    async fn prefix_survives_tls_http_timeout_and_invalid_input() {
        let mut connection =
            rustls::ClientConnection::new(Arc::new(config()), "chat.example".try_into().unwrap())
                .unwrap();
        let mut hello = Vec::new();
        connection.write_tls(&mut hello).unwrap();
        assert_eq!(tls_name(&hello[..10]), Ok(None));
        assert_eq!(tls_name(&hello).unwrap().as_deref(), Some("chat.example"));
        let (mut tx, mut rx) = tokio::io::duplex(12);
        let copy = hello.clone();
        tokio::spawn(async move { tx.write_all(&copy).await.unwrap() });
        let mut prefix = vec![];
        assert_eq!(
            tcp_name(&mut rx, &mut prefix, true)
                .await
                .unwrap()
                .as_deref(),
            Some("chat.example")
        );
        assert_eq!(prefix, hello);
        for (bytes, expected) in [
            (
                &b"GET / HTTP/1.1\r\nhOst: chat.example:80\r\n\r\nbody"[..],
                Some("chat.example"),
            ),
            (b"GET / HTTP/1.0\r\n\r\n", None),
            (b"GET /", None),
            (b"\x16\x03", None),
            (b"\x00", None),
            (b"", None),
        ] {
            let mut prefix = vec![];
            assert_eq!(
                tcp_name(&mut &bytes[..], &mut prefix, false)
                    .await
                    .unwrap()
                    .as_deref(),
                expected
            );
            assert_eq!(prefix, bytes);
        }
        let (mut tx, mut rx) = tokio::io::duplex(32);
        tx.write_all(&hello[..8]).await.unwrap();
        let mut prefix = vec![];
        assert_eq!(tcp_name(&mut rx, &mut prefix, true).await.unwrap(), None);
        assert_eq!(prefix, hello[..8]);
    }

    #[test]
    fn malformed_quic_is_not_a_hint() {
        assert_eq!(initial(&[]), None);
        let mut data = vec![0xc0; 1200];
        assert_eq!(initial(&data), None);
        data[1..5].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(initial(&data), None);
        data[5] = 8;
        assert_eq!(initial(&data), None);
        assert_eq!(Fragments::default().append(&[0, 1, 6, 1, 1, 1]), Some(()));
        assert_eq!(Fragments::default().append(&[6, 0, 1, 1]), Some(()));
        assert_eq!(Fragments::default().append(&[99, 1]), Some(()));
        assert_eq!(varint(&mut &[0x80, 0, 1, 1][..]), Some(257));
        assert_eq!(varint(&mut &[0xff][..]), None);
    }

    #[tokio::test(start_paused = true)]
    async fn pending_packets_expire_and_oversized_frames_are_bounded() {
        let mut hints = QuicHints::default();
        let peer: std::net::SocketAddr = "127.0.0.1:443".parse().unwrap();
        hints.pending.insert(
            peer,
            Fragments {
                started: Some(tokio::time::Instant::now()),
                ..Default::default()
            },
        );
        assert!(hints.inspect(peer, b"late").is_none());
        tokio::time::advance(Duration::from_secs(4)).await;
        assert_eq!(hints.inspect(peer, b"new"), Some((None, vec![], false)));
        let mut state = Fragments::default();
        assert!(state.append(&[6, 0x80, 0, 0x40, 0, 1, 0]).is_none());
        state.append(&[6, 2, 2, 0, 1, 6, 0, 2, 2, 0]).unwrap();
        assert!(state.name().is_err());
        state.crypto[0] = 1;
        assert_eq!(state.name(), Ok(None));
        let mut data = vec![0; 1200];
        data[..6].copy_from_slice(&[0xd0, 0x6b, 0x33, 0x43, 0xcf, 8]);
        assert!(initial(&data).is_none());
    }

    #[cfg(feature = "http3")]
    #[tokio::test]
    async fn fragmented_quic_initial_preserves_packets_and_rejects_tampering() {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut tls = config();
        tls.alpn_protocols = (0..9).map(|i| vec![i; 200]).collect();
        let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic)));
        let _connecting = endpoint
            .connect(socket.local_addr().unwrap(), "chat.example")
            .unwrap();
        let mut packet = [0u8; 2048];
        let mut hints = QuicHints::default();
        let peer = socket.local_addr().unwrap();
        let mut originals = vec![];
        let mut router = super::super::routing::DatagramRouter::new();
        let resolver = crate::dns::DnsResolver::new(false);
        let target = super::super::target("192.0.2.9", 443).unwrap();
        loop {
            let size = tokio::time::timeout(Duration::from_secs(3), socket.recv(&mut packet))
                .await
                .unwrap()
                .unwrap();
            let next = router
                .direct(
                    &crate::server::NoOpRulesResolver,
                    &resolver,
                    peer,
                    target.clone(),
                    &packet[..size],
                )
                .await
                .unwrap();
            if let Some((name, held, _)) = hints.inspect(peer, &packet[..size]) {
                assert_eq!(next, Some((target.clone(), originals.clone())));
                assert_eq!(name, Some("chat.example"));
                assert_eq!(held, originals);
                assert!(!held.is_empty());
                packet[76] ^= 1;
                assert_eq!(initial(&packet[..size]), None);
                break;
            }
            assert!(next.is_none());
            let mut full = QuicHints::default();
            for port in 1..=8 {
                full.pending.insert(
                    std::net::SocketAddr::new(peer.ip(), port),
                    Fragments {
                        started: Some(tokio::time::Instant::now()),
                        ..Default::default()
                    },
                );
            }
            assert!(full.inspect(peer, &packet[..size]).is_none());
            assert!(hints.inspect(peer, &[0x40; 24]).is_none());
            originals.push(packet[..size].to_vec());
            assert!(originals.len() < 6);
        }
        assert_eq!(
            hints.inspect(peer, &[0x40; 32]).unwrap().0,
            Some("chat.example")
        );
    }
}

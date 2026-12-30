//! Hysteria v2 and TUIC v5 framing. State is local to an authenticated connection.
use super::super::target;
use super::{invalid, Message};
use bytes::BufMut;
use shadowsocks::relay::socks5::Address;
use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, Ipv6Addr},
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncReadExt};

async fn varint(r: &mut (impl AsyncRead + Unpin)) -> io::Result<u64> {
    let first = r.read_u8().await?;
    let mut x = u64::from(first & 63);
    for _ in 1..(1 << (first >> 6)) {
        x = (x << 8) | u64::from(r.read_u8().await?);
    }
    Ok(x)
}
// Hysteria 2 TCPResponse has two separately length-prefixed fields.
// Read exactly these fields so the first payload byte stays in the stream.
pub(super) async fn tcp_response(r: &mut (impl AsyncRead + Unpin)) -> io::Result<()> {
    let status = r.read_u8().await?;
    if status != 0 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("upstream rejected TCP target (status={status})"),
        ));
    }
    let mut buffer = [0; 4096];
    for _ in 0..2 {
        let size = varint(r).await?;
        if size > buffer.len() as u64 {
            return Err(invalid());
        }
        r.read_exact(&mut buffer[..size as usize]).await?;
    }
    Ok(())
}

async fn string(r: &mut (impl AsyncRead + Unpin), n: u64) -> io::Result<String> {
    if !(1..=263).contains(&n) {
        return Err(invalid());
    }
    let mut buf = vec![0; n as usize];
    r.read_exact(&mut buf).await?;
    String::from_utf8(buf).map_err(|_| invalid())
}
async fn hy_addr(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Address> {
    let n = varint(r).await?;
    let s = string(r, n).await?;
    let (host, port) = s.rsplit_once(':').ok_or_else(invalid)?;
    target(host, port.parse().map_err(|_| invalid())?)
}
async fn tuic_addr(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Address> {
    let host = match r.read_u8().await? {
        0 => {
            let n = r.read_u8().await?;
            string(r, u64::from(n)).await?
        }
        1 => Ipv4Addr::from(r.read_u32().await?).to_string(),
        2 => Ipv6Addr::from(r.read_u128().await?).to_string(),
        _ => return Err(invalid()),
    };
    target(&host, r.read_u16().await?)
}
pub(super) async fn connect(r: &mut (impl AsyncRead + Unpin), hy: bool) -> io::Result<Address> {
    if hy {
        if varint(r).await? != 0x401 {
            return Err(invalid());
        }
        let addr = hy_addr(r).await?;
        let pad = varint(r).await?;
        if pad > 4096 {
            return Err(invalid());
        }
        r.read_exact(&mut vec![0; pad as usize]).await?;
        Ok(addr)
    } else {
        if r.read_u16().await? != 0x0501 {
            return Err(invalid());
        }
        tuic_addr(r).await
    }
}

#[derive(Default)]
pub(crate) struct Reassembly(HashMap<(u32, u16), Parts>);
struct Parts {
    started: Instant,
    addr: Option<Address>,
    chunks: Vec<Option<Vec<u8>>>,
    size: usize,
}
pub(crate) enum Event {
    Packet(u32, Message),
    Close(u32),
    Ignore,
}
impl Reassembly {
    pub(crate) async fn parse(&mut self, mut b: &[u8], hy: bool) -> io::Result<Event> {
        let (id, seq, i, count, addr) = if hy {
            (
                b.read_u32().await?,
                b.read_u16().await?,
                b.read_u8().await?,
                b.read_u8().await?,
                Some(hy_addr(&mut b).await?),
            )
        } else {
            match b.read_u16().await? {
                0x0502 => {}
                0x0503 => {
                    let id = u32::from(b.read_u16().await?);
                    self.0.retain(|(k, _), _| *k != id);
                    return Ok(Event::Close(id));
                }
                0x0504 => return Ok(Event::Ignore),
                _ => return Err(invalid()),
            }
            let id = u32::from(b.read_u16().await?);
            let seq = b.read_u16().await?;
            let count = b.read_u8().await?;
            let i = b.read_u8().await?;
            let n = b.read_u16().await? as usize;
            let addr = if i == 0 {
                Some(tuic_addr(&mut b).await?)
            } else {
                if b.read_u8().await? != 0xff {
                    return Err(invalid());
                }
                None
            };
            if n != b.len() {
                return Err(invalid());
            }
            (id, seq, i, count, addr)
        };
        if i >= count || b.len() > 65507 {
            return Err(invalid());
        }
        if count == 1 {
            return Ok(Event::Packet(id, (addr.ok_or_else(invalid)?, b.to_vec())));
        }
        let key = (id, seq);
        self.0
            .retain(|_, p| p.started.elapsed() < Duration::from_secs(5));
        if self.0.len() >= 32 && !self.0.contains_key(&key) {
            return Ok(Event::Ignore);
        }
        let parts = self.0.entry(key).or_insert_with(|| Parts {
            started: Instant::now(),
            addr: None,
            chunks: vec![None; count as usize],
            size: 0,
        });
        if parts.chunks.len() != count as usize
            || parts.size + b.len() > 65507
            || (parts.addr.is_some() && addr.is_some() && parts.addr != addr)
        {
            self.0.remove(&key);
            return Err(invalid());
        }
        let slot = &mut parts.chunks[i as usize];
        if slot.is_some() {
            return Ok(Event::Ignore);
        }
        if addr.is_some() {
            parts.addr = addr;
        }
        parts.size += b.len();
        *slot = Some(b.to_vec());
        if parts.chunks.iter().any(Option::is_none) {
            return Ok(Event::Ignore);
        }
        let done = self.0.remove(&key).ok_or_else(invalid)?;
        Ok(Event::Packet(
            id,
            (
                done.addr.ok_or_else(invalid)?,
                done.chunks.into_iter().flatten().flatten().collect(),
            ),
        ))
    }
}

pub(crate) fn encode_addr(hy: bool, addr: &Address) -> Vec<u8> {
    let mut v = Vec::new();
    if hy {
        let text = addr.to_string();
        if text.len() < 64 {
            v.put_u8(text.len() as u8);
        } else {
            v.put_u16(0x4000 | text.len() as u16);
        }
        v.extend(text.as_bytes());
    } else {
        match addr {
            Address::SocketAddress(std::net::SocketAddr::V4(a)) => {
                v.put_u8(1);
                v.extend(a.ip().octets());
            }
            Address::SocketAddress(std::net::SocketAddr::V6(a)) => {
                v.put_u8(2);
                v.extend(a.ip().octets());
            }
            Address::DomainNameAddress(name, _) => {
                v.put_u8(0);
                v.put_u8(name.len() as u8);
                v.extend(name.as_bytes());
            }
        }
        v.put_u16(addr.port());
    }
    v
}

pub(crate) fn encode(
    hy: bool,
    id: u32,
    seq: u16,
    addr: &Address,
    data: &[u8],
    max: usize,
) -> io::Result<Vec<Vec<u8>>> {
    let address = encode_addr(hy, addr);
    let header = if hy { 8 } else { 10 };
    if max <= header + address.len() || data.len() > 65507 {
        return Err(invalid());
    }
    let size = max - header - address.len();
    let count = u8::try_from(data.len().div_ceil(size).max(1)).map_err(|_| invalid())?;
    let mut packets = Vec::with_capacity(count as usize);
    for i in 0..count {
        let offset = i as usize * size;
        let payload = &data[offset..data.len().min(offset + size)];
        let mut v = Vec::with_capacity(header + address.len() + payload.len());
        if hy {
            v.put_u32(id);
            v.put_u16(seq);
            v.put_u8(i);
            v.put_u8(count);
            v.extend(&address);
        } else {
            v.put_u16(0x0502);
            v.put_u16(id as u16);
            v.put_u16(seq);
            v.put_u8(count);
            v.put_u8(i);
            v.put_u16(payload.len() as u16);
            if i == 0 {
                v.extend(&address);
            } else {
                v.put_u8(0xff);
            }
        }
        v.extend(payload);
        packets.push(v);
    }
    Ok(packets)
}

#[cfg(test)]
mod udp_tunnel_tests {
    use super::*;
    #[tokio::test]
    async fn fragments_roundtrip_out_of_order_and_ignore_duplicates() {
        for hy in [false, true] {
            for name in ["127.0.0.1", "2001:db8::1", "example.org", &"a".repeat(70)] {
                let addr = target(name, 53).unwrap();
                let data = vec![9; 2698];
                let mut packets = encode(hy, 7, 42, &addr, &data, 1150).unwrap();
                assert_eq!(packets.len(), 3);
                packets.reverse();
                let mut r = Reassembly::default();
                for i in [0, 0, 1] {
                    assert!(matches!(
                        r.parse(&packets[i], hy).await.unwrap(),
                        Event::Ignore
                    ));
                }
                let Event::Packet(id, (result, actual)) = r.parse(&packets[2], hy).await.unwrap()
                else {
                    panic!()
                };
                assert_eq!((id, result, actual), (7, addr.clone(), data.clone()));
                assert!(r.0.is_empty());
                let single = encode(hy, 8, 9, &addr, b"payload", 512)
                    .unwrap()
                    .pop()
                    .unwrap();
                assert!(matches!(
                    r.parse(&single, hy).await.unwrap(),
                    Event::Packet(8, _)
                ));
                assert!(encode(hy, 7, 9, &addr, &data, 6).is_err());
                assert!(encode(hy, 7, 9, &addr, &vec![1; 65508], 1400).is_err());
                for n in 0..single.len() - 7 {
                    assert!(r.parse(&single[..n], hy).await.is_err());
                }
                let mut corrupt = packets[2].clone();
                corrupt[if hy { 7 } else { 6 }] = 0;
                assert!(r.parse(&corrupt, hy).await.is_err());
                r.parse(&packets[0], hy).await.unwrap();
                corrupt[if hy { 7 } else { 6 }] = 4;
                assert!(r.parse(&corrupt, hy).await.is_err());
            }
        }
    }
    #[tokio::test]
    async fn limits_and_commands() {
        let mut r = Reassembly::default();
        let dest = target("localhost", 80).unwrap();
        for id in 0..40 {
            let chunks = encode(false, id, 0, &dest, &[1; 100], 64).unwrap();
            assert!(matches!(
                r.parse(&chunks[0], false).await.unwrap(),
                Event::Ignore
            ));
        }
        assert_eq!(r.0.len(), 32);
        assert!(matches!(
            r.parse(&[5, 3, 0, 1], false).await.unwrap(),
            Event::Close(1)
        ));
        assert_eq!(r.0.len(), 31);
        assert!(matches!(
            r.parse(&[5, 4], false).await.unwrap(),
            Event::Ignore
        ));
        assert!(r
            .parse(&[5, 2, 0, 1, 0, 1, 2, 1, 0, 0, 1], false)
            .await
            .is_err());
        assert!(r
            .parse(
                &[5, 2, 0, 1, 0, 1, 1, 0, 0, 1, 1, 127, 0, 0, 1, 0, 53],
                false
            )
            .await
            .is_err());
        for hy in [true, false] {
            let mut request = if hy { vec![0x44, 1] } else { vec![5, 1] };
            request.extend(encode_addr(hy, &dest));
            if hy {
                request.extend([2, 12, 13]);
            }
            assert_eq!(connect(&mut request.as_slice(), hy).await.unwrap(), dest);
            request[0] = 0;
            assert!(connect(&mut request.as_slice(), hy).await.is_err());
        }
        assert!(connect(&mut &[5, 1, 99][..], false).await.is_err());
        assert!(connect(&mut &[0x44, 1, 0][..], true).await.is_err());
        assert!(connect(
            &mut &[0x44, 1, 4, b'a', b':', b'8', b'0', 0x50, 1][..],
            true
        )
        .await
        .is_err());
    }
}

#[cfg(test)]
#[tokio::test]
async fn hysteria_response_preserves_the_first_payload_byte() {
    for (message, pad) in [(0, 0), (3, 63), (0, 64), (127, 257), (4096, 4096)] {
        let mut data = vec![0u8];
        for n in [message, pad] {
            if n < 64 {
                data.push(n as u8);
            } else {
                data.extend((0x4000 | n as u16).to_be_bytes());
            }
            data.extend(vec![42; n]);
        }
        data.extend(b"payload");
        let mut reader = data.as_slice();
        tcp_response(&mut reader).await.unwrap();
        assert_eq!(reader, b"payload");
    }
    for value in [
        &[1][..],
        &[0, 0, 0x40],
        &[0, 2, 3],
        &[0, 0, 0x50, 1],
        &[0, 0xff, 255, 255, 255, 255, 255, 255, 255],
    ] {
        assert!(tcp_response(&mut &value[..]).await.is_err());
    }
}

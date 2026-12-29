//! Internal datagrams consumed only after WireGuard authentication. No socket
//! listens here. Regular packets from the client's TUN cannot target this port.
use super::profile_sync::{Request, LIMIT};
use std::net::Ipv4Addr;

const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
const PORT: u16 = 50998;
const BLOCK: usize = 1024;
const PREFIX: usize = 28;
fn datagram(src: Ipv4Addr, dst: Ipv4Addr, body: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    etherparse::PacketBuilder::ipv4(src.octets(), dst.octets(), 64)
        .udp(PORT, PORT)
        .write(&mut bytes, body)
        .ok()?;
    Some(bytes)
}
fn reserved(packet: &[u8], src: Ipv4Addr, dst: Ipv4Addr) -> bool {
    packet.len() >= PREFIX
        && packet[0] == 0x45
        && packet[9] == 17
        && packet[12..16] == src.octets()
        && packet[16..20] == dst.octets()
        && packet[22..24] == PORT.to_be_bytes()
}

fn payload(p: &[u8]) -> Option<&[u8]> {
    (p.len() <= 1280
        && p.len() == usize::from(u16::from_be_bytes([p[2], p[3]]))
        && p[6] & 0x3f == 0
        && p[7] == 0
        && p[20..22] == PORT.to_be_bytes()
        && usize::from(u16::from_be_bytes([p[24], p[25]])) + 20 == p.len())
    .then_some(&p[PREFIX..])
}
pub fn is_request(packet: &[u8], src: Ipv4Addr) -> bool {
    reserved(packet, src, GATEWAY)
}
pub fn is_reply(packet: &[u8], dst: Ipv4Addr) -> bool {
    reserved(packet, GATEWAY, dst)
}

pub fn request(ip: Ipv4Addr, nonce: u64, offset: usize, q: &Request) -> Option<Vec<u8>> {
    let mut body = nonce.to_be_bytes().to_vec();
    body.extend_from_slice(&(offset as u32).to_be_bytes());
    body.extend(serde_json::to_vec(q).ok()?);
    datagram(ip, GATEWAY, &body)
}
pub fn reply(
    packet: &[u8],
    src: Ipv4Addr,
    lookup: impl FnOnce(&Request) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    if !is_request(packet, src) {
        return None;
    }
    let body = payload(packet)?;
    let offset = u32::from_be_bytes(body.get(8..12)?.try_into().ok()?) as usize;
    if offset >= LIMIT || !offset.is_multiple_of(BLOCK) {
        return None;
    }
    let query = serde_json::from_slice(&body[12..]).ok()?;
    let data = lookup(&query)?;
    if offset >= data.len() || data.len() > LIMIT {
        return None;
    }
    let mut response = body[..12].to_vec();
    response.extend_from_slice(&(data.len() as u32).to_be_bytes());
    response.extend_from_slice(&data[offset..data.len().min(offset + BLOCK)]);
    datagram(GATEWAY, src, &response)
}
pub fn chunk(p: &[u8], ip: Ipv4Addr, nonce: u64, offset: usize) -> Option<(usize, &[u8])> {
    if !is_reply(p, ip) {
        return None;
    }
    let body = payload(p)?;
    let total = u32::from_be_bytes(body.get(12..16)?.try_into().ok()?) as usize;
    if body[..8] != nonce.to_be_bytes()
        || body[8..12] != (offset as u32).to_be_bytes()
        || total > LIMIT
        || total <= offset
        || body.len() - 16 != (total - offset).min(BLOCK)
    {
        return None;
    }
    Some((total, &body[16..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_sync_chunk_order_and_integrity() {
        let ip = Ipv4Addr::new(10, 77, 0, 2);
        for offset in [0, 1024] {
            let mut q = request(ip, 7, offset, &Request::Snapshot(45)).unwrap();
            let mut p = reply(&q, ip, |q| {
                assert!(matches!(q, Request::Snapshot(45)));
                Some(vec![23; 1400])
            })
            .unwrap();
            assert_eq!(
                chunk(&p, ip, 7, offset).unwrap(),
                (1400, &vec![23; (1400 - offset).min(1024)][..])
            );
            assert!(chunk(&p, ip, 8, offset).is_none());
            assert!(chunk(&p, ip, 7, offset + 1).is_none());
            assert!(chunk(&p, GATEWAY, 7, offset).is_none());
            p.pop();
            assert!(chunk(&p, ip, 7, offset).is_none());
            assert!(reply(&q, ip, |_| None).is_none());
            assert!(reply(&q, ip, |_| Some(vec![])).is_none());
            q[7] = 1;
            assert!(reply(&q, ip, |_| panic!()).is_none());
        }
        assert!(reply(&[], ip, |_| panic!()).is_none());
        assert!(reply(
            &request(ip, 2, 1, &Request::Manifest).unwrap(),
            ip,
            |_| panic!()
        )
        .is_none());
    }
}

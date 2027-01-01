//! Keep a single QUIC peer while sending HY2 datagrams to the configured aliases.
use blake2::{digest::consts::U32, Blake2b, Digest};
use quinn::{
    udp::{RecvMeta, Transmit},
    AsyncUdpSocket, UdpPoller,
};
use rand::{Rng, RngCore};
use std::{
    fmt, io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{ready, Context, Poll},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct HysteriaOptions {
    key: Option<Arc<str>>,
    ports: Arc<[u16]>,
    interval: Duration,
    fingerprint: [u8; 32],
}
impl fmt::Debug for HysteriaOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HysteriaOptions")
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}
impl HysteriaOptions {
    pub fn new(key: Option<String>, ports: Vec<u16>, interval: Duration) -> Option<Self> {
        if key.as_ref().is_some_and(|k| k.is_empty() || k.len() > 4096)
            || interval < Duration::from_secs(5)
            || ports.first() == Some(&0)
            || ports.windows(2).any(|p| p[0] >= p[1])
        {
            return None;
        }
        let mut hash = sha2::Sha256::new();
        hash.update(interval.as_nanos().to_be_bytes());
        hash.update(ports.len().to_be_bytes());
        for p in &ports {
            hash.update(p.to_be_bytes());
        }
        if let Some(k) = &key {
            hash.update(k.as_bytes());
        }
        Some(Self {
            key: key.map(Into::into),
            ports: ports.into(),
            interval,
            fingerprint: hash.finalize().into(),
        })
    }
    pub fn hopping(&self) -> bool {
        self.ports.len() > 1
    }
    pub(crate) fn has_obfs(&self) -> bool {
        self.key.is_some()
    }
    pub(crate) fn hop_interval_secs(&self) -> u32 {
        self.interval.as_secs().clamp(5, 3600) as u32
    }
    pub(crate) fn port_hopping_spec(&self) -> Option<String> {
        if self.ports.len() <= 1 {
            return None;
        }
        let mut ranges = Vec::new();
        let mut start = self.ports[0];
        let mut prev = start;
        for &p in &self.ports[1..] {
            if p == prev.saturating_add(1) {
                prev = p;
            } else {
                ranges.push((start, prev));
                start = p;
                prev = p;
            }
        }
        ranges.push((start, prev));
        let formatted: Vec<String> = ranges
            .into_iter()
            .map(|(a, b)| {
                if a == b {
                    a.to_string()
                } else {
                    format!("{a}-{b}")
                }
            })
            .collect();
        Some(formatted.join(","))
    }
    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
    pub(crate) fn wrap(
        &self,
        remote: SocketAddr,
        inner: Arc<dyn AsyncUdpSocket>,
    ) -> Arc<dyn AsyncUdpSocket> {
        Arc::new(Socket {
            options: self.clone(),
            remote,
            inner,
            start: Instant::now(),
            offset: rand::thread_rng().gen_range(0..self.ports.len().max(1)),
            scratch: Mutex::new(vec![0; 65536]),
        })
    }
}
#[derive(Debug)]
struct Socket {
    options: HysteriaOptions,
    remote: SocketAddr,
    inner: Arc<dyn AsyncUdpSocket>,
    start: Instant,
    offset: usize,
    scratch: Mutex<Vec<u8>>,
}
fn mask(key: &str, packet: &mut [u8]) {
    let (salt, payload) = packet.split_at_mut(8);
    let digest = Blake2b::<U32>::new()
        .chain_update(key.as_bytes())
        .chain_update(salt)
        .finalize();
    for (byte, m) in payload.iter_mut().zip(digest.iter().cycle()) {
        *byte ^= m;
    }
}
impl Socket {
    fn port(&self, elapsed: Duration) -> u16 {
        let ports = &self.options.ports;
        if ports.is_empty() {
            return self.remote.port();
        }
        let hops = elapsed.as_nanos() / self.options.interval.as_nanos();
        ports[((hops + self.offset as u128) % ports.len() as u128) as usize]
    }
    fn accepts(&self, addr: SocketAddr) -> bool {
        addr == self.remote
            || (addr.ip() == self.remote.ip()
                && self.options.ports.binary_search(&addr.port()).is_ok())
    }
}
impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        // Quinn's default for this adapter is one segment per send.
        if t.destination != self.remote || t.segment_size.is_some_and(|n| n < t.contents.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut packet;
        let contents = if let Some(key) = &self.options.key {
            packet = vec![0; 8 + t.contents.len()];
            rand::thread_rng().fill_bytes(&mut packet[..8]);
            packet[8..].copy_from_slice(t.contents);
            mask(key, &mut packet);
            &packet[..]
        } else {
            t.contents
        };
        let mut destination = self.remote;
        destination.set_port(self.port(self.start.elapsed()));
        self.inner.try_send(&Transmit {
            destination,
            contents,
            segment_size: None,
            ecn: t.ecn,
            src_ip: t.src_ip,
        })
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut buf = self.scratch.lock().unwrap();
        // Bound work per poll even if an unrelated sender floods the socket.
        for _ in 0..32 {
            let mut m = [RecvMeta::default()];
            ready!(self
                .inner
                .poll_recv(cx, &mut [io::IoSliceMut::new(&mut buf)], &mut m))?;
            let mut info = m[0];
            if !self.accepts(info.addr) {
                continue;
            }
            let mut data = &mut buf[..info.len];
            if let Some(key) = &self.options.key {
                if data.len() <= 8 {
                    continue;
                }
                mask(key, data);
                data = &mut data[8..];
            }
            if data.is_empty() || data.len() > bufs[0].len() {
                continue;
            }
            bufs[0][..data.len()].copy_from_slice(data);
            info.addr = self.remote;
            info.stride = data.len();
            info.len = data.len();
            meta[0] = info;
            return Poll::Ready(Ok(1));
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quinn::Runtime;
    use std::future::poll_fn;
    use tokio::{net::UdpSocket, time::timeout};

    #[tokio::test]
    async fn aliases_and_salamander_preserve_datagram_boundaries() {
        let interval = Duration::from_secs(5);
        assert!(HysteriaOptions::new(None, vec![0], interval).is_none());
        assert!(HysteriaOptions::new(None, vec![2, 1], interval).is_none());
        let one = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let two = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let remote = one.local_addr().unwrap();
        let other = two.local_addr().unwrap();
        let mut ports = vec![remote.port(), other.port()];
        ports.sort_unstable();
        for key in [Some("test key".to_owned()), None] {
            let opt = HysteriaOptions::new(key.clone(), ports.clone(), interval).unwrap();
            assert!(opt.hopping());
            assert!(!format!("{opt:?}").contains("test key"));
            let raw = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            raw.set_nonblocking(true).unwrap();
            let raw = quinn::TokioRuntime.wrap_udp_socket(raw).unwrap();
            let clock = Socket {
                options: opt.clone(),
                inner: raw.clone(),
                remote,
                start: Instant::now(),
                offset: 0,
                scratch: Mutex::new(Vec::new()),
            };
            assert_ne!(clock.port(interval), clock.port(Duration::ZERO));
            assert_eq!(clock.port(interval * 2), clock.port(Duration::ZERO));
            assert!(clock.accepts(other));
            assert!(!clock.accepts("[::1]:1".parse().unwrap()));
            let wrapped = opt.wrap(remote, raw);
            let mut poller = wrapped.clone().create_io_poller();
            let addr = wrapped.local_addr().unwrap();
            let mut t = Transmit {
                destination: other,
                contents: b"test packet",
                ecn: None,
                segment_size: None,
                src_ip: None,
            };
            assert!(wrapped.try_send(&t).is_err());
            t.destination = remote;
            let exercise = async {
                poll_fn(|cx| poller.as_mut().poll_writable(cx))
                    .await
                    .unwrap();
                wrapped.try_send(&t).unwrap();
                let mut wire = [0; 512];
                let mut alternate = [0; 512];
                let n = tokio::select! {
                    n=one.recv(&mut wire)=>n,
                    n=two.recv(&mut alternate)=>{wire=alternate;n},
                }
                .unwrap();
                assert_eq!(n, t.contents.len() + if key.is_some() { 8 } else { 0 });
                if key.is_some() {
                    assert_ne!(&wire[8..n], t.contents);
                }
                let wrong = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                wrong.send_to(b"foreign source", addr).await.unwrap();
                if key.is_some() {
                    one.send_to(b"short", addr).await.unwrap();
                }
                one.send_to(&[0; 80], addr).await.unwrap();
                two.send_to(&wire[..n], addr).await.unwrap();
                let mut data = [0; 32];
                let mut meta = [RecvMeta::default()];
                assert_eq!(
                    poll_fn(|cx| wrapped.poll_recv(
                        cx,
                        &mut [io::IoSliceMut::new(&mut data)],
                        &mut meta
                    ))
                    .await
                    .unwrap(),
                    1
                );
                assert_eq!(meta[0].addr, remote);
                assert_eq!(meta[0].stride, t.contents.len());
                assert_eq!(&data[..meta[0].len], t.contents);
            };
            timeout(Duration::from_secs(5), exercise).await.unwrap();
        }
    }

    #[test]
    fn hysteria_options_formats_port_hopping_spec_and_interval() {
        let single = HysteriaOptions::new(None, vec![8445], Duration::from_secs(10)).unwrap();
        assert!(!single.has_obfs());
        assert_eq!(single.port_hopping_spec(), None);
        assert_eq!(single.hop_interval_secs(), 10);

        let multi = HysteriaOptions::new(
            Some("k".into()),
            vec![8443, 20000, 20001, 20002, 30000],
            Duration::from_secs(45),
        )
        .unwrap();
        assert!(multi.has_obfs());
        assert_eq!(
            multi.port_hopping_spec().as_deref(),
            Some("8443,20000-20002,30000")
        );
        assert_eq!(multi.hop_interval_secs(), 45);
    }
}

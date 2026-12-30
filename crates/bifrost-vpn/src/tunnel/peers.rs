//! WireGuard cryptokey routing. Each peer owns its own handshake, timers,
//! filter and bounded queue. Only peer zero can publish directory state.
use super::{
    pool::BufPool,
    tun_io::{TunReadScratch, TunWriteScratch, TUN_BATCH},
    *,
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, Mutex};

const PEER_QUEUE_PACKETS: usize = 1024;

async fn pin(host: &mut String, port: u16, ip: Ipv4Addr) -> io::Result<u32> {
    let dst = timeout(Duration::from_secs(8), lookup_host((host.as_str(), port)))
        .await??
        .find(|s| profile::valid_gateway(s.ip()) && s.ip().to_canonical() != ip)
        .ok_or_else(|| invalid("No valid peer address"))?;
    *host = dst.ip().to_string();
    routes::uplink(dst)
}
pub(crate) async fn pin_members(p: &mut Profile, mode: &str) -> io::Result<()> {
    if !p.peers.wide && p.peers.members.is_empty() {
        return Ok(());
    }
    p.peers.validate_mode(mode)?;
    p.uplink = Some(pin(&mut p.host, p.port, p.ip).await?);
    for m in &mut p.peers.members {
        m.uplink = Some(pin(&mut m.host, m.port, p.ip).await?)
    }
    Ok(())
}
struct Queue<'a, L> {
    dev: &'a L,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
}
impl<L: Link> Link for Queue<'_, L> {
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let packet = self
            .rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }
    async fn write(&self, buf: &[u8]) -> io::Result<()> {
        self.dev.write(buf).await
    }
    async fn read_batch(
        &self,
        _scratch: &mut TunReadScratch,
        out: &mut Vec<Vec<u8>>,
        _pool: &BufPool,
    ) -> io::Result<usize> {
        let mut rx = self.rx.lock().await;
        let n = rx.recv_many(out, TUN_BATCH).await;
        Ok(n)
    }
    async fn write_batch(
        &self,
        scratch: &mut TunWriteScratch,
        batch: &mut [Vec<u8>],
    ) -> io::Result<usize> {
        self.dev.write_batch(scratch, batch).await
    }
    async fn read_slab(
        &self,
        bufs: &mut [[u8; super::tun_io::SLOT_CAP]],
        lens: &mut [usize],
    ) -> io::Result<usize> {
        Ok(super::tun_io::drain_channel_slab(&mut *self.rx.lock().await, bufs, lens).await)
    }
    async fn write_slab(
        &self,
        bufs: &[[u8; super::tun_io::SLOT_CAP]],
        lens: &[usize],
        order: &[usize],
    ) -> io::Result<usize> {
        self.dev.write_slab(bufs, lens, order).await
    }
}
pub(super) async fn run<L: Link>(
    p: &Profile,
    options: &Options,
    dev: &L,
    tx: &watch::Sender<Status>,
    retry: u64,
) -> io::Result<()> {
    let mut workers = FuturesUnordered::new();
    let mut senders = vec![];
    for i in 0..=p.peers.members.len() {
        let (sender, rx) = mpsc::channel(PEER_QUEUE_PACKETS);
        senders.push(sender);
        let queue = Queue {
            dev,
            rx: Mutex::new(rx),
        };
        workers.push(async move {
            let mut attempt = retry;
            let mut consecutive_failures = 0u32;
            loop {
                let mut was_connected = false;
                if let Ok(socket) = udp(p, attempt, i).await {
                    let started = Instant::now();
                    let _ = exchange(p, options, &queue, tx, socket, i).await;
                    was_connected = if i == 0 {
                        tx.borrow().state == "connected"
                    } else {
                        started.elapsed() >= Duration::from_secs(5)
                    };
                }
                if i == 0 {
                    p.private_ready
                        .store(false, std::sync::atomic::Ordering::Release);
                    tx.send_modify(|s| {
                        let name = s.interface.clone();
                        *s = Status::new(p, &name);
                        s.state = "reconnecting";
                        s.reconnects = attempt.saturating_add(1);
                    });
                }
                let delay = crate::control::next_reconnect_backoff(
                    was_connected,
                    &mut consecutive_failures,
                );
                attempt = attempt.wrapping_add(1);
                sleep(delay).await;
            }
        });
    }
    let pool = BufPool::default();
    let mut scratch = TunReadScratch::default();
    let mut batch = Vec::with_capacity(TUN_BATCH);
    loop {
        batch.clear();
        let n = tokio::select! {
            _ = workers.next() => return Err(inactive()),
            n = dev.read_batch(&mut scratch, &mut batch, &pool) => n?,
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        for pkt in batch.drain(..) {
            if let Ok(h) = etherparse::Ipv4HeaderSlice::from_slice(&pkt) {
                if let Some(i) = p.peers.owner(h.destination_addr()) {
                    if let Err(err) = senders[i].try_send(pkt) {
                        pool.put(err.into_inner());
                        p.plane
                            .private_full
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    continue;
                }
            }
            pool.put(pkt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct CaptureLink {
        written: StdMutex<Vec<Vec<u8>>>,
    }

    impl Link for CaptureLink {
        async fn read(&self, _: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
        async fn write(&self, buf: &[u8]) -> io::Result<()> {
            self.written.lock().unwrap().push(buf.to_vec());
            Ok(())
        }
    }

    #[tokio::test]
    async fn peer_queue_supports_batched_and_slab_io() {
        let dev = CaptureLink {
            written: StdMutex::new(Vec::new()),
        };
        let (tx, rx) = mpsc::channel(8);
        tx.send(b"alpha".to_vec()).await.unwrap();
        tx.send(b"beta".to_vec()).await.unwrap();
        let queue = Queue {
            dev: &dev,
            rx: Mutex::new(rx),
        };
        let pool = BufPool::default();
        let mut rscratch = TunReadScratch::default();
        let mut out = Vec::new();
        assert_eq!(
            queue
                .read_batch(&mut rscratch, &mut out, &pool)
                .await
                .unwrap(),
            2
        );
        assert_eq!(out, vec![b"alpha".to_vec(), b"beta".to_vec()]);

        let mut wscratch = TunWriteScratch;
        let mut batch = vec![b"w1".to_vec(), b"w2".to_vec()];
        assert_eq!(
            queue.write_batch(&mut wscratch, &mut batch).await.unwrap(),
            2
        );

        tx.send(b"gamma".to_vec()).await.unwrap();
        let mut slab = [[0u8; super::tun_io::SLOT_CAP]; 4];
        let mut lens = [0usize; 4];
        assert_eq!(queue.read_slab(&mut slab, &mut lens).await.unwrap(), 1);
        assert_eq!(&slab[0][..lens[0]], b"gamma");
        assert_eq!(queue.write_slab(&slab, &lens, &[0]).await.unwrap(), 1);
        assert_eq!(
            *dev.written.lock().unwrap(),
            vec![b"w1".to_vec(), b"w2".to_vec(), b"gamma".to_vec()]
        );
    }
}

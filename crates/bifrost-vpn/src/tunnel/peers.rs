//! WireGuard cryptokey routing. Each peer owns its own handshake, timers,
//! filter and bounded queue. Only peer zero can publish directory state.
use super::*;
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, Mutex};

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
        let (sender, rx) = mpsc::channel(128);
        senders.push(sender);
        let queue = Queue {
            dev,
            rx: Mutex::new(rx),
        };
        workers.push(async move {
            let mut attempt = retry;
            loop {
                if let Ok(socket) = udp(p, attempt, i).await {
                    let _ = exchange(p, options, &queue, tx, socket, i).await;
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
                attempt = attempt.wrapping_add(1);
                sleep(Duration::from_secs(1)).await;
            }
        });
    }
    let mut buf = vec![0; 65536];
    loop {
        let n = tokio::select! {
            _=workers.next()=>return Err(inactive()),
            n=dev.read(&mut buf)=>n?,
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Ok(h) = etherparse::Ipv4HeaderSlice::from_slice(&buf[..n]) {
            if let Some(i) = p.peers.owner(h.destination_addr()) {
                if senders[i].try_send(buf[..n].to_vec()).is_err() {
                    p.plane
                        .private_full
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }
}

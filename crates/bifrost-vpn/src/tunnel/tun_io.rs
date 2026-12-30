//! Batched, zero-copy TUN device I/O and Linux transmit-queue sizing.
//!
//! On Linux, configuring `tx_queue_len(4096)` (with automatic fallback to the
//! kernel default) eliminates TUN TX queue drops under 4096-flow bursts without
//! paying userspace TCP checksum overhead from `IFF_VNET_HDR` GRO/GSO.
use super::pool::BufPool;
use std::{future::Future, io};

/// Maximum number of packets drained or written in one batch turn.
pub(crate) const TUN_BATCH: usize = 32;

/// Fixed slot size for zero-copy TUN/WireGuard packet slabs (covers MTU + headers).
pub(crate) const SLOT_CAP: usize = 2048;

/// Target Linux TUN `tx_queue_len` to absorb 4096-flow bursts without TX drops.
#[cfg(target_os = "linux")]
pub(crate) const LINUX_TX_QUEUE_LEN: u32 = 4096;

/// Reusable scratch buffer for `read_batch` callers that need owned `Vec<u8>`s.
pub(crate) struct TunReadScratch {
    pub(crate) single: Vec<u8>,
}

impl Default for TunReadScratch {
    fn default() -> Self {
        Self {
            single: vec![0u8; SLOT_CAP],
        }
    }
}

/// Marker scratch type kept for uniform `Link::write_batch` call sites.
#[derive(Default)]
pub(crate) struct TunWriteScratch;

/// Try building a Linux TUN device with `tx_queue_len(4096)` first, falling back
/// to the kernel default queue length if the host kernel rejects it.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn build_with_fallback<T, E>(
    mut try_build: impl FnMut(bool) -> Result<T, E>,
) -> Result<T, E> {
    match try_build(true) {
        Ok(dev) => Ok(dev),
        Err(_) => try_build(false),
    }
}

/// Drain up to `TUN_BATCH` packets into `out` after `first_n` bytes were read
/// into `scratch.single`, using non-blocking `try_recv_one`.
pub(crate) fn drain_read_batch_with(
    first_n: usize,
    mut try_recv_one: impl FnMut(&mut [u8]) -> io::Result<usize>,
    scratch: &mut TunReadScratch,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> usize {
    if first_n == 0 {
        return 0;
    }
    let before = out.len();
    let mut pkt = pool.take();
    pkt.extend_from_slice(&scratch.single[..first_n]);
    out.push(pkt);

    while out.len() - before < TUN_BATCH {
        match try_recv_one(&mut scratch.single) {
            Ok(0) => break,
            Ok(len) => {
                let mut pkt = pool.take();
                pkt.extend_from_slice(&scratch.single[..len]);
                out.push(pkt);
            }
            Err(_) => break,
        }
    }
    out.len() - before
}

/// Drain 1..=`bufs.len()` packets from an `mpsc::Receiver<Vec<u8>>` into a
/// pre-allocated slab (used by `PrivateLink` and multi-peer `Queue`).
pub(crate) async fn drain_channel_slab(
    rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
    bufs: &mut [[u8; SLOT_CAP]],
    lens: &mut [usize],
) -> usize {
    let Some(first) = rx.recv().await else {
        return 0;
    };
    let cap = bufs.len().min(lens.len());
    let n0 = first.len().min(SLOT_CAP);
    bufs[0][..n0].copy_from_slice(&first[..n0]);
    lens[0] = n0;
    let mut count = 1usize;
    while count < cap {
        let Ok(pkt) = rx.try_recv() else {
            break;
        };
        let n = pkt.len().min(SLOT_CAP);
        bufs[count][..n].copy_from_slice(&pkt[..n]);
        lens[count] = n;
        count += 1;
    }
    count
}

/// Drain up to `bufs.len()` packets directly into a pre-allocated slab after
/// `first_n` bytes were read into `bufs[0]`, with zero heap allocations.
pub(crate) fn drain_slab_with(
    first_n: usize,
    mut try_recv_one: impl FnMut(&mut [u8]) -> io::Result<usize>,
    bufs: &mut [[u8; SLOT_CAP]],
    lens: &mut [usize],
) -> usize {
    if first_n == 0 || bufs.is_empty() || lens.is_empty() {
        return 0;
    }
    let cap = bufs.len().min(lens.len());
    lens[0] = first_n;
    let mut count = 1usize;
    while count < cap {
        match try_recv_one(&mut bufs[count]) {
            Ok(0) => break,
            Ok(len) => {
                lens[count] = len;
                count += 1;
            }
            Err(_) => break,
        }
    }
    count
}

/// Generic portable batch writer sending slices via non-blocking `try_send_one`
/// and falling back to async `send_one` on `WouldBlock`.
pub(crate) async fn write_slices_with<'a, Fut>(
    mut try_send_one: impl FnMut(&[u8]) -> io::Result<usize>,
    mut send_one: impl FnMut(&'a [u8]) -> Fut,
    bufs: &'a [[u8; SLOT_CAP]],
    lens: &[usize],
    order: &[usize],
) -> io::Result<usize>
where
    Fut: Future<Output = io::Result<usize>>,
{
    let mut written = 0usize;
    for &idx in order {
        let len = lens[idx];
        if len == 0 {
            continue;
        }
        let payload = &bufs[idx][..len];
        match try_send_one(payload) {
            Ok(n) if n == len => written += 1,
            Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if send_one(payload).await? != len {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                written += 1;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(written)
}

/// Generic portable batch writer for owned `Vec<u8>` batches (used by `internet.rs`).
pub(crate) async fn write_batch_with<'a, Fut>(
    mut try_send_one: impl FnMut(&[u8]) -> io::Result<usize>,
    mut send_one: impl FnMut(&'a [u8]) -> Fut,
    batch: &'a [Vec<u8>],
) -> io::Result<usize>
where
    Fut: Future<Output = io::Result<usize>>,
{
    for pkt in batch {
        if pkt.is_empty() {
            continue;
        }
        match try_send_one(pkt) {
            Ok(n) if n == pkt.len() => {}
            Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if send_one(pkt).await? != pkt.len() {
                    return Err(io::ErrorKind::WriteZero.into());
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(batch.len())
}

#[cfg(target_os = "linux")]
pub(crate) fn build_linux_device(
    mut make_builder: impl FnMut() -> tun_rs::DeviceBuilder,
) -> io::Result<tun_rs::AsyncDevice> {
    build_with_fallback(|qlen| {
        let mut b = make_builder();
        if qlen {
            b = b.tx_queue_len(LINUX_TX_QUEUE_LEN);
        }
        b.build_async()
    })
}

async fn recv_first(dev: &tun_rs::AsyncDevice, buf: &mut [u8]) -> io::Result<usize> {
    #[cfg(target_os = "windows")]
    {
        // `AsyncDevice::recv()` on Windows cancels its background wait thread on
        // every `tokio::select!` drop and synchronously blocks in
        // `WaitForSingleObject(10ms)`. `poll_recv` reuses the single `RecvTask`
        // across cancelled polls without creating kernel events per packet.
        std::future::poll_fn(|cx| dev.poll_recv(cx, buf)).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        dev.recv(buf).await
    }
}

pub(crate) async fn read_batch_device(
    dev: &tun_rs::AsyncDevice,
    scratch: &mut TunReadScratch,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> io::Result<usize> {
    let first_n = recv_first(dev, &mut scratch.single).await?;
    Ok(drain_read_batch_with(
        first_n,
        |buf| dev.try_recv(buf),
        scratch,
        out,
        pool,
    ))
}

pub(crate) async fn write_batch_device(
    dev: &tun_rs::AsyncDevice,
    _scratch: &mut TunWriteScratch,
    batch: &mut [Vec<u8>],
) -> io::Result<usize> {
    write_batch_with(|p| dev.try_send(p), |p| dev.send(p), batch).await
}

pub(crate) async fn read_slab_device(
    dev: &tun_rs::AsyncDevice,
    bufs: &mut [[u8; SLOT_CAP]],
    lens: &mut [usize],
) -> io::Result<usize> {
    let first_n = recv_first(dev, &mut bufs[0]).await?;
    Ok(drain_slab_with(
        first_n,
        |buf| dev.try_recv(buf),
        bufs,
        lens,
    ))
}

pub(crate) async fn write_slab_device(
    dev: &tun_rs::AsyncDevice,
    bufs: &[[u8; SLOT_CAP]],
    lens: &[usize],
    order: &[usize],
) -> io::Result<usize> {
    write_slices_with(|p| dev.try_send(p), |p| dev.send(p), bufs, lens, order).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn linux_fallback_probes_queue_length_before_plain() {
        let mut seen = Vec::new();
        let chosen = build_with_fallback(|qlen| {
            seen.push(qlen);
            if qlen {
                Err("unsupported")
            } else {
                Ok("plain")
            }
        })
        .unwrap();
        assert_eq!(chosen, "plain");
        assert_eq!(seen, vec![true, false]);

        let fast =
            build_with_fallback(|qlen| if qlen { Ok("deep") } else { Err("unexpected") }).unwrap();
        assert_eq!(fast, "deep");
    }

    #[test]
    fn batch_read_and_slab_drain_ready_packets_and_handle_eof() {
        let pool = BufPool::default();
        let mut scratch = TunReadScratch::default();
        let mut out = Vec::new();
        assert_eq!(
            drain_read_batch_with(0, |_| Ok(0), &mut scratch, &mut out, &pool),
            0
        );

        scratch.single[..5].copy_from_slice(b"first");
        let mut queue = VecDeque::from(vec![
            Ok(b"second".to_vec()),
            Ok(b"third".to_vec()),
            Err(io::ErrorKind::WouldBlock),
        ]);
        let n = drain_read_batch_with(
            5,
            |buf| match queue.pop_front() {
                Some(Ok(data)) => {
                    buf[..data.len()].copy_from_slice(&data);
                    Ok(data.len())
                }
                Some(Err(kind)) => Err(kind.into()),
                None => Ok(0),
            },
            &mut scratch,
            &mut out,
            &pool,
        );
        assert_eq!(n, 3);
        assert_eq!(
            out,
            vec![b"first".to_vec(), b"second".to_vec(), b"third".to_vec()]
        );

        let mut slab = [[0u8; SLOT_CAP]; 4];
        let mut lens = [0usize; 4];
        assert_eq!(drain_slab_with(0, |_| Ok(0), &mut slab, &mut lens), 0);
        slab[0][..2].copy_from_slice(b"s0");
        let mut q2: VecDeque<io::Result<Vec<u8>>> =
            VecDeque::from(vec![Ok(b"s1".to_vec()), Ok(vec![])]);
        let m = drain_slab_with(
            2,
            |buf| match q2.pop_front() {
                Some(Ok(d)) => {
                    buf[..d.len()].copy_from_slice(&d);
                    Ok(d.len())
                }
                _ => Err(io::ErrorKind::WouldBlock.into()),
            },
            &mut slab,
            &mut lens,
        );
        assert_eq!(m, 2);
        assert_eq!(&slab[0][..lens[0]], b"s0");
        assert_eq!(&slab[1][..lens[1]], b"s1");
    }

    #[tokio::test]
    async fn portable_writers_handle_would_block_short_writes_and_errors() {
        let mut sent = Vec::new();
        let mut call = 0usize;
        let batch = vec![vec![], b"aaa".to_vec(), b"bbbb".to_vec()];
        let n = write_batch_with(
            |p| {
                call += 1;
                if call == 1 {
                    sent.push(p.to_vec());
                    Ok(p.len())
                } else {
                    Err(io::ErrorKind::WouldBlock.into())
                }
            },
            |p| {
                let data = p.to_vec();
                async move { Ok(data.len()) }
            },
            &batch,
        )
        .await
        .unwrap();
        assert_eq!(n, 3);
        assert_eq!(sent, vec![b"aaa".to_vec()]);

        let short = write_batch_with(|_| Ok(1), |_| async { Ok(1) }, &[b"abc".to_vec()])
            .await
            .unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::WriteZero);

        let async_short = write_batch_with(
            |_| Err(io::ErrorKind::WouldBlock.into()),
            |_| async { Ok(1) },
            &[b"abc".to_vec()],
        )
        .await
        .unwrap_err();
        assert_eq!(async_short.kind(), io::ErrorKind::WriteZero);

        let fatal = write_batch_with(
            |_| Err(io::ErrorKind::BrokenPipe.into()),
            |_| async { Ok(0) },
            &[b"abc".to_vec()],
        )
        .await
        .unwrap_err();
        assert_eq!(fatal.kind(), io::ErrorKind::BrokenPipe);

        let mut slab = [[0u8; SLOT_CAP]; 3];
        slab[0][..2].copy_from_slice(b"hi");
        slab[2][..3].copy_from_slice(b"bye");
        let lens = [2, 0, 3];
        let mut order_seen = Vec::new();
        let mut attempts = 0usize;
        let w = write_slices_with(
            |p| {
                attempts += 1;
                if attempts == 1 {
                    order_seen.push(p.to_vec());
                    Ok(p.len())
                } else {
                    Err(io::ErrorKind::WouldBlock.into())
                }
            },
            |p| {
                let d = p.to_vec();
                async move { Ok(d.len()) }
            },
            &slab,
            &lens,
            &[2, 1, 0],
        )
        .await
        .unwrap();
        assert_eq!(w, 2);
        assert_eq!(order_seen, vec![b"bye".to_vec()]);

        let err_short = write_slices_with(|_| Ok(1), |_| async { Ok(1) }, &slab, &lens, &[0])
            .await
            .unwrap_err();
        assert_eq!(err_short.kind(), io::ErrorKind::WriteZero);

        let err_async = write_slices_with(
            |_| Err(io::ErrorKind::WouldBlock.into()),
            |_| async { Ok(1) },
            &slab,
            &lens,
            &[0],
        )
        .await
        .unwrap_err();
        assert_eq!(err_async.kind(), io::ErrorKind::WriteZero);

        let (tx_ch, mut rx_ch) = tokio::sync::mpsc::channel(4);
        tx_ch.send(b"c0".to_vec()).await.unwrap();
        tx_ch.send(b"c1!".to_vec()).await.unwrap();
        drop(tx_ch);
        let mut ch_slab = [[0u8; SLOT_CAP]; 4];
        let mut ch_lens = [0usize; 4];
        assert_eq!(
            drain_channel_slab(&mut rx_ch, &mut ch_slab, &mut ch_lens).await,
            2
        );
        assert_eq!(&ch_slab[0][..ch_lens[0]], b"c0");
        assert_eq!(&ch_slab[1][..ch_lens[1]], b"c1!");
        assert_eq!(
            drain_channel_slab(&mut rx_ch, &mut ch_slab, &mut ch_lens).await,
            0
        );

        let err_pipe = write_slices_with(
            |_| Err(io::ErrorKind::BrokenPipe.into()),
            |_| async { Ok(0) },
            &slab,
            &lens,
            &[0],
        )
        .await
        .unwrap_err();
        assert_eq!(err_pipe.kind(), io::ErrorKind::BrokenPipe);
    }
}

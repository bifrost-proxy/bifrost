//! Batched TUN I/O and Linux `IFF_VNET_HDR` TSO/GSO/GRO offload helpers.
//!
//! On Linux, enables `offload(true)` and raises `tx_queue_len` to 4096 with
//! automatic fallback when the kernel or container policy rejects either
//! option. On macOS and Windows, drains ready packets per wakeup via
//! non-blocking `try_recv` / `try_send` so TUN syscalls and Tokio scheduler
//! transitions are amortized across bursts.
use super::pool::{BufPool, HEADROOM};
#[cfg(any(not(target_os = "linux"), test))]
use std::future::Future;
use std::io;

pub(crate) const TUN_BATCH: usize = 64;
#[cfg(target_os = "linux")]
pub(crate) const LINUX_TX_QUEUE_LEN: u32 = 4096;

/// Reusable scratch buffers for `Link::read_batch`.
pub(crate) struct TunReadScratch {
    #[cfg(target_os = "linux")]
    pub(crate) raw: Vec<u8>,
    #[cfg(target_os = "linux")]
    pub(crate) split_bufs: Vec<Vec<u8>>,
    #[cfg(target_os = "linux")]
    pub(crate) split_sizes: Vec<usize>,
    pub(crate) single: Vec<u8>,
}

impl Default for TunReadScratch {
    fn default() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            raw: vec![0u8; tun_rs::VIRTIO_NET_HDR_LEN + 65_536],
            #[cfg(target_os = "linux")]
            split_bufs: (0..tun_rs::IDEAL_BATCH_SIZE)
                .map(|_| vec![0u8; 2048])
                .collect(),
            #[cfg(target_os = "linux")]
            split_sizes: vec![0usize; tun_rs::IDEAL_BATCH_SIZE],
            single: vec![0u8; 65_536],
        }
    }
}

/// Reusable scratch state for `Link::write_batch` (Linux `GROTable`).
#[derive(Default)]
pub(crate) struct TunWriteScratch {
    #[cfg(target_os = "linux")]
    pub(crate) gro: tun_rs::GROTable,
}

/// Prepare a packet buffer with `HEADROOM` leading zero bytes so Linux
/// `send_multiple` can write `VirtioNetHdr` in place without reallocating.
#[inline]
pub(crate) fn pack_with_headroom(pool: &BufPool, payload: &[u8]) -> Vec<u8> {
    let mut buf = pool.take();
    let needed = HEADROOM + payload.len();
    if buf.capacity() < needed {
        buf.reserve(needed - buf.capacity());
    }
    buf.resize(HEADROOM, 0);
    buf.extend_from_slice(payload);
    buf
}

/// Slice the IP packet payload out of a buffer built with `HEADROOM`.
#[inline]
pub(crate) fn payload_after_headroom(buf: &[u8]) -> &[u8] {
    buf.get(HEADROOM..).unwrap_or(&[])
}

/// Try Linux TUN provisioning options in priority order:
/// `(offload, tx_queue_len)` = `(true, true) -> (true, false) -> (false, true) -> (false, false)`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn build_with_fallback<T, E>(
    mut attempt: impl FnMut(bool, bool) -> Result<T, E>,
) -> Result<T, E> {
    for (offload, qlen) in [(true, true), (true, false), (false, true)] {
        if let Ok(dev) = attempt(offload, qlen) {
            return Ok(dev);
        }
    }
    attempt(false, false)
}

/// Copy `count` GSO-split packets from `bufs[..count]` with `sizes[..count]`
/// into pooled buffers in `out`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn copy_split_packets(
    bufs: &[Vec<u8>],
    sizes: &[usize],
    count: usize,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) {
    for i in 0..count {
        let len = sizes[i];
        if len > 0 {
            let mut pkt = pool.take();
            pkt.extend_from_slice(&bufs[i][..len]);
            out.push(pkt);
        }
    }
}

/// Drain an initial GSO-split batch plus any immediately queued split batches
/// up to `TUN_BATCH` packets.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn drain_split_batch(
    first: usize,
    bufs: &mut [Vec<u8>],
    sizes: &mut [usize],
    mut try_next: impl FnMut(&mut [Vec<u8>], &mut [usize]) -> io::Result<usize>,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> usize {
    if first == 0 {
        return 0;
    }
    let before = out.len();
    copy_split_packets(bufs, sizes, first, out, pool);
    while out.len() - before < TUN_BATCH {
        match try_next(bufs, sizes) {
            Ok(n) if n > 0 => copy_split_packets(bufs, sizes, n, out, pool),
            _ => break,
        }
    }
    out.len() - before
}

/// Generic portable batch reader drain: stores the already-received first
/// packet from `scratch.single[..first_n]` and drains up to `TUN_BATCH - 1`
/// additional packets via `try_recv_one`.
#[cfg(any(not(target_os = "linux"), test))]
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

/// Generic portable batch writer: sends payloads via `try_send_one`, falling
/// back to async `send_one` on `WouldBlock`.
#[cfg(any(not(target_os = "linux"), test))]
pub(crate) async fn write_batch_with<'a, Fut>(
    mut try_send_one: impl FnMut(&[u8]) -> io::Result<usize>,
    mut send_one: impl FnMut(&'a [u8]) -> Fut,
    batch: &'a [Vec<u8>],
) -> io::Result<usize>
where
    Fut: Future<Output = io::Result<usize>>,
{
    for pkt in batch {
        let payload = payload_after_headroom(pkt);
        if payload.is_empty() {
            continue;
        }
        match try_send_one(payload) {
            Ok(n) if n == payload.len() => {}
            Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if send_one(payload).await? != payload.len() {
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
    build_with_fallback(|offload, qlen| {
        let mut b = make_builder();
        if offload {
            b = b.offload(true);
        }
        if qlen {
            b = b.tx_queue_len(LINUX_TX_QUEUE_LEN);
        }
        b.build_async()
    })
}

#[cfg(target_os = "linux")]
pub(crate) async fn read_batch_device(
    dev: &tun_rs::AsyncDevice,
    scratch: &mut TunReadScratch,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> io::Result<usize> {
    let first = dev
        .recv_multiple(
            &mut scratch.raw,
            &mut scratch.split_bufs,
            &mut scratch.split_sizes,
            0,
        )
        .await?;
    Ok(drain_split_batch(
        first,
        &mut scratch.split_bufs,
        &mut scratch.split_sizes,
        |b, sz| dev.try_recv_multiple(&mut scratch.raw, b, sz, 0),
        out,
        pool,
    ))
}

#[cfg(target_os = "linux")]
pub(crate) async fn write_batch_device(
    dev: &tun_rs::AsyncDevice,
    scratch: &mut TunWriteScratch,
    batch: &mut [Vec<u8>],
) -> io::Result<usize> {
    if !batch.is_empty() {
        dev.send_multiple(&mut scratch.gro, batch, HEADROOM).await?;
    }
    Ok(batch.len())
}

#[cfg(target_os = "linux")]
pub(crate) async fn read_single_device(
    dev: &tun_rs::AsyncDevice,
    buf: &mut [u8],
) -> io::Result<usize> {
    if !dev.tcp_gso() {
        return dev.recv(buf).await;
    }
    let mut scratch = TunReadScratch::default();
    let n = dev
        .recv_multiple(
            &mut scratch.raw,
            &mut scratch.split_bufs,
            &mut scratch.split_sizes,
            0,
        )
        .await?;
    let len = if n == 0 {
        0
    } else {
        scratch.split_sizes[0].min(buf.len())
    };
    buf[..len].copy_from_slice(&scratch.split_bufs[0][..len]);
    Ok(len)
}

#[cfg(target_os = "linux")]
pub(crate) async fn write_single_device(dev: &tun_rs::AsyncDevice, buf: &[u8]) -> io::Result<()> {
    let written = if dev.tcp_gso() {
        let hdr = [0u8; tun_rs::VIRTIO_NET_HDR_LEN];
        dev.send_vectored(&[io::IoSlice::new(&hdr), io::IoSlice::new(buf)])
            .await?
            .saturating_sub(hdr.len())
    } else {
        dev.send(buf).await?
    };
    if written != buf.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn read_batch_device(
    dev: &tun_rs::AsyncDevice,
    scratch: &mut TunReadScratch,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) -> io::Result<usize> {
    let first_n = dev.recv(&mut scratch.single).await?;
    Ok(drain_read_batch_with(
        first_n,
        |buf| dev.try_recv(buf),
        scratch,
        out,
        pool,
    ))
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn write_batch_device(
    dev: &tun_rs::AsyncDevice,
    _scratch: &mut TunWriteScratch,
    batch: &mut [Vec<u8>],
) -> io::Result<usize> {
    write_batch_with(|p| dev.try_send(p), |p| dev.send(p), batch).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn linux_fallback_probes_offload_and_queue_length_in_order() {
        let mut seen = Vec::new();
        let chosen = build_with_fallback(|offload, qlen| {
            seen.push((offload, qlen));
            if offload || qlen {
                Err("unsupported")
            } else {
                Ok("plain")
            }
        })
        .unwrap();
        assert_eq!(chosen, "plain");
        assert_eq!(
            seen,
            vec![(true, true), (true, false), (false, true), (false, false)]
        );

        let fast = build_with_fallback(|offload, qlen| {
            if offload && qlen {
                Ok("full")
            } else {
                Err("unexpected")
            }
        })
        .unwrap();
        assert_eq!(fast, "full");
    }

    #[test]
    fn copy_split_packets_skips_empty_slots_and_uses_pool() {
        let pool = BufPool::default();
        let bufs = vec![b"pkt-a".to_vec(), b"ignored".to_vec(), b"pkt-b!".to_vec()];
        let sizes = [5, 0, 6];
        let mut out = Vec::new();
        copy_split_packets(&bufs, &sizes, 3, &mut out, &pool);
        assert_eq!(out, vec![b"pkt-a".to_vec(), b"pkt-b!".to_vec()]);
    }

    #[test]
    fn headroom_packing_and_unwrapping_preserve_payload_and_reserve_header_space() {
        let pool = BufPool::new(4, 16);
        let packed = pack_with_headroom(&pool, b"hello-ip-packet-longer-than-default");
        assert_eq!(packed.len(), HEADROOM + 35);
        assert!(packed[..HEADROOM].iter().all(|&b| b == 0));
        assert_eq!(
            payload_after_headroom(&packed),
            b"hello-ip-packet-longer-than-default"
        );
        assert_eq!(payload_after_headroom(&[1, 2, 3]), &[] as &[u8]);
        let scratch = TunReadScratch::default();
        assert_eq!(scratch.single.len(), 65_536);
        let _w = TunWriteScratch::default();
    }

    #[test]
    fn portable_batch_read_drains_ready_packets_and_handles_eof() {
        let pool = BufPool::default();
        let mut scratch = TunReadScratch::default();
        let mut out = Vec::new();
        let mut extra = VecDeque::from(vec![b"two".to_vec(), b"three".to_vec(), Vec::new()]);

        scratch.single[..3].copy_from_slice(b"one");
        let n = drain_read_batch_with(
            3,
            |buf| match extra.pop_front() {
                Some(p) => {
                    buf[..p.len()].copy_from_slice(&p);
                    Ok(p.len())
                }
                None => Err(io::ErrorKind::WouldBlock.into()),
            },
            &mut scratch,
            &mut out,
            &pool,
        );
        assert_eq!(n, 3);
        assert_eq!(
            out,
            vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
        );

        let eof = drain_read_batch_with(
            0,
            |_| Err(io::ErrorKind::WouldBlock.into()),
            &mut scratch,
            &mut out,
            &pool,
        );
        assert_eq!(eof, 0);
    }

    #[tokio::test]
    async fn portable_batch_write_handles_would_block_short_writes_and_errors() {
        let pool = BufPool::default();
        let batch = vec![
            vec![0; HEADROOM],
            pack_with_headroom(&pool, b"fast"),
            pack_with_headroom(&pool, b"slow"),
        ];
        let mut sent = Vec::new();
        let mut calls = 0usize;
        let written = write_batch_with(
            |p| {
                calls += 1;
                if calls == 2 {
                    Err(io::ErrorKind::WouldBlock.into())
                } else {
                    sent.push(p.to_vec());
                    Ok(p.len())
                }
            },
            |p| {
                let len = p.len();
                async move { Ok(len) }
            },
            &batch,
        )
        .await
        .unwrap();
        assert_eq!(written, 3);
        assert_eq!(sent, vec![b"fast".to_vec()]);

        let err = write_batch_with(
            |_| Ok(1),
            |p| {
                let len = p.len();
                async move { Ok(len) }
            },
            &batch[1..2],
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);

        let err = write_batch_with(
            |_| Err(io::ErrorKind::WouldBlock.into()),
            |_| async { Ok(1) },
            &batch[1..2],
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);

        let err = write_batch_with(
            |_| Err(io::ErrorKind::BrokenPipe.into()),
            |p| {
                let len = p.len();
                async move { Ok(len) }
            },
            &batch[1..2],
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn drain_split_batch_merges_queued_gso_chunks_and_handles_eof() {
        let pool = BufPool::default();
        let mut bufs = vec![b"p1".to_vec(), b"p2".to_vec()];
        let mut sizes = vec![2, 2];
        let mut out = Vec::new();
        let mut round = 0usize;
        let count = drain_split_batch(
            2,
            &mut bufs,
            &mut sizes,
            |b, sz| {
                round += 1;
                if round == 1 {
                    b[0] = b"p3".to_vec();
                    sz[0] = 2;
                    Ok(1)
                } else {
                    Err(io::ErrorKind::WouldBlock.into())
                }
            },
            &mut out,
            &pool,
        );
        assert_eq!(count, 3);
        assert_eq!(out, vec![b"p1".to_vec(), b"p2".to_vec(), b"p3".to_vec()]);
        assert_eq!(
            drain_split_batch(0, &mut bufs, &mut sizes, |_, _| Ok(0), &mut out, &pool),
            0
        );
    }
}

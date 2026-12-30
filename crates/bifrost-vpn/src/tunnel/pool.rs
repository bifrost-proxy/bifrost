//! Bounded, batch-amortized packet buffer pool for the VPN data plane.
//! Keeps allocations off the hot path while capping resident memory and
//! discarding oversized GRO-coalesced buffers.
use std::sync::{Arc, Mutex};

/// Leading bytes reserved in TUN-bound buffers so Linux `tun-rs` GRO can
/// prepend `VirtioNetHdr` (10 bytes) in place without copying the packet.
pub(crate) const HEADROOM: usize = 16;

/// Default allocation size for a single MTU + headroom + WireGuard AEAD buffer.
pub(crate) const DEFAULT_BUF_CAP: usize = 2048;

/// Drop recycled buffers larger than this (for example 64 KiB GRO super-frames)
/// so one burst cannot permanently pin megabytes in the pool.
const MAX_RECYCLED_CAP: usize = 4096;

/// Buffer capacity allowing Linux `tun-rs` TCP GRO to coalesce up to a full
/// 64 KiB super-frame in place (`2 * HEADROOM + u16::MAX`).
#[cfg(any(target_os = "linux", test))]
pub(crate) const TUN_GRO_BUF_CAP: usize = 65_536 + 2 * HEADROOM;

/// Upper bound on cached buffers per pool (~1 MiB at 2 KiB each).
const MAX_POOLED_BUFS: usize = 512;

/// Upper bound on cached 64 KiB TUN GRO TX buffers (~4 MiB on Linux).
#[cfg(any(target_os = "linux", test))]
const MAX_GRO_POOLED_BUFS: usize = 64;

#[derive(Clone)]
pub(crate) struct BufPool {
    inner: Arc<Mutex<Vec<Vec<u8>>>>,
    max_pooled: usize,
    default_cap: usize,
    max_recycled_cap: usize,
}

impl Default for BufPool {
    fn default() -> Self {
        Self::new(MAX_POOLED_BUFS, DEFAULT_BUF_CAP)
    }
}

impl BufPool {
    pub(crate) fn new(max_pooled: usize, default_cap: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Vec::with_capacity(max_pooled.min(256)))),
            max_pooled,
            default_cap,
            max_recycled_cap: default_cap.max(MAX_RECYCLED_CAP),
        }
    }

    /// Pool sized for TUN write buffers. On Linux this provides 64 KiB capacity
    /// so `tun-rs::send_multiple` can coalesce TCP segments via `IFF_VNET_HDR` GRO
    /// without hitting `InsufficientCap` or reallocating.
    #[cfg(target_os = "linux")]
    pub(crate) fn tun_tx() -> Self {
        Self::new(MAX_GRO_POOLED_BUFS, TUN_GRO_BUF_CAP)
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn tun_tx() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn take(&self) -> Vec<u8> {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(mut buf) = guard.pop() {
                buf.clear();
                return buf;
            }
        }
        Vec::with_capacity(self.default_cap)
    }

    #[inline]
    pub(crate) fn put(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 || buf.capacity() > self.max_recycled_cap {
            return;
        }
        buf.clear();
        if let Ok(mut guard) = self.inner.lock() {
            if guard.len() < self.max_pooled {
                guard.push(buf);
            }
        }
    }

    /// Pop up to `count` buffers in one lock acquisition and allocate the rest.
    #[cfg(test)]
    pub(crate) fn take_batch(&self, out: &mut Vec<Vec<u8>>, count: usize) {
        if count == 0 {
            return;
        }
        out.reserve(count);
        let mut taken = 0;
        if let Ok(mut guard) = self.inner.lock() {
            while taken < count {
                let Some(mut buf) = guard.pop() else {
                    break;
                };
                buf.clear();
                out.push(buf);
                taken += 1;
            }
        }
        while taken < count {
            out.push(Vec::with_capacity(self.default_cap));
            taken += 1;
        }
    }

    /// Recycle a whole batch in one lock acquisition.
    pub(crate) fn put_batch(&self, items: &mut Vec<Vec<u8>>) {
        if items.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            for mut buf in items.drain(..) {
                if guard.len() >= self.max_pooled {
                    break;
                }
                if buf.capacity() > 0 && buf.capacity() <= self.max_recycled_cap {
                    buf.clear();
                    guard.push(buf);
                }
            }
        }
        items.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_recycles_within_bounds_and_drops_oversized_buffers() {
        let pool = BufPool::new(4, 2048);
        let mut b = pool.take();
        assert!(b.capacity() >= 2048);
        b.extend_from_slice(&[7; 128]);
        pool.put(b);
        assert_eq!(pool.len(), 1);

        let reused = pool.take();
        assert!(reused.is_empty());
        assert!(reused.capacity() >= 2048);
        assert_eq!(pool.len(), 0);

        // Oversized (e.g. GRO-coalesced) and zero-capacity buffers are never retained.
        pool.put(Vec::with_capacity(MAX_RECYCLED_CAP + 1));
        pool.put(Vec::new());
        assert_eq!(pool.len(), 0);

        let mut batch = Vec::new();
        pool.take_batch(&mut batch, 0);
        assert!(batch.is_empty());
        pool.take_batch(&mut batch, 6);
        assert_eq!(batch.len(), 6);
        pool.put_batch(&mut batch);
        assert!(batch.is_empty());
        assert_eq!(pool.len(), 4);

        pool.take_batch(&mut batch, 5);
        assert_eq!(batch.len(), 5);
        assert_eq!(pool.len(), 0);
        pool.put_batch(&mut Vec::new());

        let gro = BufPool::tun_tx();
        let b = gro.take();
        assert!(b.capacity() >= DEFAULT_BUF_CAP);
        gro.put(b);
        assert_eq!(gro.len(), 1);

        let large = BufPool::new(MAX_GRO_POOLED_BUFS, TUN_GRO_BUF_CAP);
        let lb = large.take();
        assert!(lb.capacity() >= TUN_GRO_BUF_CAP);
        large.put(lb);
        assert_eq!(large.len(), 1);
    }
}

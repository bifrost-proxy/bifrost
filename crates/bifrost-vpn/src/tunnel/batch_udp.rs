//! Zero-copy batched UDP transport for WireGuard.
//!
//! - On Linux: uses `recvmmsg(2)` and `sendmmsg(2)` directly over L2-resident
//!   fixed packet slabs with stack `iovec`/`mmsghdr` arrays (zero heap
//!   allocations and zero extra memcpy per batch).
//! - On macOS / Windows: drains ready datagrams via `try_recv` / `try_send`
//!   after a single readiness wait directly over the same fixed slabs.
use super::tun_io::SLOT_CAP;
use std::io;
use tokio::net::UdpSocket;

/// Maximum datagrams received or sent per batch syscall.
pub(crate) const UDP_BATCH: usize = 32;

/// L2-cache-resident receive slab (32 × 2 KiB = 64 KiB) owned by one tunnel loop.
pub(crate) struct UdpRecvScratch {
    bufs: Box<[[u8; SLOT_CAP]; UDP_BATCH]>,
    lens: [usize; UDP_BATCH],
}

impl UdpRecvScratch {
    pub(crate) fn new() -> Self {
        Self {
            bufs: vec![[0u8; SLOT_CAP]; UDP_BATCH]
                .into_boxed_slice()
                .try_into()
                .expect("exact UDP_BATCH slab"),
            lens: [0; UDP_BATCH],
        }
    }

    #[inline]
    pub(crate) fn packet(&self, index: usize) -> &[u8] {
        &self.bufs[index][..self.lens[index]]
    }
}

pub(crate) struct BatchUdp {
    socket: UdpSocket,
}

impl BatchUdp {
    pub(crate) fn new(socket: UdpSocket) -> Self {
        Self { socket }
    }

    /// Receive 1..=`limit` datagrams directly into `scratch` with zero copies.
    pub(crate) async fn recv_batch_in_place(
        &self,
        scratch: &mut UdpRecvScratch,
        limit: usize,
    ) -> io::Result<usize> {
        let slots = limit.clamp(1, UDP_BATCH);
        #[cfg(target_os = "linux")]
        {
            linux::recv_batch_linux(&self.socket, scratch, slots).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.recv_batch_portable(scratch, slots).await
        }
    }

    #[cfg(any(not(target_os = "linux"), test))]
    pub(crate) async fn recv_batch_portable(
        &self,
        scratch: &mut UdpRecvScratch,
        slots: usize,
    ) -> io::Result<usize> {
        let first = loop {
            let n = self.socket.recv(&mut scratch.bufs[0]).await?;
            if n > 0 {
                break n;
            }
        };
        scratch.lens[0] = first;
        let mut received = 1usize;
        while received < slots {
            match self.socket.try_recv(&mut scratch.bufs[received]) {
                Ok(n) if n > 0 => {
                    scratch.lens[received] = n;
                    received += 1;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        Ok(received)
    }

    /// Send `lens.len()` datagrams directly from `bufs[i][..lens[i]]` with zero copies.
    pub(crate) async fn send_batch_slices(
        &self,
        bufs: &[[u8; SLOT_CAP]],
        lens: &[usize],
    ) -> io::Result<usize> {
        if lens.is_empty() {
            return Ok(0);
        }
        #[cfg(target_os = "linux")]
        {
            linux::send_batch_linux(&self.socket, bufs, lens).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.send_batch_portable(bufs, lens).await
        }
    }

    #[cfg(any(not(target_os = "linux"), test))]
    pub(crate) async fn send_batch_portable(
        &self,
        bufs: &[[u8; SLOT_CAP]],
        lens: &[usize],
    ) -> io::Result<usize> {
        let mut sent = 0usize;
        while sent < lens.len() {
            let len = lens[sent];
            match self.socket.try_send(&bufs[sent][..len]) {
                Ok(_) => sent += 1,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    self.socket.writable().await?;
                }
                Err(err) => return Err(err),
            }
        }
        Ok(sent)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{UdpRecvScratch, SLOT_CAP, UDP_BATCH};
    use std::{io, mem::MaybeUninit, os::fd::AsRawFd, ptr};
    use tokio::{io::Interest, net::UdpSocket};

    // The mmsg flags parameter is unsigned on musl and signed on glibc.
    // Let each libc binding select the type of MSG_DONTWAIT.
    fn try_recvmmsg_once(
        socket: &UdpSocket,
        scratch: &mut UdpRecvScratch,
        slots: usize,
    ) -> io::Result<usize> {
        let n = slots.min(UDP_BATCH);
        let mut iovecs: [libc::iovec; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut msgs: [libc::mmsghdr; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        for i in 0..n {
            iovecs[i].iov_base = scratch.bufs[i].as_mut_ptr().cast();
            iovecs[i].iov_len = SLOT_CAP;
            msgs[i].msg_hdr.msg_iov = &mut iovecs[i];
            msgs[i].msg_hdr.msg_iovlen = 1;
        }
        let count = socket.try_io(Interest::READABLE, || {
            let rc = unsafe {
                libc::recvmmsg(
                    socket.as_raw_fd(),
                    msgs.as_mut_ptr(),
                    n as libc::c_uint,
                    libc::MSG_DONTWAIT as _,
                    ptr::null_mut(),
                )
            };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(rc as usize)
            }
        })?;
        for (slot, msg) in scratch.lens.iter_mut().zip(&msgs[..count]) {
            *slot = msg.msg_len as usize;
        }
        Ok(count)
    }

    pub(super) async fn recv_batch_linux(
        socket: &UdpSocket,
        scratch: &mut UdpRecvScratch,
        slots: usize,
    ) -> io::Result<usize> {
        loop {
            socket.readable().await?;
            match try_recvmmsg_once(socket, scratch, slots) {
                Ok(n) if n > 0 => return Ok(n),
                Ok(_) => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(err),
            }
        }
    }

    fn try_sendmmsg_once(
        socket: &UdpSocket,
        bufs: &[[u8; SLOT_CAP]],
        lens: &[usize],
    ) -> io::Result<usize> {
        let n = lens.len().min(UDP_BATCH);
        let mut iovecs: [libc::iovec; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut msgs: [libc::mmsghdr; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        for i in 0..n {
            iovecs[i].iov_base = bufs[i].as_ptr().cast_mut().cast();
            iovecs[i].iov_len = lens[i];
            msgs[i].msg_hdr.msg_iov = &mut iovecs[i];
            msgs[i].msg_hdr.msg_iovlen = 1;
        }
        socket.try_io(Interest::WRITABLE, || {
            let rc = unsafe {
                libc::sendmmsg(
                    socket.as_raw_fd(),
                    msgs.as_mut_ptr(),
                    n as libc::c_uint,
                    libc::MSG_DONTWAIT as _,
                )
            };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(rc as usize)
            }
        })
    }

    pub(super) async fn send_batch_linux(
        socket: &UdpSocket,
        bufs: &[[u8; SLOT_CAP]],
        lens: &[usize],
    ) -> io::Result<usize> {
        let mut offset = 0usize;
        while offset < lens.len() {
            let end = lens.len().min(offset + UDP_BATCH);
            match try_sendmmsg_once(socket, &bufs[offset..end], &lens[offset..end]) {
                Ok(n) if n > 0 => offset += n,
                Ok(_) => socket.writable().await?,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    socket.writable().await?;
                }
                Err(err) => return Err(err),
            }
        }
        Ok(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn batch_udp_round_trips_in_place_and_portable_paths() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();

        let tx = BatchUdp::new(a);
        let rx = BatchUdp::new(b);
        let mut scratch = UdpRecvScratch::new();
        assert_eq!(tx.send_batch_slices(&[], &[]).await.unwrap(), 0);

        let mut bufs = vec![[0u8; SLOT_CAP]; 8];
        let mut lens = Vec::new();
        let mut expected = Vec::new();
        for (i, slot) in bufs.iter_mut().enumerate() {
            let len = 64 + i * 128;
            slot[..len].fill(0x20 + i as u8);
            lens.push(len);
            expected.push(slot[..len].to_vec());
        }
        assert_eq!(tx.send_batch_slices(&bufs, &lens).await.unwrap(), 8);

        let mut got = Vec::new();
        while got.len() < 8 {
            let n = rx
                .recv_batch_in_place(&mut scratch, UDP_BATCH)
                .await
                .unwrap();
            assert!(n > 0);
            for i in 0..n {
                got.push(scratch.packet(i).to_vec());
            }
        }
        assert_eq!(got, expected);

        assert_eq!(
            tx.send_batch_portable(&bufs[..3], &lens[..3])
                .await
                .unwrap(),
            3
        );
        let mut got_p = Vec::new();
        while got_p.len() < 3 {
            let n = rx
                .recv_batch_portable(&mut scratch, UDP_BATCH)
                .await
                .unwrap();
            assert!(n > 0);
            for i in 0..n {
                got_p.push(scratch.packet(i).to_vec());
            }
        }
        assert_eq!(got_p, expected[..3]);

        // Exercise multi-chunk batching (> UDP_BATCH = 32) on both Linux and portable paths.
        let mut many_bufs = vec![[0u8; SLOT_CAP]; UDP_BATCH + 4];
        let mut many_lens = Vec::with_capacity(UDP_BATCH + 4);
        for (i, slot) in many_bufs.iter_mut().enumerate() {
            let len = 32 + (i % 16);
            slot[..len].fill(i as u8);
            many_lens.push(len);
        }
        assert_eq!(
            tx.send_batch_slices(&many_bufs, &many_lens).await.unwrap(),
            UDP_BATCH + 4
        );
        let mut got_many = 0usize;
        while got_many < UDP_BATCH + 4 {
            let n = rx
                .recv_batch_in_place(&mut scratch, UDP_BATCH)
                .await
                .unwrap();
            assert!(n > 0);
            for i in 0..n {
                let index = got_many + i;
                assert_eq!(scratch.packet(i), &many_bufs[index][..many_lens[index]]);
            }
            got_many += n;
        }
    }
}

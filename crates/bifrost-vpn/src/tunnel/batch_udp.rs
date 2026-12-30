//! Batched UDP I/O for the WireGuard client.
//!
//! On Linux, uses `recvmmsg` / `sendmmsg` with reusable `UdpRecvScratch` and
//! stack-allocated `iovec`/`mmsghdr` arrays (zero heap allocations per syscall),
//! plus best-effort `UDP_GRO` receive splitting and `UDP_SEGMENT` transmit GSO
//! that degrade cleanly on unsupported kernels or NICs. On macOS and Windows,
//! drains up to 64 datagrams per readiness event via non-blocking `try_recv` /
//! `try_send`.
use super::pool::BufPool;
use std::{
    io,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::net::UdpSocket;

pub(crate) const UDP_BATCH: usize = 64;
#[cfg(any(target_os = "linux", test))]
const MAX_GSO_SEGMENTS: usize = 16;
#[cfg(any(target_os = "linux", test))]
const MAX_GSO_BYTES: usize = 65_507;
#[cfg(any(target_os = "linux", test))]
const MIN_GSO_SEG_LEN: usize = 64;
#[cfg(any(target_os = "linux", test))]
const MAX_GSO_SEG_LEN: usize = 1500;
const RX_SLOT_CAP: usize = 2048;

/// Reusable receive scratch owned by one UDP reader loop so Linux `recvmmsg`
/// + `UDP_GRO` never allocates or frees 64 KiB pages on the hot path.
pub(crate) struct UdpRecvScratch {
    #[cfg(target_os = "linux")]
    bufs: Vec<Vec<u8>>,
    #[cfg(target_os = "linux")]
    cmsgs: Vec<[u64; 4]>,
    #[cfg(target_os = "linux")]
    meta: Vec<(usize, usize)>,
    #[cfg(target_os = "linux")]
    gro_mode: bool,
    #[cfg(not(target_os = "linux"))]
    _portable: (),
}

impl UdpRecvScratch {
    pub(crate) fn new(gro_enabled: bool) -> Self {
        #[cfg(target_os = "linux")]
        {
            let slots = if gro_enabled { 16 } else { UDP_BATCH };
            let cap = if gro_enabled { 65_536 } else { RX_SLOT_CAP };
            Self {
                bufs: (0..slots).map(|_| vec![0u8; cap]).collect(),
                cmsgs: vec![[0u64; 4]; slots],
                meta: Vec::with_capacity(slots),
                gro_mode: gro_enabled,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = gro_enabled;
            Self { _portable: () }
        }
    }
}

/// Describe a contiguous prefix of `packets` eligible for Linux `UDP_SEGMENT`
/// transmit GSO: all segments except possibly the last share the exact same
/// wire length `seg_len`, and the last segment has `1..=seg_len` bytes.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct GsoRun {
    pub(crate) count: usize,
    pub(crate) seg_len: u16,
    pub(crate) total_bytes: usize,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn plan_gso_run(packets: &[Vec<u8>]) -> Option<GsoRun> {
    if packets.len() < 2 {
        return None;
    }
    let seg_len = packets[0].len();
    if !(MIN_GSO_SEG_LEN..=MAX_GSO_SEG_LEN).contains(&seg_len) {
        return None;
    }
    let mut count = 1usize;
    let mut total_bytes = seg_len;
    for pkt in &packets[1..] {
        if count >= MAX_GSO_SEGMENTS {
            break;
        }
        let len = pkt.len();
        if len == 0 || len > seg_len || total_bytes + len > MAX_GSO_BYTES {
            break;
        }
        total_bytes += len;
        count += 1;
        if len < seg_len {
            // Only the trailing segment in a UDP_SEGMENT payload may be shorter.
            break;
        }
    }
    (count >= 2).then_some(GsoRun {
        count,
        seg_len: seg_len as u16,
        total_bytes,
    })
}

/// Copy one received datagram (splitting `UDP_GRO` coalesced payloads when
/// `gro_size > 0`) into pooled buffers in `out`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn copy_gro_datagram(
    data: &[u8],
    gro_size: usize,
    out: &mut Vec<Vec<u8>>,
    pool: &BufPool,
) {
    if data.is_empty() {
        return;
    }
    if gro_size == 0 || data.len() <= gro_size {
        let mut buf = pool.take();
        buf.extend_from_slice(data);
        out.push(buf);
        return;
    }
    for chunk in data.chunks(gro_size) {
        let mut buf = pool.take();
        buf.extend_from_slice(chunk);
        out.push(buf);
    }
}

pub(crate) struct BatchUdp {
    socket: Arc<UdpSocket>,
    #[cfg(target_os = "linux")]
    gso_enabled: AtomicBool,
    #[cfg(target_os = "linux")]
    gro_enabled: bool,
    #[cfg(not(target_os = "linux"))]
    _gso_probe: AtomicBool,
}

impl BatchUdp {
    pub(crate) fn new(socket: UdpSocket) -> Self {
        #[cfg(target_os = "linux")]
        let gro_enabled = linux::try_enable_udp_gro(&socket);
        Self {
            socket: Arc::new(socket),
            #[cfg(target_os = "linux")]
            gso_enabled: AtomicBool::new(true),
            #[cfg(target_os = "linux")]
            gro_enabled,
            #[cfg(not(target_os = "linux"))]
            _gso_probe: AtomicBool::new(false),
        }
    }

    pub(crate) fn make_recv_scratch(&self) -> UdpRecvScratch {
        #[cfg(target_os = "linux")]
        {
            UdpRecvScratch::new(self.gro_enabled)
        }
        #[cfg(not(target_os = "linux"))]
        {
            UdpRecvScratch::new(false)
        }
    }

    pub(crate) fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.socket.peer_addr()
    }

    pub(crate) async fn recv_batch(
        &self,
        scratch: &mut UdpRecvScratch,
        out: &mut Vec<Vec<u8>>,
        pool: &BufPool,
        max_packets: usize,
    ) -> io::Result<usize> {
        let limit = max_packets.clamp(1, UDP_BATCH);
        let before = out.len();
        #[cfg(target_os = "linux")]
        {
            match linux::recv_batch_linux(&self.socket, scratch, out, pool, limit, self.gro_enabled)
                .await
            {
                Ok(n) => return Ok(n),
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP)
                    ) => {}
                Err(err) => return Err(err),
            }
        }
        let _ = scratch;
        self.recv_batch_portable(out, pool, limit).await?;
        Ok(out.len() - before)
    }

    async fn recv_batch_portable(
        &self,
        out: &mut Vec<Vec<u8>>,
        pool: &BufPool,
        limit: usize,
    ) -> io::Result<usize> {
        let mut received = 0usize;
        loop {
            self.socket.readable().await?;
            while received < limit {
                let mut buf = pool.take();
                if buf.capacity() < RX_SLOT_CAP {
                    buf.reserve(RX_SLOT_CAP - buf.capacity());
                }
                buf.resize(RX_SLOT_CAP, 0);
                match self.socket.try_recv(&mut buf) {
                    Ok(n) if n > 0 => {
                        buf.truncate(n);
                        out.push(buf);
                        received += 1;
                    }
                    Ok(_) => pool.put(buf),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        pool.put(buf);
                        break;
                    }
                    Err(err) => {
                        pool.put(buf);
                        if received > 0 {
                            return Ok(received);
                        }
                        return Err(err);
                    }
                }
            }
            if received > 0 {
                return Ok(received);
            }
        }
    }

    pub(crate) async fn send_batch(&self, packets: &[Vec<u8>]) -> io::Result<usize> {
        if packets.is_empty() {
            return Ok(0);
        }
        #[cfg(target_os = "linux")]
        {
            return linux::send_batch_linux(&self.socket, packets, &self.gso_enabled).await;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self._gso_probe.load(Ordering::Relaxed);
            self.send_batch_portable(packets).await
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn send_batch_portable(&self, packets: &[Vec<u8>]) -> io::Result<usize> {
        let mut sent = 0usize;
        while sent < packets.len() {
            match self.socket.try_send(&packets[sent]) {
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
    use super::*;
    use std::{mem::MaybeUninit, os::fd::AsRawFd, ptr};
    use tokio::io::Interest;

    const LINUX_SOL_UDP: libc::c_int = libc::IPPROTO_UDP;
    const LINUX_UDP_SEGMENT: libc::c_int = 103;
    const LINUX_UDP_GRO: libc::c_int = 104;

    pub(super) fn try_enable_udp_gro(socket: &UdpSocket) -> bool {
        let enable: libc::c_int = 1;
        // SAFETY: valid open UDP socket fd and aligned c_int value.
        let rc = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                LINUX_SOL_UDP,
                LINUX_UDP_GRO,
                (&enable as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        rc == 0
    }

    fn parse_gro_cmsg(msg: &libc::msghdr) -> usize {
        if msg.msg_controllen == 0 || msg.msg_control.is_null() {
            return 0;
        }
        // SAFETY: `msg` was populated by the kernel `recvmmsg` call with a valid
        // aligned control buffer owned by `UdpRecvScratch`.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == LINUX_SOL_UDP && (*cmsg).cmsg_type == LINUX_UDP_GRO {
                    let data = libc::CMSG_DATA(cmsg);
                    let mut size = 0u16;
                    ptr::copy_nonoverlapping(
                        data,
                        (&mut size as *mut u16).cast::<u8>(),
                        std::mem::size_of::<u16>(),
                    );
                    return usize::from(size);
                }
                cmsg = libc::CMSG_NXTHDR(msg, cmsg);
            }
        }
        0
    }

    /// Perform one non-blocking `recvmmsg` using stack arrays and persistent
    /// `UdpRecvScratch` buffers (zero heap allocations, no raw pointers across `.await`).
    fn try_recvmmsg_once(
        socket: &UdpSocket,
        scratch: &mut UdpRecvScratch,
        slots: usize,
        gro_enabled: bool,
    ) -> io::Result<usize> {
        let n = slots.min(scratch.bufs.len()).min(UDP_BATCH);
        let cmsg_len = unsafe { libc::CMSG_SPACE(std::mem::size_of::<u16>() as u32) as usize };
        let mut iovecs: [libc::iovec; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut msgs: [libc::mmsghdr; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        for i in 0..n {
            iovecs[i].iov_base = scratch.bufs[i].as_mut_ptr().cast();
            iovecs[i].iov_len = scratch.bufs[i].len();
            msgs[i].msg_hdr.msg_iov = &mut iovecs[i];
            msgs[i].msg_hdr.msg_iovlen = 1;
            if gro_enabled {
                msgs[i].msg_hdr.msg_control = scratch.cmsgs[i].as_mut_ptr().cast();
                msgs[i].msg_hdr.msg_controllen = cmsg_len as _;
            }
        }
        let count = socket.try_io(Interest::READABLE, || {
            let rc = unsafe {
                libc::recvmmsg(
                    socket.as_raw_fd(),
                    msgs.as_mut_ptr(),
                    n as libc::c_uint,
                    libc::MSG_DONTWAIT,
                    ptr::null_mut(),
                )
            };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(rc as usize)
            }
        })?;
        scratch.meta.clear();
        for m in &msgs[..count] {
            let gro = if gro_enabled {
                parse_gro_cmsg(&m.msg_hdr)
            } else {
                0
            };
            scratch.meta.push((m.msg_len as usize, gro));
        }
        Ok(count)
    }

    pub(super) async fn recv_batch_linux(
        socket: &UdpSocket,
        scratch: &mut UdpRecvScratch,
        out: &mut Vec<Vec<u8>>,
        pool: &BufPool,
        limit: usize,
        gro_enabled: bool,
    ) -> io::Result<usize> {
        if scratch.gro_mode != gro_enabled {
            *scratch = UdpRecvScratch::new(gro_enabled);
        }
        let slots = if gro_enabled {
            limit.min(16)
        } else {
            limit.min(UDP_BATCH)
        };
        let count = loop {
            socket.readable().await?;
            match try_recvmmsg_once(socket, scratch, slots, gro_enabled) {
                Ok(n) if n > 0 => break n,
                Ok(_) => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(err),
            }
        };
        let before = out.len();
        for i in 0..count {
            let (len, gro) = scratch.meta[i];
            copy_gro_datagram(&scratch.bufs[i][..len], gro, out, pool);
        }
        Ok(out.len() - before)
    }

    fn try_send_gso(socket: &UdpSocket, packets: &[Vec<u8>], run: &GsoRun) -> io::Result<()> {
        let mut iovecs: [libc::iovec; MAX_GSO_SEGMENTS] =
            unsafe { MaybeUninit::zeroed().assume_init() };
        for (i, p) in packets[..run.count].iter().enumerate() {
            iovecs[i].iov_base = p.as_ptr().cast_mut().cast();
            iovecs[i].iov_len = p.len();
        }
        let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<u16>() as u32) as usize };
        let mut ctrl = [0u64; 4];
        let mut msg: libc::msghdr = unsafe { MaybeUninit::zeroed().assume_init() };
        msg.msg_iov = iovecs.as_mut_ptr();
        msg.msg_iovlen = run.count as _;
        msg.msg_control = ctrl.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_space as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = LINUX_SOL_UDP;
            (*cmsg).cmsg_type = LINUX_UDP_SEGMENT;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<u16>() as u32) as _;
            ptr::copy_nonoverlapping(
                (&run.seg_len as *const u16).cast::<u8>(),
                libc::CMSG_DATA(cmsg),
                std::mem::size_of::<u16>(),
            );
        }
        socket.try_io(Interest::WRITABLE, || {
            let rc = unsafe { libc::sendmsg(socket.as_raw_fd(), &msg, libc::MSG_DONTWAIT) };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    }

    /// Perform one non-blocking `sendmmsg` using stack arrays (zero heap allocation).
    fn try_sendmmsg_once(socket: &UdpSocket, slice: &[Vec<u8>]) -> io::Result<usize> {
        let n = slice.len().min(UDP_BATCH);
        let mut iovecs: [libc::iovec; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut msgs: [libc::mmsghdr; UDP_BATCH] = unsafe { MaybeUninit::zeroed().assume_init() };
        for i in 0..n {
            iovecs[i].iov_base = slice[i].as_ptr().cast_mut().cast();
            iovecs[i].iov_len = slice[i].len();
            msgs[i].msg_hdr.msg_iov = &mut iovecs[i];
            msgs[i].msg_hdr.msg_iovlen = 1;
        }
        socket.try_io(Interest::WRITABLE, || {
            let rc = unsafe {
                libc::sendmmsg(
                    socket.as_raw_fd(),
                    msgs.as_mut_ptr(),
                    n as libc::c_uint,
                    libc::MSG_DONTWAIT,
                )
            };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(rc as usize)
            }
        })
    }

    async fn send_mmsg_chunk(socket: &UdpSocket, packets: &[Vec<u8>]) -> io::Result<usize> {
        let mut offset = 0usize;
        while offset < packets.len() {
            let slice = &packets[offset..packets.len().min(offset + UDP_BATCH)];
            match try_sendmmsg_once(socket, slice) {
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

    pub(super) async fn send_batch_linux(
        socket: &UdpSocket,
        packets: &[Vec<u8>],
        gso_enabled: &AtomicBool,
    ) -> io::Result<usize> {
        let mut offset = 0usize;
        while offset < packets.len() {
            if gso_enabled.load(Ordering::Relaxed) {
                if let Some(run) = plan_gso_run(&packets[offset..]) {
                    match try_send_gso(socket, &packets[offset..], &run) {
                        Ok(()) => {
                            offset += run.count;
                            continue;
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            socket.writable().await?;
                            continue;
                        }
                        Err(err)
                            if matches!(
                                err.raw_os_error(),
                                Some(libc::EINVAL)
                                    | Some(libc::EIO)
                                    | Some(libc::ENOPROTOOPT)
                                    | Some(libc::EOPNOTSUPP)
                                    | Some(libc::EMSGSIZE)
                            ) =>
                        {
                            gso_enabled.store(false, Ordering::Relaxed);
                        }
                        Err(err) => return Err(err),
                    }
                }
            }
            let end = if gso_enabled.load(Ordering::Relaxed) {
                let mut next = offset + 1;
                while next < packets.len() && plan_gso_run(&packets[next..]).is_none() {
                    next += 1;
                }
                next
            } else {
                packets.len()
            };
            offset += send_mmsg_chunk(socket, &packets[offset..end]).await?;
        }
        Ok(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gso_planner_groups_uniform_runs_with_optional_short_tail() {
        assert_eq!(plan_gso_run(&[]), None);
        assert_eq!(plan_gso_run(&[vec![1; 1280]]), None);
        assert_eq!(plan_gso_run(&[vec![1; 32], vec![2; 32]]), None);
        assert_eq!(plan_gso_run(&[vec![1; 1501], vec![2; 1501]]), None);

        let packets = vec![vec![1; 1312], vec![2; 1312], vec![3; 500], vec![4; 1312]];
        assert_eq!(
            plan_gso_run(&packets),
            Some(GsoRun {
                count: 3,
                seg_len: 1312,
                total_bytes: 1312 * 2 + 500,
            })
        );

        let capped = vec![vec![9; 1312]; MAX_GSO_SEGMENTS + 4];
        assert_eq!(
            plan_gso_run(&capped),
            Some(GsoRun {
                count: MAX_GSO_SEGMENTS,
                seg_len: 1312,
                total_bytes: MAX_GSO_SEGMENTS * 1312,
            })
        );

        let growing = vec![vec![1; 200], vec![2; 400]];
        assert_eq!(plan_gso_run(&growing), None);
    }

    #[test]
    fn gro_splitter_preserves_single_and_splits_coalesced_payloads() {
        let pool = BufPool::new(16, 2048);
        let mut out = Vec::new();
        copy_gro_datagram(&[], 0, &mut out, &pool);
        assert!(out.is_empty());

        copy_gro_datagram(&[1, 2, 3], 0, &mut out, &pool);
        assert_eq!(out, vec![vec![1, 2, 3]]);
        out.clear();

        let mut coalesced = vec![10u8; 100];
        coalesced.extend_from_slice(&[20u8; 100]);
        coalesced.extend_from_slice(&[30u8; 40]);
        copy_gro_datagram(&coalesced, 100, &mut out, &pool);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], vec![10u8; 100]);
        assert_eq!(out[1], vec![20u8; 100]);
        assert_eq!(out[2], vec![30u8; 40]);
    }

    #[tokio::test]
    async fn batch_udp_round_trips_mixed_and_uniform_batches() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let a_addr = a.local_addr().unwrap();
        let b_addr = b.local_addr().unwrap();
        a.connect(b_addr).await.unwrap();
        b.connect(a_addr).await.unwrap();

        let tx = BatchUdp::new(a);
        let rx = BatchUdp::new(b);
        let mut scratch = rx.make_recv_scratch();
        assert_eq!(tx.peer_addr().unwrap(), b_addr);
        assert_eq!(tx.send_batch(&[]).await.unwrap(), 0);

        let mut sent = vec![vec![0xaa; 1312], vec![0xbb; 1312], vec![0xcc; 200]];
        for i in 0..8u8 {
            sent.push(vec![i; 128 + usize::from(i) * 10]);
        }
        assert_eq!(tx.send_batch(&sent).await.unwrap(), sent.len());

        let pool = BufPool::default();
        let mut received = Vec::new();
        while received.len() < sent.len() {
            let n = rx
                .recv_batch(&mut scratch, &mut received, &pool, UDP_BATCH)
                .await
                .unwrap();
            assert!(n > 0);
        }
        assert_eq!(received, sent);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_batch_udp_exercises_sendmmsg_and_non_gro_recvmmsg_fallbacks() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();

        let tx = BatchUdp::new(a);
        let mut rx = BatchUdp::new(b);
        tx.gso_enabled.store(false, Ordering::Relaxed);
        rx.gro_enabled = false;
        let mut scratch = UdpRecvScratch::new(true);

        let sent = vec![vec![0x11; 1312], vec![0x22; 1312], vec![0x33; 180]];
        assert_eq!(tx.send_batch(&sent).await.unwrap(), 3);
        let pool = BufPool::default();
        let mut received = Vec::new();
        while received.len() < 3 {
            rx.recv_batch(&mut scratch, &mut received, &pool, UDP_BATCH)
                .await
                .unwrap();
        }
        assert_eq!(received, sent);
        pool.put_batch(&mut received);
    }

    #[tokio::test]
    async fn portable_recv_batch_drains_multiple_datagrams() {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        let rx = BatchUdp::new(b);
        for msg in [b"p1".as_slice(), b"p2", b"p3"] {
            a.send(msg).await.unwrap();
        }
        let pool = BufPool::new(8, 64);
        let mut got = Vec::new();
        while got.len() < 3 {
            let n = rx
                .recv_batch_portable(&mut got, &pool, UDP_BATCH)
                .await
                .unwrap();
            assert!(n > 0);
        }
        assert_eq!(got, vec![b"p1".to_vec(), b"p2".to_vec(), b"p3".to_vec()]);
    }
}

//! Resolve only live locally originated flows for profiles with process_name rules.
use netstat2::{
    AddressFamilyFlags as Family, ProtocolFlags as Proto, ProtocolSocketInfo as Socket,
};
use std::{io, net::SocketAddr, path::Path, time::Duration};

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied,"Cannot determine unique socket owner for process_name. Check process inspection permissions")
}

fn identify(src: SocketAddr, dst: SocketAddr, udp: bool) -> io::Result<String> {
    let family = if src.is_ipv4() {
        Family::IPV4
    } else {
        Family::IPV6
    };
    let protocol = if udp { Proto::UDP } else { Proto::TCP };
    let sockets = netstat2::iterate_sockets_info(family, protocol).map_err(|_| missing())?;
    let mut owner = None;
    for socket in sockets.flatten() {
        let matches = match socket.protocol_socket_info {
            Socket::Tcp(t) => {
                !udp && t.local_port == src.port()
                    && t.remote_port == dst.port()
                    && t.local_addr.to_canonical() == src.ip().to_canonical()
                    && t.remote_addr.to_canonical() == dst.ip().to_canonical()
            }
            Socket::Udp(u) => {
                udp && u.local_port == src.port()
                    && (u.local_addr.is_unspecified()
                        || u.local_addr.to_canonical() == src.ip().to_canonical())
            }
        };
        if !matches {
            continue;
        }
        let Some(&pid) = socket.associated_pids.first() else {
            return Err(missing());
        };
        if pid == 0
            || socket.associated_pids.iter().any(|p| *p != pid)
            || owner.is_some_and(|old| old != pid)
        {
            return Err(missing());
        }
        owner = Some(pid);
    }
    let pid = owner.ok_or_else(missing)?;
    let (name, path) = super::get_process_info(pid);
    if let Some(file) = path
        .as_deref()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|f| f.to_str())
    {
        return Ok(file.into());
    }
    if name.is_empty() || name.starts_with("PID:") {
        return Err(missing());
    }
    Ok(name)
}

/// Bound concurrent process inspections. Keep the permit inside the blocking
/// task so a timed-out or cancelled request cannot leave an unbounded queue.
pub async fn flow_process(src: SocketAddr, dst: SocketAddr, udp: bool) -> io::Result<String> {
    static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    tokio::time::timeout(Duration::from_secs(3), async move {
        let permit = SCANS.acquire().await.map_err(|_| missing())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            identify(src, dst, udp)
        })
        .await
        .map_err(io::Error::other)?
    })
    .await?
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream, UdpSocket};
    #[tokio::test]
    async fn live_client_socket_owners() {
        let expected = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dst = server.local_addr().unwrap();
        let tcp = TcpStream::connect(dst).await.unwrap();
        let (_peer, src) = server.accept().await.unwrap();
        assert_eq!(tcp.local_addr().unwrap(), src);
        assert_eq!(flow_process(src, dst, false).await.unwrap(), expected);
        let udp = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let addr = SocketAddr::new(dst.ip(), udp.local_addr().unwrap().port());
        assert_eq!(flow_process(addr, dst, true).await.unwrap(), expected);
        assert!(flow_process(addr, "192.0.2.1:0".parse().unwrap(), false)
            .await
            .is_err());
    }
}

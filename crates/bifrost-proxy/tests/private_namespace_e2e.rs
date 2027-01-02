use bifrost_core::Protocol;
use bifrost_policy::policy::Center;
use bifrost_proxy::runtime::ProxyRuntime as AdminState;
use bifrost_proxy::{ProxyConfig, ProxyServer, ResolvedRules, RulesResolver};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    task::JoinHandle,
};
const BODY: &[u8] = b"private-guard-origin-ok";
const DENIED: [&str; 4] = [
    "10.77.0.254",
    "[::ffff:10.77.0.254]",
    "node.BIFROST.INTERNAL.",
    "bifrost.internal",
];

struct Rewrites;
impl RulesResolver for Rewrites {
    fn resolve_with_context(
        &self,
        url: &str,
        _method: &str,
        _headers: &HashMap<String, String>,
        _cookies: &HashMap<String, String>,
    ) -> ResolvedRules {
        let Ok(uri) = url::Url::parse(url) else {
            return ResolvedRules::default();
        };
        let host = uri.host_str().unwrap_or_default();
        let rewrite = if host.eq_ignore_ascii_case("rewrite.invalid") {
            Some("blocked.bifrost.internal")
        } else if host.eq_ignore_ascii_case("rewrite-ip.invalid") {
            Some("10.77.0.254")
        } else if host != "127.0.0.1" {
            // A known good origin behind the private name/IP proves that
            // ordinary host rewrites cannot override reservation.
            Some("127.0.0.1")
        } else {
            None
        };
        ResolvedRules {
            name_independent_route: true,
            host: rewrite.map(|h| format!("{h}:{}", uri.port().unwrap_or(80))),
            host_protocol: rewrite.map(|_| Protocol::Host),
            ..Default::default()
        }
    }
}
struct Task(JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct Proxy {
    addr: SocketAddr,
    _task: Task,
}
impl Proxy {
    async fn start(policies: Arc<Center>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut state = AdminState::new(addr.port());
        state.policies = policies;
        let server = ProxyServer::new(ProxyConfig {
            port: addr.port(),
            app_intercept_include: vec![],
            enable_socks: true,
            ..Default::default()
        })
        .with_admin_state(state)
        .with_rules(Arc::new(Rewrites));
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task = Task(tokio::spawn(async move {
            server
                .run_with_listener_ready(listener, Some(ready_tx))
                .await
                .unwrap();
        }));
        ready_rx.await.expect("proxy failed to start");
        Self { addr, _task: task }
    }
    async fn http(&self, host: &str, port: u16, connect: bool, allowed: bool) {
        let authority = format!("{host}:{port}");
        let mut socket = TcpStream::connect(self.addr).await.unwrap();
        let request = if connect {
            format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n")
        } else {
            format!("GET http://{authority}/test HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n")
        };
        socket.write_all(request.as_bytes()).await.unwrap();
        let header = read_headers(&mut socket).await.unwrap();
        let text = String::from_utf8_lossy(&header);
        if allowed {
            assert!(text.starts_with("HTTP/1.1 200"), "{request} => {text}");
            if connect {
                socket
                    .write_all(
                        b"GET /test HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                assert!(read_headers(&mut socket)
                    .await
                    .unwrap()
                    .starts_with(b"HTTP/1.1 200"));
            }
            let mut body = vec![0; BODY.len()];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(body, BODY);
        } else {
            assert!(text.starts_with("HTTP/1.1 502"), "{request} => {text}");
        }
    }
    async fn socks(&self, host: &str, port: u16, allowed: bool) {
        let mut socket = socks_handshake(self.addr).await;
        let mut req = vec![5, 1, 0];
        req.extend(socks_target(host, port));
        socket.write_all(&req).await.unwrap();
        let (reply, _) = socks_reply(&mut socket).await;
        if allowed {
            assert_eq!(reply, 0, "{host}");
            socket
                .write_all(b"GET /test HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            assert!(read_headers(&mut socket)
                .await
                .unwrap()
                .starts_with(b"HTTP/1.1 200"));
            let mut body = vec![0; BODY.len()];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(body, BODY);
        } else {
            assert_ne!(reply, 0, "{host}");
        }
    }
    async fn udp(&self, host: &str, port: u16, allowed: bool) {
        let mut control = socks_handshake(self.addr).await;
        control
            .write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        let (reply, relay) = socks_reply(&mut control).await;
        assert_eq!(reply, 0);
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut packet = vec![0, 0, 0];
        packet.extend(socks_target(host, port));
        packet.extend(BODY);
        socket.send_to(&packet, relay).await.unwrap();
        let mut buf = [0; 512];
        let response = tokio::time::timeout(
            Duration::from_millis(if allowed { 4000 } else { 400 }),
            socket.recv_from(&mut buf),
        )
        .await;
        if allowed {
            let (len, from) = response.expect("UDP echo timed out").unwrap();
            assert_eq!(from, relay);
            assert!(buf[..len].ends_with(BODY), "{host}");
        } else {
            assert!(
                response.is_err(),
                "reserved UDP destination {host} was relayed"
            );
        }
    }
    async fn check(&self, host: &str, tcp: u16, udp: u16, allowed: bool) {
        self.http(host, tcp, false, allowed).await;
        self.http(host, tcp, true, allowed).await;
        self.socks(host, tcp, allowed).await;
        self.udp(host, udp, allowed).await;
    }
}
async fn read_headers(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 64 * 1024, "oversized headers");
        bytes.push(stream.read_u8().await?);
    }
    Ok(bytes)
}
async fn socks_handshake(addr: SocketAddr) -> TcpStream {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket.write_all(&[5, 1, 0]).await.unwrap();
    let mut answer = [0; 2];
    socket.read_exact(&mut answer).await.unwrap();
    assert_eq!(answer, [5, 0]);
    socket
}
fn socks_target(host: &str, port: u16) -> Vec<u8> {
    let host = host.trim_matches(['[', ']']);
    let mut data = match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => [vec![1], ip.octets().to_vec()].concat(),
        Ok(std::net::IpAddr::V6(ip)) => [vec![4], ip.octets().to_vec()].concat(),
        Err(_) => [vec![3, host.len() as u8], host.as_bytes().to_vec()].concat(),
    };
    data.extend(port.to_be_bytes());
    data
}
async fn socks_reply(stream: &mut TcpStream) -> (u8, SocketAddr) {
    let mut header = [0; 4];
    stream.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0], 5);
    let ip = match header[3] {
        1 => {
            let mut bytes = [0; 4];
            stream.read_exact(&mut bytes).await.unwrap();
            std::net::IpAddr::from(bytes)
        }
        4 => {
            let mut bytes = [0; 16];
            stream.read_exact(&mut bytes).await.unwrap();
            std::net::IpAddr::from(bytes)
        }
        _ => panic!("unexpected bound address: {header:?}"),
    };
    (
        header[1],
        SocketAddr::new(ip, stream.read_u16().await.unwrap()),
    )
}

#[tokio::test]
async fn private_reservation_guards_ordinary_ingress_after_live_activation_and_restart() {
    tokio::time::timeout(Duration::from_secs(60),async{
   bifrost_tls::init_crypto_provider();
   let origin=TcpListener::bind("127.0.0.1:0").await.unwrap(); let tcp=origin.local_addr().unwrap().port();
   let counter=Arc::new(std::sync::atomic::AtomicUsize::new(0)); let tcp_hits=counter.clone();
   let _origin=Task(tokio::spawn(async move{
      while let Ok((mut stream,_))=origin.accept().await {
        tcp_hits.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move { if read_headers(&mut stream).await.is_ok(){let _=stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",BODY.len()).as_bytes()).await; let _=stream.write_all(BODY).await;} });
      }
   }));
   let udp_socket=UdpSocket::bind("127.0.0.1:0").await.unwrap(); let udp=udp_socket.local_addr().unwrap().port(); let udp_hits=counter.clone();
   let _udp=Task(tokio::spawn(async move{let mut buf=[0;512];while let Ok((n,peer))=udp_socket.recv_from(&mut buf).await{udp_hits.fetch_add(1,std::sync::atomic::Ordering::SeqCst);udp_socket.send_to(&buf[..n],peer).await.unwrap();}}));
   let persistent=tempfile::tempdir().unwrap(); let center=Arc::new(Center::open(persistent.path())); let proxy=Proxy::start(center.clone()).await;
   assert!(!center.devices.private_network_reserved());
   for host in DENIED.into_iter().chain(["ordinary.invalid","127.0.0.1"]){proxy.check(host,tcp,udp,true).await;}
   center.reserve_private_network_namespace().unwrap(); assert!(center.devices.private_network_reserved());
   for proxy in [proxy] {
      let before=counter.load(std::sync::atomic::Ordering::SeqCst);
      for host in DENIED.into_iter().chain(["rewrite.invalid","rewrite-ip.invalid"]){proxy.check(host,tcp,udp,false).await;}
      assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst),before);
      for host in ["ordinary.invalid","127.0.0.1"]{proxy.check(host,tcp,udp,true).await;}
   }
   drop(center);
   let reopened=Arc::new(Center::open(persistent.path())); assert!(reopened.devices.private_network_reserved()); let proxy=Proxy::start(reopened).await;
   let before=counter.load(std::sync::atomic::Ordering::SeqCst);
   for host in DENIED.into_iter().chain(["rewrite.invalid","rewrite-ip.invalid"]){proxy.check(host,tcp,udp,false).await;}
   assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst),before);
   for host in ["ordinary.invalid","127.0.0.1"]{proxy.check(host,tcp,udp,true).await;}
   let fresh=tempfile::tempdir().unwrap(); let independent=Proxy::start(Arc::new(Center::open(fresh.path()))).await;
   independent.check(DENIED[0],tcp,udp,true).await;
 }).await.expect("private namespace ingress regression timed out");
}

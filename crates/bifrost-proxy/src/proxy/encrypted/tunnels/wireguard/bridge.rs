//! Connect authenticated encrypted ingress to the private overlay. A bridge
//! only handles reserved destinations, never the host's operating-system
//! sockets or ordinary internet outbound. The packet registry remains the
//! final authority after this transport boundary.
use super::{
    bridge_transport::{self, BridgeTuple, PacketIo, TcpLimits},
    private_network::{BridgeProtocol, BridgeRegistration, Network},
};
use bifrost_policy::policy::{
    devices::{Account, PrivateIdentity},
    Center,
};
use shadowsocks::relay::socks5::Address;
use std::{
    io::{self, ErrorKind},
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
const PACKETS: usize = 32;
const UDP_IDLE: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(crate) struct BridgeContext {
    network: Arc<Network>,
    policies: Arc<Center>,
    identity: PrivateIdentity,
}

impl BridgeContext {
    pub(crate) fn from_identity(
        network: Option<Arc<Network>>,
        policies: &Arc<Center>,
        identity: &PrivateIdentity,
    ) -> Option<Self> {
        let network = network?;
        if !network.private_bridge_enabled() {
            return None;
        }
        Some(Self {
            network,
            policies: policies.clone(),
            identity: identity.clone(),
        })
    }

    pub(crate) fn capture(
        network: Option<&Arc<Network>>,
        policies: &Arc<Center>,
        protocol: &str,
        account: &Account,
    ) -> Option<Self> {
        let identity = policies.devices.private_identity(protocol, account)?;
        Self::from_identity(network.cloned(), policies, &identity)
    }

    pub(crate) fn permitted(&self) -> bool {
        self.network.private_bridge_enabled()
            && self.network.snapshot(&self.policies).enabled
            && !self.policies.view().broken
            && self
                .policies
                .devices
                .validate_private_identity(&self.identity)
    }

    pub(crate) async fn revoked(&self) {
        self.identity.revoked().await;
    }

    /// Resolve only the reserved private namespace. An arbitrary public
    /// hostname is never resolved by this code.
    fn destination(&self, address: &Address, revision: u64) -> io::Result<SocketAddrV4> {
        if !self.permitted() || !self.network.policy_valid(&self.policies, revision) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let ip = match address {
            Address::SocketAddress(address) => match address.ip() {
                IpAddr::V4(ip) if ip.octets()[..3] == [10, 77, 0] => ip,
                _ => return Err(ErrorKind::PermissionDenied.into()),
            },
            Address::DomainNameAddress(host, _) => {
                let name = host.trim_end_matches('.').to_ascii_lowercase();
                let label = name
                    .strip_suffix(".bifrost.internal")
                    .filter(|label| {
                        !label.is_empty()
                            && label.len() <= 63
                            && label
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                    .ok_or(ErrorKind::PermissionDenied)?;
                self.policies
                    .devices
                    .private_dns_lookup(label)
                    .map(|(_, ip)| ip)
                    .ok_or(ErrorKind::PermissionDenied)?
            }
        };
        Ok(SocketAddrV4::new(ip, address.port()))
    }

    pub(crate) async fn connect_tcp(&self, destination: &Address) -> io::Result<BridgeTcp> {
        let revision = self.network.snapshot(&self.policies).revision;
        let destination = self.destination(destination, revision)?;
        let (registration, incoming) = self.network.open_bridge_at(
            self.policies.clone(),
            &self.identity,
            destination,
            BridgeProtocol::Tcp,
            revision,
        )?;
        let tuple = BridgeTuple::new(registration.source_port(), registration.destination())?;
        let (outgoing, packets_out) = mpsc::channel::<Vec<u8>>(PACKETS);
        let (application, transport) = tokio::io::duplex(64 * 1024);
        let (ready, established) = oneshot::channel();
        let registration = Arc::new(registration);
        let stop = registration.stop_receiver();
        let permit = registration.clone();
        let application_permit = BridgePermit {
            context: self.clone(),
            revision,
            registration: Some(registration.clone()),
            _dns: None,
        };
        let seed = rand::random();
        tokio::spawn(async move {
            let packets = PacketIo { incoming, outgoing };
            let relay = bridge_transport::run_tcp(
                tuple,
                packets,
                transport,
                ready,
                stop,
                move || permit.permit(),
                seed,
                TcpLimits::default(),
            );
            tokio::select! {
                biased;
                _ = registration.revoked() => {},
                _ = async { tokio::try_join!(relay, pump(registration.clone(), packets_out)) } => {},
            }
        });
        established
            .await
            .map_err(|_| ErrorKind::ConnectionAborted)??;
        Ok(BridgeTcp {
            inner: application,
            permit: application_permit,
        })
    }

    pub(crate) fn open_udp(&self, destination: &Address) -> io::Result<BridgeDatagram> {
        let revision = self.network.snapshot(&self.policies).revision;
        let destination = self.destination(destination, revision)?;
        let (input, app_input) = mpsc::channel::<Vec<u8>>(PACKETS);
        let (app_output, output) = mpsc::channel::<Vec<u8>>(PACKETS);
        if *destination.ip() == GATEWAY && destination.port() == 53 {
            let lease = self
                .network
                .open_dns_association_at(self.identity.device_id(), &self.policies, revision)
                .ok_or(ErrorKind::WouldBlock)?;
            let context = self.clone();
            let mut app_input = app_input;
            let task = tokio::spawn(async move {
                loop {
                    let payload = tokio::select! {
                        _ = context.identity.revoked() => break,
                        _ = context.network.policy_revoked(&context.policies,revision)=>break,
                        result = tokio::time::timeout(UDP_IDLE, app_input.recv()) => match result {
                            Ok(Some(payload)) => payload,
                            _ => break,
                        },
                    };
                    if !context.permitted()
                        || !context.network.policy_valid(&context.policies, revision)
                    {
                        break;
                    }
                    if let Some(response) = context.network.private_dns_payload(
                        context.identity.device_id(),
                        &payload,
                        &context.policies,
                        revision,
                    ) {
                        match context.network.with_identity(
                            &context.policies,
                            revision,
                            &context.identity,
                            None,
                            || app_output.try_send(response),
                        ) {
                            None => break,
                            Some(Ok(())) => {}
                            Some(Err(_)) => continue,
                        }
                    }
                }
            });
            return Ok(BridgeDatagram {
                input,
                output,
                task,
                permit: BridgePermit {
                    context: self.clone(),
                    revision,
                    registration: None,
                    _dns: Some(lease),
                },
            });
        }
        let (registration, incoming) = self.network.open_bridge_at(
            self.policies.clone(),
            &self.identity,
            destination,
            BridgeProtocol::Udp,
            revision,
        )?;
        let tuple = BridgeTuple::new(registration.source_port(), registration.destination())?;
        let (outgoing, packets_out) = mpsc::channel::<Vec<u8>>(PACKETS);
        let registration = Arc::new(registration);
        let stop = registration.stop_receiver();
        let permit = registration.clone();
        let application_permit = BridgePermit {
            context: self.clone(),
            revision,
            registration: Some(registration.clone()),
            _dns: None,
        };
        let task = tokio::spawn(async move {
            let packets = PacketIo { incoming, outgoing };
            let relay = bridge_transport::run_udp(
                tuple,
                packets,
                app_input,
                app_output,
                stop,
                move || permit.permit(),
                UDP_IDLE,
            );
            tokio::select! {
                biased;
                _ = registration.revoked() => {},
                _ = async { tokio::try_join!(relay, pump(registration.clone(), packets_out)) } => {},
            }
        });
        Ok(BridgeDatagram {
            input,
            output,
            task,
            permit: application_permit,
        })
    }
}
async fn pump(
    registration: Arc<BridgeRegistration>,
    mut outgoing: mpsc::Receiver<Vec<u8>>,
) -> io::Result<()> {
    while let Some(packet) = outgoing.recv().await {
        match registration.send(packet) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
/// Keep this token with a queued response and recheck it at the actual
/// encrypted egress boundary, including after backpressure.
#[derive(Clone)]
pub(crate) struct BridgePermit {
    context: BridgeContext,
    revision: u64,
    registration: Option<Arc<BridgeRegistration>>,
    _dns: Option<Arc<super::private_network::DnsLease>>,
}
impl BridgePermit {
    pub(crate) fn permitted(&self) -> bool {
        self.context.permitted()
            && self
                .context
                .network
                .policy_valid(&self.context.policies, self.revision)
            && self
                .registration
                .as_ref()
                .is_none_or(|registration| registration.permit())
    }
    /// A synchronous client-facing enqueue; bytes already accepted by
    /// TLS/QUIC/OS buffers cannot be retrospectively recalled.
    pub(crate) fn with_delivery<R>(&self, action: impl FnOnce() -> R) -> Option<R> {
        match &self.registration {
            Some(registration) => registration.with_delivery(action),
            None => self.context.network.with_identity(
                &self.context.policies,
                self.revision,
                &self.context.identity,
                None,
                action,
            ),
        }
    }

    pub(crate) async fn revoked(&self) {
        match &self.registration {
            Some(registration) => registration.revoked().await,
            None => {
                tokio::select! {
                    _=self.context.revoked()=>(),
                    _=self.context.network.policy_revoked(&self.context.policies,self.revision)=>(),
                }
            }
        }
    }
}
pub(crate) struct BridgeTcp {
    inner: DuplexStream,
    permit: BridgePermit,
}
impl BridgeTcp {
    pub(crate) fn permit_token(&self) -> BridgePermit {
        self.permit.clone()
    }
}
impl AsyncRead for BridgeTcp {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        this.permit
            .with_delivery(|| Pin::new(&mut this.inner).poll_read(cx, buf))
            .unwrap_or(Poll::Ready(Err(ErrorKind::PermissionDenied.into())))
    }
}
impl AsyncWrite for BridgeTcp {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        this.permit
            .with_delivery(|| Pin::new(&mut this.inner).poll_write(cx, bytes))
            .unwrap_or(Poll::Ready(Err(ErrorKind::PermissionDenied.into())))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        this.permit
            .with_delivery(|| Pin::new(&mut this.inner).poll_flush(cx))
            .unwrap_or(Poll::Ready(Err(ErrorKind::PermissionDenied.into())))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(crate) struct BridgeDatagram {
    input: mpsc::Sender<Vec<u8>>,
    output: mpsc::Receiver<Vec<u8>>,
    task: JoinHandle<()>,
    permit: BridgePermit,
}
impl BridgeDatagram {
    pub(crate) fn send(&self, payload: Vec<u8>) -> bool {
        let limit = if self.permit.registration.is_some() {
            1252
        } else {
            512
        };
        payload.len() <= limit
            && self
                .permit
                .with_delivery(|| self.input.try_send(payload).is_ok())
                .unwrap_or(false)
    }
    pub(crate) fn permitted(&self) -> bool {
        self.permit.permitted()
    }
    pub(crate) fn permit_token(&self) -> BridgePermit {
        self.permit.clone()
    }
    pub(crate) fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        self.permit
            .with_delivery(|| self.output.poll_recv(cx))
            .unwrap_or(Poll::Ready(None))
    }
    pub(crate) async fn recv(&mut self) -> Option<Vec<u8>> {
        std::future::poll_fn(|cx| self.poll_recv(cx)).await
    }
}
impl Drop for BridgeDatagram {
    fn drop(&mut self) {
        self.task.abort();
    }
}

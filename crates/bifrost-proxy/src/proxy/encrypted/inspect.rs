//! Shared, opt-in application layer for authenticated tunnel clients.
//! Dispatch into the regular rule handlers directly, never the admin router.
pub(crate) mod h3_in;
use crate::runtime::ProxyRuntime as AdminState;
use crate::{
    proxy::http,
    server::{self, BoxBody, RulesResolver, TlsConfig, TlsInterceptConfig},
    utils::logging::RequestContext,
};
use bifrost_traffic::SharedPushManager;
use hyper::{body::Incoming, Request, Response};
use shadowsocks::relay::socks5::Address;
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) struct Inspector {
    pub(crate) dns: Arc<crate::DnsResolver>,
    pub(crate) port: u16,
    pub(crate) state: Arc<AdminState>,
    pub(crate) tls: Arc<TlsConfig>,
    pub(crate) push: Option<SharedPushManager>,
    pub(crate) verbose: bool,
}

#[derive(Clone)]
pub(crate) struct Peer {
    inspector: Arc<Inspector>,
    pub(super) client: SocketAddr,
    // Keep routing and TLS decisions on the original inner address.
    pub(super) ingress: Option<tokio::sync::watch::Receiver<Option<SocketAddr>>>,
    account: Option<String>,
    protocol: &'static str,
    rules: Arc<dyn RulesResolver>,
}
pub(crate) fn peer(
    inspector: &Option<Arc<Inspector>>,
    rules: &Arc<dyn RulesResolver>,
    protocol: &'static str,
    name: &str,
    client: SocketAddr,
) -> Option<Peer> {
    Some(Peer {
        inspector: inspector.as_ref()?.clone(),
        client,
        ingress: None,
        protocol,
        account: (!name.is_empty()).then(|| name.into()),
        rules: rules.clone(),
    })
}
impl Peer {
    fn observe<T>(
        &self,
        host: &str,
        source: SocketAddr,
        action: impl FnOnce(&bifrost_traffic::usage::Usage, bifrost_traffic::usage::Identity<'_>) -> T,
    ) -> T {
        let state = &self.inspector.state;
        let view = state.policies.view();
        let account = self.account.as_deref();
        let managed =
            account.and_then(|name| state.policies.devices.device_name(self.protocol, name));
        let device = managed.as_deref().or_else(|| {
            account
                .and_then(|name| {
                    view.document
                        .bindings
                        .iter()
                        .find(|b| b.protocol == self.protocol && b.user == name)
                })
                .map(|b| b.device.as_str())
        });
        let account = account.map(|name| format!("{}/{}", self.protocol, name));
        action(
            &state.usage,
            bifrost_traffic::usage::Identity {
                account: account.as_deref(),
                device,
                host,
                client_ip: &source.ip().to_string(),
            },
        )
    }
    pub(super) fn flow(
        &self,
        host: &str,
        transport: bifrost_traffic::usage::Transport,
    ) -> bifrost_traffic::usage::Meter {
        let ingress = self.ingress.as_ref().and_then(|r| *r.borrow());
        let source = ingress.unwrap_or(self.client);
        self.observe(host, source, |_, identity| {
            self.inspector.state.vpn_flow(
                identity,
                self.protocol,
                self.inspector.port,
                source.port(),
                ingress.map(|_| self.client),
                transport,
            )
        })
    }

    pub(crate) async fn enabled(&self) -> bool {
        let config = self.inspector.state.runtime_config.read().await;
        config.enable_tls_interception
            || !config.intercept_include.is_empty()
            || !config.ip_intercept_include.is_empty()
    }

    pub(crate) async fn select(
        &self,
        target: &Address,
        name: &str,
        tls: bool,
    ) -> io::Result<Option<Http>> {
        let host = name.trim_matches(['[', ']']);
        if host.is_empty()
            || host.eq_ignore_ascii_case(server::ADMIN_VIRTUAL_HOST)
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
        {
            return Ok(None);
        }
        if let Address::DomainNameAddress(domain, _) = target {
            if !domain.eq_ignore_ascii_case(host) {
                return Ok(None);
            }
        }
        let client = self.client.ip().to_string();
        let cfg =
            TlsInterceptConfig::from_runtime(&*self.inspector.state.runtime_config.read().await);
        if http::is_domain_excluded(host, &cfg.intercept_exclude)
            || http::is_ip_excluded(&client, &cfg.ip_intercept_exclude)
            || !(cfg.enable_tls_interception
                || http::is_domain_included(host, &cfg.intercept_include)
                || http::is_ip_included(&client, &cfg.ip_intercept_include))
        {
            return Ok(None);
        }
        let port = target.port();
        let scheme = if tls { "https" } else { "http" };
        let resolve = |name: &str| {
            self.rules.resolve(
                &format!(
                    "{scheme}://{}/",
                    http::format_connection_endpoint(name, port)
                ),
                "CONNECT",
            )
        };
        let rules = resolve(host);
        if let Address::SocketAddress(addr) = target {
            let ip = resolve(&addr.ip().to_string());
            ip.check_route().map_err(io::Error::other)?;
            // An explicit destination decision must not be replaced by the sniffed authority.
            // Account-wide routes also apply to the requested host.
            if (ip.proxy.is_some() && ip.proxy != rules.proxy)
                || ip.host.is_some()
                || ip.ignored.all
                || ip.tls_intercept == Some(false)
            {
                return Ok(None);
            }
        }
        rules.check_route().map_err(io::Error::other)?;
        if rules.ignored.all
            || rules.tls_intercept == Some(false)
            || (tls
                && !http::should_intercept_tls_for_client(
                    host,
                    None,
                    false,
                    Some(&client),
                    &cfg,
                    &self.inspector.tls,
                    &rules,
                ))
        {
            return Ok(None);
        }
        Ok(Some(Http {
            peer: self.clone(),
            host: host.into(),
            port,
            tls,
            prefix: vec![],
        }))
    }
}

pub(crate) struct Http {
    peer: Peer,
    host: String,
    port: u16,
    tls: bool,
    pub(super) prefix: Vec<u8>,
}
struct Registration {
    id: String,
    state: Arc<AdminState>,
    cancel: tokio::sync::oneshot::Receiver<()>,
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.state.connection_registry.unregister(&self.id)
    }
}
impl Http {
    fn register(&self) -> Registration {
        let state = self.peer.inspector.state.clone();
        let id = RequestContext::new().id_string;
        let (tx, cancel) = tokio::sync::oneshot::channel();
        state
            .connection_registry
            .register(bifrost_traffic::ConnectionInfo::new(
                id.clone(),
                self.host.clone(),
                self.port,
                true,
                None,
                tx,
            ));
        Registration { id, state, cancel }
    }
    pub(super) async fn tcp(
        mut self: Box<Self>,
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    ) -> io::Result<()> {
        let prefix = std::mem::take(&mut self.prefix);
        let stream = http::BufferedIo::new(stream, bytes::Bytes::from(prefix).into());
        if self.tls {
            let config = self
                .peer
                .inspector
                .tls
                .resolve_server_config(&self.host, &[b"h2".to_vec(), b"http/1.1".to_vec()])
                .map_err(io::Error::other)?;
            let tls = tokio::time::timeout(
                Duration::from_secs(10),
                tokio_rustls::TlsAcceptor::from(config).accept(stream),
            )
            .await??;
            self.serve(tls).await
        } else {
            self.serve(stream).await
        }
    }

    async fn serve(
        self: Box<Self>,
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    ) -> io::Result<()> {
        let mut registration = self.register();
        let stream = match crate::utils::protocol_meter::ingress_traffic_type(self.peer.protocol) {
            Some(traffic_type) => tokio_util::either::Either::Left(
                crate::utils::protocol_meter::TypeOnlyMeterStream::new(
                    stream,
                    Some(Arc::clone(&self.peer.inspector.state.metrics_collector)),
                    traffic_type,
                    true,
                ),
            ),
            None => tokio_util::either::Either::Right(stream),
        };
        let this: Arc<Self> = self.into();
        let max = this
            .peer
            .inspector
            .state
            .config_manager
            .as_ref()
            .and_then(|cm| cm.try_config())
            .map_or(256 * 1024, |c| c.server.http2_max_header_list_size);
        let service = hyper::service::service_fn(move |req| {
            let http = this.clone();
            async move { http.request(req).await }
        });
        let builder = http::build_tls_intercept_server_builder(max);
        tokio::select! {
            _ = &mut registration.cancel => Ok(()),
            r = builder.serve_connection_with_upgrades(hyper_util::rt::TokioIo::new(stream), service) => {
                r.map_err(|e| io::Error::other(e.to_string()))
            }
        }
    }

    fn allowed<B>(&self, req: &Request<B>) -> bool {
        if req.method() == hyper::Method::CONNECT
            || req
                .uri()
                .path()
                .starts_with("/_bifrost/api/devtools/bridge/")
            || bifrost_core::rule_share::has_rule_share_query(&req.uri().to_string())
        {
            return false;
        }
        let matches = |a: &hyper::http::uri::Authority| {
            a.host()
                .trim_matches(['[', ']'])
                .eq_ignore_ascii_case(&self.host)
                && a.port_u16().is_none_or(|p| p == self.port)
        };
        req.uri().authority().is_none_or(matches)
            && req.headers().get_all(hyper::header::HOST).iter().all(|h| {
                h.to_str()
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .is_some_and(|a| matches(&a))
            })
    }

    fn context(&self) -> RequestContext {
        let ctx = RequestContext::new()
            .with_client_ip(self.peer.client.ip().to_string())
            .with_account_name(self.peer.account.clone())
            .with_port(self.peer.inspector.port);
        self.peer
            .observe(&self.host, self.peer.client, |usage, identity| {
                usage.register(ctx.id_str(), identity)
            });
        ctx
    }
    async fn request(&self, mut req: Request<Incoming>) -> io::Result<Response<BoxBody>> {
        if !self.allowed(&req) {
            return Ok(rejected());
        }
        if let Some(traffic_type) =
            crate::utils::protocol_meter::ingress_traffic_type(self.peer.protocol)
        {
            self.peer
                .inspector
                .state
                .metrics_collector
                .increment_requests_type_only(traffic_type);
        }
        let ctx = self.context();
        let i = &self.peer.inspector;
        let s = &i.state;
        let unsafe_ssl = s.runtime_config.read().await.unsafe_ssl;
        let badge = s
            .config_manager
            .as_ref()
            .and_then(|m| m.try_config())
            .is_some_and(|c| c.traffic.inject_bifrost_badge);
        if self.tls {
            http::handle_intercepted_request_with_protocol(
                req,
                &self.host,
                self.port,
                ctx.id_str(),
                Some(s.clone()),
                self.peer.rules.clone(),
                i.verbose,
                s.get_max_body_buffer_size(),
                s.get_max_body_probe_size(),
                unsafe_ssl,
                ctx.client_ip.clone(),
                None,
                None,
                None,
                ctx.account_name.clone(),
                ctx.port,
                i.push.clone(),
                badge,
            )
            .await
            .map_err(io::Error::other)
        } else {
            let endpoint = http::format_connection_endpoint(&self.host, self.port);
            let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
            *req.uri_mut() = format!("http://{endpoint}{path}")
                .parse()
                .map_err(io::Error::other)?;
            http::handle_http_request(
                req,
                self.peer.rules.clone(),
                i.verbose,
                unsafe_ssl,
                s.get_max_body_buffer_size(),
                s.get_max_body_probe_size(),
                badge,
                &ctx,
                Some(s.clone()),
                i.push.clone(),
                Some(i.dns.clone()),
            )
            .await
            .map_err(io::Error::other)
        }
    }
}
fn rejected() -> Response<BoxBody> {
    Response::builder()
        .status(421)
        .body(server::empty_body())
        .unwrap()
}

#[cfg(test)]
mod tests;

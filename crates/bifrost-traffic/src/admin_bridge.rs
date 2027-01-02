use std::net::SocketAddr;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use hyper::{body::Incoming, Request, Response};

use crate::push::SharedPushManager;

pub type AdminBoxBody = BoxBody<Bytes, hyper::Error>;

/// Thin control-plane HTTP & metadata bridge invoked by `bifrost-proxy` when an
/// admin server (such as `bifrost-admin::AdminState`) is attached.
#[async_trait::async_trait]
pub trait AdminRequestHandler: Send + Sync {
    async fn handle_http(
        &self,
        req: Request<Incoming>,
        push_manager: Option<SharedPushManager>,
        peer_addr: Option<SocketAddr>,
    ) -> Response<AdminBoxBody>;

    async fn handle_https(
        &self,
        req: Request<Incoming>,
        push_manager: Option<SharedPushManager>,
        peer_addr: SocketAddr,
    ) -> Response<AdminBoxBody>;

    async fn handle_sync_login_callback(&self, req: Request<Incoming>) -> Response<AdminBoxBody>;

    async fn handle_trust_probe_proxy_configured(
        &self,
        req: Request<Incoming>,
        peer_addr: SocketAddr,
        push_manager: Option<&SharedPushManager>,
    ) -> Response<AdminBoxBody>;

    fn is_active_trust_probe_target(&self, host: &str, port: u16) -> bool;

    fn remote_http_admin_enabled(&self) -> bool;

    fn badge_rules_json(&self) -> String;
}

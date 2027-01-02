use std::sync::Once;

pub mod dns;
#[cfg(feature = "http3")]
pub mod http3;
pub mod protocol;
mod proxy;
pub mod runtime;
mod server;
pub mod transform;
mod unified;
mod upstream_roots;
pub mod utils;

#[cfg(feature = "http3")]
pub use http3::*;
pub use transform::{decompress_body, get_content_encoding};

pub use bifrost_core::{AccessControlConfig, AccessDecision, AccessMode, ClientAccessControl};
pub use dns::DnsResolver;
pub use protocol::{
    ContentType, DetectionResult, Priority, ProtocolHandler, ProtocolRegistry, ProxyContext,
    TransportProtocol,
};
pub use proxy::*;
pub use runtime::{ProxyRuntime, SharedProxyRuntime};
pub use server::*;
pub use transform::{
    apply_req_rules, collect_all_cookies_from_headers, format_cookie_header,
    merge_cookie_header_values, parse_cookie_string,
};
pub use transform::{apply_res_rules, format_set_cookie, parse_set_cookie, SetCookieOptions};
pub use unified::*;
pub use utils::logging::*;
pub use utils::process_info::{
    format_client_info, resolve_client_process, resolve_client_process_async,
    resolve_client_process_async_for_connection,
    resolve_client_process_async_for_connection_with_retry,
    resolve_client_process_async_with_retry, resolve_client_process_cached,
    resolve_client_process_cached_for_connection, resolve_client_process_for_connection,
    resolve_client_process_for_connection_with_retry, ClientProcess, ProcessResolver,
    PROCESS_RESOLVER,
};

static CRYPTO_PROVIDER_INIT: Once = Once::new();

pub(crate) fn ensure_crypto_provider() {
    CRYPTO_PROVIDER_INIT.call_once(bifrost_tls::init_crypto_provider);
}
pub mod vpn_egress;

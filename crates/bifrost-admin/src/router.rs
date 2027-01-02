use std::net::SocketAddr;

use hyper::{
    body::Incoming,
    header::{HeaderMap, HeaderValue},
    Method, Request, Response, StatusCode,
};
use serde::Serialize;
use tracing::debug;

use crate::cors::apply_cors_headers;
use crate::handlers::{
    app_icon::handle_app_icon,
    audit::handle_audit,
    auth::{extract_admin_session_cookie, extract_bearer_token, handle_auth},
    bifrost_file::handle_bifrost_file,
    breakpoint::handle_breakpoint,
    capture::handle_capture,
    cert::{handle_cert, handle_cert_public, handle_proxy_public},
    config::handle_config,
    cors_preflight,
    devtools::handle_devtools,
    diagnostics::handle_diagnostics,
    env::handle_env,
    error_response, frames,
    group::handle_group,
    group_rules::handle_group_rules,
    im_gateway::handle_im_gateway,
    json_response, method_not_allowed,
    metrics::handle_metrics,
    mobile_devices::{handle_mobile_devices, handle_mobile_public},
    notification::handle_notification,
    ports::handle_ports,
    power::handle_power,
    proxy::handle_proxy,
    remote_invoke::handle_remote_invoke,
    replay::handle_replay,
    room::handle_room,
    rule_share_confirm::{handle_rule_share_confirm_api, handle_rule_share_confirm_page},
    rules::{handle_rules, share_env_exit_page},
    scripts::handle_scripts_request,
    search::handle_search,
    swagger,
    sync::{handle_sync, handle_sync_public},
    syntax::handle_syntax,
    system::handle_system,
    traffic::handle_traffic,
    trust_probe::{handle_trust_probe_api, handle_trust_probe_public},
    user::handle_user,
    values::handle_values,
    websocket::handle_websocket_upgrade,
    whitelist::handle_whitelist_request,
    worker_jobs::handle_worker_jobs,
    workers::handle_workers,
    BoxBody,
};
use crate::push::SharedPushManager;
use crate::state::SharedAdminState;
use crate::static_files::serve_static_file;
use crate::{is_remote_access_enabled, validate_admin_jwt, ADMIN_PATH_PREFIX};

const CSRF_HEADER_NAME: &str = "x-bifrost-csrf";

fn restricted_local_cors(path: &str) -> bool {
    path == "/api/vpn-client" || restricted_device_policy_path(path)
}

fn restricted_device_policy_path(path: &str) -> bool {
    matches!(
        path,
        "/api/policy/devices" | "/api/policy/private-network" | "/api/policy/private-services"
    )
}

fn should_apply_cors(admin_path: &str) -> bool {
    admin_path != "/share-env/exit" && !restricted_local_cors(admin_path)
}

fn apply_local_devices_cors<B>(
    resp: &mut Response<BoxBody>,
    req: &Request<B>,
    origin: Option<&str>,
    peer_addr: Option<SocketAddr>,
) {
    if !is_local_admin(req, peer_addr) {
        return;
    }
    let Some(origin) = origin else {
        return;
    };
    let Some(host) = req.headers().get("host").and_then(|v| v.to_str().ok()) else {
        return;
    };
    if !crate::policy::devices::is_allowed_origin_for_local_request(origin, host) {
        return;
    }
    if let Ok(value) = HeaderValue::from_str(origin) {
        let headers = resp.headers_mut();
        headers.insert("Access-Control-Allow-Origin", value);
        headers.insert("Vary", HeaderValue::from_static("Origin"));
    }
}

fn apply_share_env_exit_cors(resp: &mut Response<BoxBody>, origin: Option<&str>) {
    let headers = resp.headers_mut();
    headers.insert(
        "Access-Control-Allow-Origin",
        origin
            .and_then(|origin| HeaderValue::from_str(origin).ok())
            .unwrap_or_else(|| HeaderValue::from_static("*")),
    );
    headers.insert("Vary", HeaderValue::from_static("Origin"));
    headers.insert(
        "Access-Control-Allow-Methods",
        HeaderValue::from_static("POST, OPTIONS"),
    );
    headers.insert(
        "Access-Control-Allow-Headers",
        HeaderValue::from_static("Content-Type"),
    );
}

fn apply_admin_page_frame_protection(resp: &mut Response<BoxBody>) {
    let is_html = resp
        .headers()
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false);
    if !is_html {
        return;
    }

    let headers = resp.headers_mut();
    headers
        .entry("X-Frame-Options")
        .or_insert_with(|| HeaderValue::from_static("DENY"));

    let existing_csp = headers
        .get("Content-Security-Policy")
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    match existing_csp.as_deref() {
        Some(existing) if existing.to_ascii_lowercase().contains("frame-ancestors") => {}
        Some(existing) => {
            if let Ok(value) =
                HeaderValue::from_str(&format!("{}; frame-ancestors 'none'", existing.trim()))
            {
                headers.insert("Content-Security-Policy", value);
            }
        }
        None => {
            headers.insert(
                "Content-Security-Policy",
                HeaderValue::from_static("frame-ancestors 'none'"),
            );
        }
    }
}

// This marker can only be assigned by the dedicated TLS transport. Never
// infer the transport or the remote login policy from HTTP headers.
#[derive(Clone, Copy)]
struct AdminHttps;

pub(crate) fn is_local_admin<T>(req: &Request<T>, peer: Option<SocketAddr>) -> bool {
    peer.is_some_and(|p| p.ip().is_loopback()) && req.extensions().get::<AdminHttps>().is_none()
}

// Stronger than the normal LAN/CLI policy. Never infer local trust from
// Origin or a bearer alone, or accept requests proxied by a web app.
fn console_access<T>(req: &Request<T>, peer: Option<SocketAddr>, csrf: &str) -> bool {
    let headers = req.headers();
    let Some(host) = header_value(headers, "host") else {
        return false;
    };
    is_local_admin(req, peer)
        && crate::cors::is_allowed_host(&host)
        && !headers.keys().any(|h| {
            h == "forwarded"
                || h.as_str().starts_with("x-forwarded-")
                || h.as_str().starts_with("x-bifrost-plugin")
                || h == "x-bifrost-mailbox-capability"
                || h == "x-bifrost-app-session"
                || h == "x-bifrost-remote-forward"
                || h == bifrost_command::operation::DELEGATED_HEADER
        })
        && header_value(headers, "sec-fetch-site").is_none_or(|s| s == "same-origin")
        && header_value(headers, "origin").is_none_or(|s| s == format!("http://{host}"))
        && (req.method() == Method::GET
            || (req.method() == Method::POST
                && !csrf.is_empty()
                && header_value(headers, CSRF_HEADER_NAME).as_deref() == Some(csrf)
                && header_value(headers, "content-type")
                    .is_some_and(|v| v.split(';').next() == Some("application/json"))))
}

// Delegation headers can only narrow access. A scoped credential must never
// silently fall back to loopback administrator privileges on a different API.
fn valid_transport<T>(req: &Request<T>, path: &str) -> bool {
    use bifrost_command::operation::DELEGATED_HEADER;
    let h = req.headers();
    let mailbox = path == "/api/im-gateway/manager/mailbox"
        || path.starts_with("/api/im-gateway/manager/mailbox/");
    let plugin = path == "/api/plugins";
    let app = path == "/api/plugins/app";
    let key = "x-bifrost-mailbox-capability";
    if [
        key,
        DELEGATED_HEADER,
        "x-bifrost-plugin",
        "x-bifrost-app-session",
    ]
    .iter()
    .any(|name| h.get_all(*name).iter().count() > 1)
        || h.contains_key(key) && !mailbox
        || h.contains_key("x-bifrost-plugin") && !(plugin || app)
        || h.contains_key("x-bifrost-app-session") && !app
        || h.contains_key("x-bifrost-remote-forward")
            && (mailbox
                || plugin
                || app
                || path == "/api/security/csrf"
                || path == "/api/im-gateway/manager/security")
    {
        return false;
    }
    match h.get(DELEGATED_HEADER).map(|v| v.as_bytes()) {
        None => true,
        Some(b"mailbox") => mailbox && h.contains_key(key),
        Some(b"agent" | b"member") => plugin && h.contains_key("x-bifrost-plugin"),
        _ => false,
    }
}

pub struct AdminRouter;

impl AdminRouter {
    pub async fn handle_https(
        mut req: Request<Incoming>,
        state: SharedAdminState,
        push_manager: Option<SharedPushManager>,
        peer: SocketAddr,
    ) -> Response<BoxBody> {
        req.extensions_mut().insert(AdminHttps);
        Self::handle(req, state, push_manager, Some(peer)).await
    }

    pub async fn handle(
        req: Request<Incoming>,
        state: SharedAdminState,
        push_manager: Option<SharedPushManager>,
        peer_addr: Option<SocketAddr>,
    ) -> Response<BoxBody> {
        let path = req.uri().path().to_string();

        let admin_path = match path.strip_prefix(ADMIN_PATH_PREFIX) {
            Some(p) => p.to_string(),
            None => return error_response(StatusCode::NOT_FOUND, "Not Found"),
        };

        // A TLS-only session must never make the main HTTP port a remote
        // admin endpoint. Preserve the existing public bootstrap and bridge.
        if !is_local_admin(&req, peer_addr) {
            let mode = state.auth_db.as_ref().map(|db| db.remote_access_mode());
            let https_only = mode == Some(crate::admin_auth_db::RemoteAccessMode::HttpsOnly);
            if req.extensions().get::<AdminHttps>().is_some() {
                if !https_only || !crate::has_admin_password(&state) {
                    return error_response(StatusCode::FORBIDDEN, "Admin HTTPS access denied");
                }
            } else if https_only
                && !admin_path.starts_with("/public/")
                && admin_path != "/tp"
                && !Self::is_internal_devtools_bridge_path(&admin_path)
            {
                return error_response(StatusCode::FORBIDDEN, "Remote admin requires HTTPS");
            }
        }

        let origin = req
            .headers()
            .get("Origin")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        if req.method() == Method::OPTIONS {
            let mut resp = cors_preflight();
            if admin_path == "/api/rules/share-env/exit" {
                apply_share_env_exit_cors(&mut resp, origin.as_deref());
            } else if restricted_local_cors(&admin_path) {
                apply_local_devices_cors(&mut resp, &req, origin.as_deref(), peer_addr);
            } else if should_apply_cors(&admin_path) {
                apply_cors_headers(&mut resp, origin.as_deref());
            }
            return resp;
        }

        let devices_cors_allowed = restricted_local_cors(&admin_path)
            && is_local_admin(&req, peer_addr)
            && origin.as_deref().is_some_and(|origin_val| {
                req.headers()
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|host| {
                        crate::policy::devices::is_allowed_origin_for_local_request(
                            origin_val, host,
                        )
                    })
            });

        let mut resp = if admin_path == "/swagger" {
            swagger::serve_swagger_ui()
        } else if admin_path.starts_with("/public/cert") {
            handle_cert_public(req, state, &admin_path).await
        } else if admin_path.starts_with("/public/mobile") {
            handle_mobile_public(req, state, &admin_path).await
        } else if admin_path.starts_with("/public/proxy") {
            handle_proxy_public(req, state, &admin_path).await
        } else if admin_path.starts_with("/public/trust-probe") || admin_path == "/tp" {
            handle_trust_probe_public(req, state, push_manager.clone(), &admin_path).await
        } else if admin_path.starts_with("/public/sync-login") {
            handle_sync_public(req, state, &admin_path).await
        } else if admin_path == "/share-env/exit" {
            if req.method() == Method::GET {
                if let Some(resp) =
                    Self::check_api_auth(&req, &state, "/api/rules/share-env/exit", peer_addr)
                {
                    resp
                } else {
                    share_env_exit_page(state)
                }
            } else {
                method_not_allowed()
            }
        } else if admin_path.starts_with("/share/rule") {
            handle_rule_share_confirm_page(req, state).await
        } else if admin_path.starts_with("/api/") {
            Self::handle_api(req, state, push_manager, &admin_path, peer_addr).await
        } else {
            serve_static_file(&admin_path, req.headers())
        };

        if admin_path == "/api/rules/share-env/exit" {
            apply_share_env_exit_cors(&mut resp, origin.as_deref());
        } else if devices_cors_allowed {
            if let Some(origin_val) = origin.as_deref() {
                if let Ok(value) = HeaderValue::from_str(origin_val) {
                    let headers = resp.headers_mut();
                    headers.insert("Access-Control-Allow-Origin", value);
                    headers.insert("Vary", HeaderValue::from_static("Origin"));
                }
            }
        } else if should_apply_cors(&admin_path) {
            apply_cors_headers(&mut resp, origin.as_deref());
        }
        apply_admin_page_frame_protection(&mut resp);
        resp
    }

    async fn handle_api(
        req: Request<Incoming>,
        state: SharedAdminState,
        push_manager: Option<SharedPushManager>,
        path: &str,
        peer_addr: Option<SocketAddr>,
    ) -> Response<BoxBody> {
        if let Some(resp) = Self::check_api_auth(&req, &state, path, peer_addr) {
            return resp;
        }

        if let Some(resp) = Self::check_browser_write_guard(&req, &state, path) {
            return resp;
        }

        if !valid_transport(&req, path) {
            tracing::warn!("scoped Admin request denied");
            return error_response(StatusCode::FORBIDDEN, "Invalid scoped transport");
        }
        if !bifrost_core::heavy_tasks_allowed() && is_heavy_admin_request(path) {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "This operation is paused while Bifrost is under resource pressure",
            );
        }

        if path == "/api/security/csrf" {
            return match req.method() {
                &Method::GET => json_response(&CsrfResponse {
                    csrf_token: state.csrf_token(),
                    header_name: "X-Bifrost-CSRF",
                }),
                _ => method_not_allowed(),
            };
        }

        if path == "/api/vpn-client" {
            return crate::vpn_client::handle(req, peer_addr).await;
        }

        if matches!(path, "/api/plugins" | "/api/plugins/app") {
            return Box::pin(crate::plugins::handle(
                req,
                push_manager,
                state.csrf_token(),
                peer_addr,
            ))
            .await;
        }
        if path == "/api/docs" {
            return swagger::serve_swagger_ui();
        }

        if path == "/api/openapi.json" {
            return swagger::serve_openapi_spec();
        }

        if path == "/api/rules/share-confirm" {
            return handle_rule_share_confirm_api(req, state, push_manager).await;
        }

        if path.starts_with("/api/auth") {
            return handle_auth(req, state, path, peer_addr).await;
        }

        if path.starts_with("/api/admin/audit") {
            return handle_audit(req, path).await;
        }

        if path.starts_with("/api/breakpoint") {
            handle_breakpoint(req, state, push_manager.clone(), path).await
        } else if path.starts_with("/api/capture") {
            handle_capture(req, state, push_manager.clone(), path).await
        } else if restricted_device_policy_path(path) {
            let allowed = if is_local_admin(&req, peer_addr) {
                crate::policy::devices::local_request(&req)
            } else {
                is_remote_access_enabled(&state) && crate::policy::devices::remote_request(&req)
            };
            if !allowed {
                return error_response(StatusCode::FORBIDDEN, "Forbidden device account request");
            }
            if path == "/api/policy/private-services" {
                crate::policy::devices::handle_private_services(req, state.policies.clone()).await
            } else if path == "/api/policy/private-network" {
                crate::policy::devices::handle_private_network_policy(req, state.policies.clone())
                    .await
            } else {
                crate::policy::devices::handle(req, state.policies.clone()).await
            }
        } else if path == "/api/policy" || path.starts_with("/api/policy/") {
            crate::policy::handle(req, state, path).await
        } else if path.starts_with("/api/rules") {
            handle_rules(req, state, push_manager.clone(), path).await
        } else if path.starts_with("/api/devtools") {
            handle_devtools(req, state, path).await
        } else if path.starts_with("/api/traffic") {
            handle_traffic(req, state, push_manager.clone(), path).await
        } else if path.starts_with("/api/metrics") {
            handle_metrics(req, state, path).await
        } else if path.starts_with("/api/diagnostics") {
            handle_diagnostics(req, state, path).await
        } else if path.starts_with("/api/worker-jobs") {
            handle_worker_jobs(req, path).await
        } else if path.starts_with("/api/workers") {
            handle_workers(req, path).await
        } else if path.starts_with("/api/mobile-devices") {
            handle_mobile_devices(req, state, path, peer_addr).await
        } else if path.starts_with("/api/trust-probe") {
            handle_trust_probe_api(req, state, push_manager.clone(), path).await
        } else if path.starts_with("/api/ports") {
            handle_ports(req, state, path).await
        } else if path.starts_with("/api/power") {
            handle_power(req, state, path).await
        } else if path.starts_with("/api/system") {
            handle_system(req, state, path).await
        } else if path.starts_with("/api/values") {
            let path_suffix = path.strip_prefix("/api/values").unwrap_or("");
            handle_values(req, state, path_suffix).await
        } else if path.starts_with("/api/whitelist") {
            if let Some(access_control) = &state.access_control {
                handle_whitelist_request(
                    req,
                    access_control.clone(),
                    state.config_manager.clone(),
                    push_manager.clone(),
                    path,
                )
                .await
            } else {
                error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Access control not configured",
                )
            }
        } else if path.starts_with("/api/cert") {
            handle_cert(req, state, path, peer_addr).await
        } else if path.starts_with("/api/proxy") {
            handle_proxy(req, state, path).await
        } else if path.starts_with("/api/config") {
            handle_config(req, state, push_manager, path).await
        } else if path.starts_with("/api/websocket/connections") {
            frames::list_websocket_connections(state).await
        } else if path.starts_with("/api/push") {
            if let Some(pm) = push_manager {
                handle_websocket_upgrade(req, pm).await
            } else {
                error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Push manager not configured",
                )
            }
        } else if path.starts_with("/api/app-icon/") {
            debug!(path = %path, "Routing to app_icon handler");
            handle_app_icon(req, state, path).await
        } else if path.starts_with("/api/search") {
            handle_search(req, state, path).await
        } else if path.starts_with("/api/sync") {
            handle_sync(req, state, path).await
        } else if path.starts_with("/api/group-rules") {
            handle_group_rules(req, state, path).await
        } else if path.starts_with("/api/group") {
            handle_group(req, state, path).await
        } else if path.starts_with("/api/env") {
            handle_env(req, state, path).await
        } else if path.starts_with("/api/room") {
            handle_room(req, state, path).await
        } else if path.starts_with("/api/user") {
            handle_user(req, state, path).await
        } else if path.starts_with("/api/scripts") {
            if let Some(script_manager) = &state.script_manager {
                handle_scripts_request(
                    req,
                    script_manager.clone(),
                    state.config_manager.clone(),
                    path,
                )
                .await
            } else {
                error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Script manager not configured",
                )
            }
        } else if path.starts_with("/api/replay") {
            handle_replay(req, state, push_manager, path).await
        } else if path.starts_with("/api/notifications") {
            handle_notification(req, state, path).await
        } else if path.starts_with("/api/syntax") {
            handle_syntax(req, state, path).await
        } else if path.starts_with("/api/bifrost-file") {
            let path_suffix = path.strip_prefix("/api/bifrost-file").unwrap_or("");
            handle_bifrost_file(req, path_suffix, state.clone()).await
        } else if path.starts_with("/api/im-gateway") {
            if path == "/api/im-gateway/manager/security"
                && !console_access(&req, peer_addr, state.csrf_token())
            {
                return error_response(StatusCode::FORBIDDEN, "Local Manager console required");
            }
            if path == "/api/im-gateway/manager/security" {
                if let Some(service) = state.im_gateway_service() {
                    crate::worker_runtime::im_broker::attach(&service);
                }
            }
            let mut req = req;
            if path.starts_with("/api/im-gateway/manager/mailbox")
                && !req.headers().contains_key("x-bifrost-mailbox-capability")
                && extract_bearer_token(&req)
                    .is_some_and(|t| validate_admin_jwt(&state, &t).is_ok())
            {
                req.extensions_mut()
                    .insert(crate::im_gateway::mail_authority::Principal::Admin);
            }
            handle_im_gateway(req, state.im_gateway_service(), path).await
        } else if path.starts_with("/api/remote-invoke") {
            handle_remote_invoke(req, state.remote_invoke_worker(), path).await
        } else {
            error_response(StatusCode::NOT_FOUND, "API endpoint not found")
        }
    }

    const AUTH_PUBLIC_PATHS: &[&str] = &[
        "/api/auth/status",
        "/api/auth/login",
        "/api/auth/logout",
        "/api/security/csrf",
    ];

    fn is_auth_public_path(path: &str) -> bool {
        Self::AUTH_PUBLIC_PATHS.contains(&path)
    }

    fn is_internal_devtools_bridge_path(path: &str) -> bool {
        path.starts_with("/api/devtools/bridge/")
    }

    fn check_api_auth<T>(
        req: &Request<T>,
        state: &SharedAdminState,
        path: &str,
        peer_addr: Option<SocketAddr>,
    ) -> Option<Response<BoxBody>> {
        let is_loopback = is_local_admin(req, peer_addr);
        let loopback_host_ok = is_loopback
            && req
                .headers()
                .get(hyper::header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(crate::cors::is_allowed_host)
                .unwrap_or(false);

        // The injected DevTools page bridge is intentionally cross-origin and
        // reaches the admin router through the bifrost.local virtual host with
        // peer_addr=None. It authenticates with a page-specific bridge token in
        // the bridge protocol itself, so router-level bearer auth would break
        // the intended internal channel while not adding useful protection.
        if Self::is_internal_devtools_bridge_path(path) {
            return None;
        }

        if !is_remote_access_enabled(state) {
            if loopback_host_ok || Self::is_auth_public_path(path) {
                return None;
            }
            return Some(error_response(
                StatusCode::UNAUTHORIZED,
                "Admin API requires local loopback access or remote authentication",
            ));
        }

        if Self::is_auth_public_path(path) {
            return None;
        }

        if loopback_host_ok {
            // Anti-DNS-rebinding: a loopback peer is necessary but not
            // sufficient. A browser tricked by DNS rebinding connects to
            // 127.0.0.1 (peer looks loopback) yet sends the attacker's domain
            // in the `Host` header. Only grant the loopback bypass when the
            // `Host` header is a recognized local name, which the legitimate
            // desktop UI always sends. Requests without a Host header (or with
            // a foreign Host) fall through to bearer-token validation.
            return None;
        }

        let tokens = [extract_bearer_token(req), extract_admin_session_cookie(req)];
        if tokens.iter().all(Option::is_none) {
            return Some(error_response(
                StatusCode::UNAUTHORIZED,
                "Missing bearer token",
            ));
        }

        let mut last_error = None;
        for token in tokens.into_iter().flatten() {
            match validate_admin_jwt(state, &token) {
                Ok(_) => return None,
                Err(error) => last_error = Some(error),
            }
        }
        Some(error_response(
            StatusCode::UNAUTHORIZED,
            &format!(
                "Unauthorized: {}",
                last_error.expect("at least one credential was validated")
            ),
        ))
    }

    fn check_browser_write_guard<T>(
        req: &Request<T>,
        state: &SharedAdminState,
        path: &str,
    ) -> Option<Response<BoxBody>> {
        if is_safe_method(req.method()) {
            return None;
        }

        if path == "/api/rules/share-env/exit" || Self::is_internal_devtools_bridge_path(path) {
            return None;
        }

        let headers = req.headers();
        let has_browser_context = header_value(headers, "origin").is_some()
            || header_value(headers, "referer").is_some()
            || header_value(headers, "sec-fetch-site").is_some()
            || header_value(headers, "sec-fetch-mode").is_some()
            || header_value(headers, "sec-fetch-dest").is_some();
        if !has_browser_context {
            return None;
        }

        if matches!(
            header_value(headers, "sec-fetch-site").as_deref(),
            Some("cross-site")
        ) && !header_value(headers, "origin")
            .as_deref()
            .map(|origin| {
                crate::cors::is_allowed_admin_origin_for_host(
                    origin,
                    &header_value(headers, "host").unwrap_or_default(),
                )
            })
            .unwrap_or(false)
        {
            return Some(error_response(
                StatusCode::FORBIDDEN,
                "Cross-site admin write request rejected",
            ));
        }

        if let Some(origin) = header_value(headers, "origin") {
            let host = header_value(headers, "host").unwrap_or_default();
            if !crate::cors::is_allowed_admin_origin_for_host(&origin, &host) {
                return Some(error_response(
                    StatusCode::FORBIDDEN,
                    "Cross-origin admin write request rejected",
                ));
            }
        }

        let csrf_header = header_value(headers, CSRF_HEADER_NAME);
        if csrf_header.as_deref() != Some(state.csrf_token()) {
            return Some(error_response(
                StatusCode::FORBIDDEN,
                "Missing or invalid admin CSRF token",
            ));
        }

        None
    }
}

fn is_heavy_admin_request(path: &str) -> bool {
    // Replay is intentionally absent here. A single Replay send is an
    // interactive data-plane request, and its executor already has a bounded
    // concurrency semaphore. Blanket-blocking `/api/replay*` also makes the
    // bounded collections/history UI unusable during transient pressure.
    matches!(
        path,
        "/api/traffic" | "/api/traffic/query" | "/api/traffic/statistics" | "/api/traffic/batch"
    ) || path.starts_with("/api/search")
        || path.starts_with("/api/app-icon/")
}

#[derive(Serialize)]
struct CsrfResponse<'a> {
    csrf_token: &'a str,
    header_name: &'static str,
}

fn is_safe_method(method: &Method) -> bool {
    matches!(method, &Method::GET | &Method::HEAD | &Method::OPTIONS)
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}
#[cfg(test)]
mod tests;

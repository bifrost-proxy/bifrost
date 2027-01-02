//! HTTP adapters for VPN listener control (core lives in `bifrost-vpn-control`).
pub mod health;
pub(crate) mod quic;
pub mod quic_metrics;
pub(crate) mod tunnel;

use crate::{
    handlers::{error_response, json_response, method_not_allowed, BoxBody},
    state::SharedAdminState,
};
use bifrost_storage::VpnPorts;
use bifrost_vpn_control::{deserialize_complete_vpn_ports, env_override_for, MANAGED_PROTOCOLS};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use tokio::sync::oneshot;

pub use bifrost_vpn_control::{Control, ControlRequest, ControlState, Listeners, Listening};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    #[serde(deserialize_with = "deserialize_complete_vpn_ports")]
    expected: VpnPorts,
    #[serde(deserialize_with = "deserialize_complete_vpn_ports")]
    ports: VpnPorts,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SingleListenerUpdate {
    protocol: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    port: Option<u16>,
}

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    let body = match *req.method() {
        Method::GET => None,
        Method::PUT => match Limited::new(req.into_body(), 4096).collect().await {
            Ok(body) => Some(body.to_bytes()),
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid port update"),
        },
        _ => return method_not_allowed(),
    };
    settings(state, body.as_deref()).await
}

pub(crate) async fn handle_manage(
    req: Request<Incoming>,
    state: SharedAdminState,
) -> Response<BoxBody> {
    let body = match *req.method() {
        Method::GET => None,
        Method::PUT => match Limited::new(req.into_body(), 4096).collect().await {
            Ok(body) => Some(body.to_bytes()),
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid listener update"),
        },
        _ => return method_not_allowed(),
    };
    manage_listeners(state, body.as_deref()).await
}

async fn build_managed_snapshot(state: &SharedAdminState) -> serde_json::Value {
    let config = match &state.config_manager {
        Some(cm) => cm.config().await.vpn.unwrap_or_default(),
        None => Default::default(),
    };
    let control = state.vpn.get();
    let live_enabled = control
        .map(Control::current_enabled)
        .unwrap_or(config.enabled);
    let live_sockets = state.vpn_listeners.addresses();
    let listeners: Vec<serde_json::Value> = MANAGED_PROTOCOLS
        .iter()
        .map(|&protocol| {
            let live = live_sockets.get(protocol).copied();
            let port = live
                .map(|addr| addr.port())
                .or_else(|| config.ports.get(protocol))
                .unwrap_or_default();
            serde_json::json!({
                "protocol": protocol,
                "port": port,
                "enabled": live_enabled.is_enabled(protocol) || live.is_some(),
                "listening": live.is_some(),
                "address": live.map(|addr| addr.ip().to_string()),
                "env_override": env_override_for(protocol),
            })
        })
        .collect();
    serde_json::json!({
        "manageable": control.is_some(),
        "bind": config.bind.to_string(),
        "main_port": state.port(),
        "main_port_editable": state.port_rebind_manager.is_some(),
        "listeners": listeners,
    })
}

async fn manage_listeners(state: SharedAdminState, body: Option<&[u8]>) -> Response<BoxBody> {
    if let Some(body) = body {
        let Some(control) = state.vpn.get() else {
            return error_response(
                StatusCode::CONFLICT,
                "Protocol listener management is unavailable in this runtime",
            );
        };
        let Ok(update) = serde_json::from_slice::<SingleListenerUpdate>(body) else {
            return error_response(StatusCode::BAD_REQUEST, "Invalid listener update");
        };
        let protocol = update.protocol.trim().to_ascii_lowercase();
        if !MANAGED_PROTOCOLS.contains(&protocol.as_str())
            || (update.enabled.is_none() && update.port.is_none())
            || update.port == Some(0)
        {
            return error_response(StatusCode::BAD_REQUEST, "Invalid protocol or port");
        }
        let (reply, rx) = oneshot::channel();
        if control
            .tx
            .try_send(ControlRequest::UpdateSingle {
                protocol,
                enabled: update.enabled,
                port: update.port,
                reply,
            })
            .is_err()
        {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "Listener is busy");
        }
        match rx.await {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return error_response(StatusCode::CONFLICT, &message),
            Err(_) => {
                return error_response(
                    StatusCode::CONFLICT,
                    "Protocol listener controller stopped",
                );
            }
        }
    }
    json_response(&build_managed_snapshot(&state).await)
}

async fn settings(state: SharedAdminState, body: Option<&[u8]>) -> Response<BoxBody> {
    let unavailable = || {
        error_response(
            StatusCode::CONFLICT,
            "Start with --vpn or --https to manage ports",
        )
    };
    let Some(cm) = &state.config_manager else {
        return unavailable();
    };
    let control = state.vpn.get();
    let active_mode = control.and_then(Control::current_mode);
    if let Some(body) = body {
        let (Some(control), Some(_)) = (control, active_mode) else {
            return unavailable();
        };
        let Ok(Update { expected, ports }) = serde_json::from_slice(body) else {
            return error_response(StatusCode::BAD_REQUEST, "Invalid port settings");
        };
        let (reply, rx) = oneshot::channel();
        if control
            .tx
            .try_send(ControlRequest::RebindAll {
                expected,
                ports,
                reply,
            })
            .is_err()
        {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "Listener is busy");
        }
        match rx.await {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return error_response(StatusCode::CONFLICT, &message),
            Err(_) => return unavailable(),
        }
    }
    let ports = cm.config().await.vpn.unwrap_or_default().ports;
    json_response(&serde_json::json!({"mode":active_mode,"ports":ports}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AdminState;
    use bifrost_storage::VpnEnabled;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn vpn_settings_reject_invalid_requests_and_wait_for_rebind() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AdminState::new(19876);
        assert_eq!(
            settings(Arc::new(AdminState::new(19876)), None)
                .await
                .status(),
            409
        );
        state.config_manager = Some(Arc::new(
            bifrost_storage::ConfigManager::new(tmp.path().into()).unwrap(),
        ));
        let state = Arc::new(state);
        assert_eq!(settings(state.clone(), Some(b"{}")).await.status(), 409);
        assert_eq!(manage_listeners(state.clone(), None).await.status(), 200);
        assert_eq!(
            manage_listeners(
                state.clone(),
                Some(br#"{"protocol":"tuic","enabled":true}"#)
            )
            .await
            .status(),
            409
        );
        let (tx, mut rx) = mpsc::channel(1);
        let (control, _control_state) = Control::new(VpnEnabled::all(), tx);
        assert!(state.vpn.set(control).is_ok());
        let doc = serde_json::to_vec(
            &serde_json::json!({"expected":VpnPorts::default(),"ports":VpnPorts::default()}),
        )
        .unwrap();
        for bad in [b"{}".as_slice(), br#"{"expected":{},"ports":{}}"#] {
            assert_eq!(settings(state.clone(), Some(bad)).await.status(), 400)
        }
        assert_eq!(settings(state.clone(), None).await.status(), 200);
        for status in [200, 409, 503] {
            let action = async {
                let req = rx.recv().await.unwrap();
                let ControlRequest::RebindAll { reply, .. } = req else {
                    panic!("expected RebindAll");
                };
                match status {
                    200 => reply.send(Ok(())).unwrap(),
                    409 => reply.send(Err("busy".into())).unwrap(),
                    _ => drop(reply),
                }
            };
            let (resp, ()) = tokio::join!(settings(state.clone(), Some(&doc)), action);
            assert_eq!(resp.status(), if status == 503 { 409 } else { status });
        }
        for bad in [
            b"{}".as_slice(),
            br#"{"protocol":"unknown","enabled":true}"#,
            br#"{"protocol":"tuic"}"#,
            br#"{"protocol":"tuic","port":0}"#,
        ] {
            assert_eq!(
                manage_listeners(state.clone(), Some(bad)).await.status(),
                400
            );
        }
        let single = br#"{"protocol":"tuic","enabled":true,"port":18446}"#;
        for status in [200, 409, 503] {
            let action = async {
                let req = rx.recv().await.unwrap();
                let ControlRequest::UpdateSingle { reply, .. } = req else {
                    panic!("expected UpdateSingle");
                };
                match status {
                    200 => reply.send(Ok(())).unwrap(),
                    409 => reply.send(Err("occupied".into())).unwrap(),
                    _ => drop(reply),
                }
            };
            let (resp, ()) = tokio::join!(manage_listeners(state.clone(), Some(single)), action);
            assert_eq!(resp.status(), if status == 503 { 409 } else { status });
        }
        drop(rx);
        assert_eq!(settings(state.clone(), Some(&doc)).await.status(), 503);
        assert_eq!(manage_listeners(state, Some(single)).await.status(), 503);
    }
}

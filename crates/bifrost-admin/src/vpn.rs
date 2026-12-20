//! The listener owner serializes rebinds with config writes. Never expose credentials.
pub(crate) mod quic;
use crate::{
    handlers::{error_response, json_response, method_not_allowed, BoxBody},
    state::SharedAdminState,
};
use bifrost_storage::{ListenerMode, VpnPorts};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use tokio::sync::{mpsc, oneshot};

use std::{collections::BTreeMap, net::SocketAddr};

/// Only sockets owned by running tasks. Staged port changes are not visible.
#[derive(Default)]
pub struct Listeners(parking_lot::RwLock<BTreeMap<&'static str, SocketAddr>>);

#[must_use]
pub struct Listening<'a>(&'a Listeners, &'static str, SocketAddr);

impl Listeners {
    pub fn register(&self, protocol: &'static str, addr: SocketAddr) -> Listening<'_> {
        self.0.write().insert(protocol, addr);
        Listening(self, protocol, addr)
    }

    pub(crate) fn snapshot(&self) -> serde_json::Value {
        serde_json::Value::Array(self.0.read().iter().map(|(protocol,addr)| {
            serde_json::json!({"protocol":protocol,"address":addr.ip(),"port":addr.port()})
        }).collect())
    }
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        let Self(listeners, protocol, addr) = self;
        let mut sockets = listeners.0.write();
        if sockets.get(protocol) == Some(addr) {
            sockets.remove(protocol);
        }
    }
}

pub struct Control {
    pub mode: ListenerMode,
    pub tx: mpsc::Sender<Rebind>,
}

pub struct Rebind {
    pub expected: VpnPorts,
    pub ports: VpnPorts,
    pub reply: oneshot::Sender<Result<(), String>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    #[serde(deserialize_with = "complete")]
    expected: VpnPorts,
    #[serde(deserialize_with = "complete")]
    ports: VpnPorts,
}

fn complete<'de, D: serde::Deserializer<'de>>(input: D) -> Result<VpnPorts, D::Error> {
    use serde::{de::Error, Deserialize};
    let fields = std::collections::BTreeMap::<String, u16>::deserialize(input)?;
    if fields.len() != 6
        || VpnPorts::default()
            .entries()
            .iter()
            .any(|(name, _)| !fields.contains_key(&format!("{}_port", name.to_ascii_lowercase())))
    {
        return Err(Error::custom("Incomplete listener ports"));
    }
    VpnPorts::deserialize(serde::de::value::MapDeserializer::new(fields.into_iter()))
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
    if let Some(body) = body {
        let Some(control) = control else {
            return unavailable();
        };
        let Ok(Update { expected, ports }) = serde_json::from_slice(body) else {
            return error_response(StatusCode::BAD_REQUEST, "Invalid port settings");
        };
        let (reply, rx) = oneshot::channel();
        if control
            .tx
            .try_send(Rebind {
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
    json_response(&serde_json::json!({"mode":control.map(|c|c.mode),"ports":ports}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AdminState;
    use std::sync::Arc;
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
        let (tx, mut rx) = mpsc::channel(1);
        assert!(state
            .vpn
            .set(Control {
                mode: ListenerMode::Vpn,
                tx
            })
            .is_ok());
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
                match status {
                    200 => req.reply.send(Ok(())).unwrap(),
                    409 => req.reply.send(Err("busy".into())).unwrap(),
                    _ => drop(req),
                }
            };
            let (resp, ()) = tokio::join!(settings(state.clone(), Some(&doc)), action);
            assert_eq!(resp.status(), if status == 503 { 409 } else { status });
        }
        drop(rx);
        assert_eq!(settings(state, Some(&doc)).await.status(), 503);
    }
}

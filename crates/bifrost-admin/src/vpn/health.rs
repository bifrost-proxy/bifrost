//! On-demand diagnostics run in the admin request, outside the listener loop.
//! A probe is owned by one live registration, never by a saved port number.
use super::*;
use futures_util::future::BoxFuture;
use parking_lot::RwLock;
use serde::Serialize;
use std::{collections::BTreeMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    sync::Mutex,
    time::{timeout, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Layer {
    #[default]
    Unknown,
    Passed {
        elapsed_ms: u64,
    },
    Failed,
    Timeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NoLoopback,
    NoTestAccount,
    Unavailable,
}

#[derive(Default, Debug, Serialize)]
pub struct Report {
    pub client: Layer,
    pub quic_tls: Layer,
    pub auth: Layer,
    pub tcp: Layer,
    pub udp: Layer,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
}

pub trait Probe: Send + Sync {
    fn run(&self) -> BoxFuture<'_, Report>;
}

struct Listener {
    addr: SocketAddr,
    probe: Option<Arc<dyn Probe>>,
    last_start: Mutex<Option<Instant>>,
}

/// Only sockets owned by running tasks. Staged port changes are not visible.
#[derive(Default)]
pub struct Listeners(RwLock<BTreeMap<&'static str, Arc<Listener>>>);

#[must_use]
pub struct Listening<'a>(&'a Listeners, &'static str, Arc<Listener>);

impl Listeners {
    pub fn register(&self, protocol: &'static str, addr: SocketAddr) -> Listening<'_> {
        self.register_with_probe(protocol, addr, None)
    }

    pub fn register_with_probe(
        &self,
        protocol: &'static str,
        addr: SocketAddr,
        probe: Option<Arc<dyn Probe>>,
    ) -> Listening<'_> {
        let live = Arc::new(Listener {
            addr,
            probe,
            last_start: Mutex::new(None),
        });
        self.0.write().insert(protocol, live.clone());
        Listening(self, protocol, live)
    }

    pub(crate) fn snapshot(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.0
                .read()
                .iter()
                .map(|(protocol, listener)| {
                    let addr = listener.addr;
                    serde_json::json!({"protocol":protocol,"address":addr.ip(),"port":addr.port()})
                })
                .collect(),
        )
    }

    pub fn has_port(&self, port: u16) -> bool {
        self.0
            .read()
            .values()
            .any(|listener| listener.addr.port() == port)
    }

    pub(crate) fn addresses(&self) -> BTreeMap<&'static str, SocketAddr> {
        self.0
            .read()
            .iter()
            .map(|(&protocol, listener)| (protocol, listener.addr))
            .collect()
    }

    pub async fn diagnose(&self, protocol: &str) -> Result<(SocketAddr, Report), StatusCode> {
        let current = self
            .0
            .read()
            .get(protocol)
            .cloned()
            .ok_or(StatusCode::CONFLICT)?;
        let probe = current.probe.as_ref().ok_or(StatusCode::CONFLICT)?;
        // Keep the permit until completion or cancellation. Never queue retries.
        let mut last = current
            .last_start
            .try_lock()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        *last = Some(Instant::now());
        let report = timeout(Duration::from_secs(10), probe.run())
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?;
        if !self
            .0
            .read()
            .get(protocol)
            .is_some_and(|live| Arc::ptr_eq(live, &current))
        {
            return Err(StatusCode::CONFLICT);
        }
        Ok((current.addr, report))
    }
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        let Self(listeners, protocol, live) = self;
        let mut sockets = listeners.0.write();
        if sockets
            .get(protocol)
            .is_some_and(|current| Arc::ptr_eq(current, live))
        {
            sockets.remove(protocol);
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    protocol: String,
}

pub(crate) async fn handle(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let invalid = || error_response(StatusCode::BAD_REQUEST, "Expected only a QUIC protocol");
    if req.uri().query().is_some() {
        return invalid();
    }
    let Ok(Ok(body)) = timeout(
        Duration::from_secs(2),
        Limited::new(req.into_body(), 256).collect(),
    )
    .await
    else {
        return invalid();
    };
    let Ok(Input { protocol }) = serde_json::from_slice(&body.to_bytes()) else {
        return invalid();
    };
    if !matches!(protocol.as_str(), "tuic" | "hysteria2") {
        return invalid();
    }
    match state.vpn_listeners.diagnose(&protocol).await {
        Ok((addr, report)) => json_response(&serde_json::json!({
            "protocol": protocol, "address": addr.ip(), "port": addr.port(),
            "scope": "loopback", "listening": true, "layers": report
        })),
        Err(StatusCode::TOO_MANY_REQUESTS) => error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Wait before running another check",
        ),
        Err(status) => error_response(status, "Listener changed or check unavailable"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    struct Local;
    impl Probe for Local {
        fn run(&self) -> BoxFuture<'_, Report> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Report {
                    client: Layer::Passed { elapsed_ms: 2 },
                    ..Default::default()
                }
            })
        }
    }
    pub(crate) fn check_api(
        url: &str,
        client: &bifrost_core::admin_http::Agent,
        state: SharedAdminState,
    ) {
        let url = format!("{url}/diagnose");
        let post = |body: serde_json::Value| client.post(&url).send_string(&body.to_string());
        assert!(matches!(
            client.get(&url).call(),
            Err(bifrost_core::admin_http::Error::Status(405, _))
        ));
        for bad in [
            json!({}),
            json!({"protocol":"other"}),
            json!({"protocol":"tuic","host":"127.0.0.1"}),
            json!({"protocol":"tuic","secret":"private"}),
            json!({"protocol":"x".repeat(256)}),
        ] {
            assert!(matches!(
                post(bad),
                Err(bifrost_core::admin_http::Error::Status(400, _))
            ));
        }
        assert!(matches!(
            client.post(&format!("{url}?port=42")).send_string("{}"),
            Err(bifrost_core::admin_http::Error::Status(400, _))
        ));
        let valid = json!({"protocol":"tuic"});
        assert!(matches!(
            post(valid.clone()),
            Err(bifrost_core::admin_http::Error::Status(409, _))
        ));
        let _live = state.vpn_listeners.register_with_probe(
            "tuic",
            "[::]:8446".parse().unwrap(),
            Some(Arc::new(Local)),
        );
        let response: serde_json::Value = post(valid.clone()).unwrap().into_json().unwrap();
        assert_eq!(
            response,
            json!({"protocol":"tuic","port":8446,"address":"::","scope":"loopback","listening":true,
            "layers":{"client":{"status":"passed","elapsed_ms":2},"auth":{"status":"unknown"},"quic_tls":{"status":"unknown"},"tcp":{"status":"unknown"},"udp":{"status":"unknown"}}})
        );
        assert!(matches!(
            post(valid),
            Err(bifrost_core::admin_http::Error::Status(429, _))
        ));
    }

    #[tokio::test]
    async fn concurrent_check_and_result_from_replaced_listener_are_rejected() {
        let sockets = Listeners::default();
        let addr = "127.0.0.1:8445".parse().unwrap();
        let old = sockets.register_with_probe("hysteria2", addr, Some(Arc::new(Local)));
        let (result, new) = tokio::join!(biased; sockets.diagnose("hysteria2"), async {
            assert_eq!(sockets.diagnose("hysteria2").await.unwrap_err(), StatusCode::TOO_MANY_REQUESTS);
            sockets.register("hysteria2",addr)
        });
        assert_eq!(result.unwrap_err(), StatusCode::CONFLICT);
        drop(old);
        assert_eq!(sockets.snapshot().as_array().unwrap().len(), 1);
        assert_eq!(
            sockets.diagnose("hysteria2").await.unwrap_err(),
            StatusCode::CONFLICT
        );
        drop(new);
        assert_eq!(sockets.snapshot(), json!([]));
    }
}

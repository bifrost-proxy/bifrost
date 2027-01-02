use crate::handlers::{error_response, json_response, method_not_allowed, BoxBody};
use crate::state::SharedAdminState;
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use std::collections::BTreeMap;

pub use bifrost_vpn_control::quic_metrics::*;

fn parse_query_params(query: Option<&str>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(q) = query else {
        return out;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(k.to_string(), v.to_string());
    }
    out
}

/// Handle `GET /_bifrost/api/config/vpn/quic/connections` and
/// `GET /_bifrost/api/config/vpn/quic/connections/{id}` (plus `DELETE /{id}/sampling`).
pub(crate) async fn handle_connections(
    req: Request<Incoming>,
    state: SharedAdminState,
    path: &str,
) -> Response<BoxBody> {
    let base = "/api/config/vpn/quic/connections";
    let rest = path.strip_prefix(base).unwrap_or("");
    let rest = rest.trim_matches('/');

    if rest.is_empty() {
        if req.method() != Method::GET {
            return method_not_allowed();
        }
        let params = parse_query_params(req.uri().query());
        let role = match params.get("role").map(String::as_str) {
            None | Some("") => None,
            Some("inbound") => Some(QuicHopRole::Inbound),
            Some("upstream") => Some(QuicHopRole::Upstream),
            Some(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid role filter; expected inbound or upstream",
                );
            }
        };
        let protocol = match params.get("protocol").map(String::as_str) {
            None | Some("") => None,
            Some(p) => match QuicProtocol::from_protocol_str(p) {
                Some(proto) => Some(proto),
                None => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid protocol filter; expected hysteria2 or tuic",
                    );
                }
            },
        };
        let include_closed = match params.get("include_closed").map(String::as_str) {
            None | Some("") | Some("true") | Some("1") => true,
            Some("false") | Some("0") => false,
            Some(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid include_closed flag; expected true or false",
                );
            }
        };
        let page = match params.get("page").map(String::as_str) {
            None | Some("") => 1,
            Some(raw) => match raw.parse::<usize>() {
                Ok(n) if n >= 1 => n,
                _ => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid page parameter; expected positive integer",
                    );
                }
            },
        };
        let page_size = match params.get("page_size").map(String::as_str) {
            None | Some("") => DEFAULT_PAGE_SIZE,
            Some(raw) => match raw.parse::<usize>() {
                Ok(n) if (1..=MAX_PAGE_SIZE).contains(&n) => n,
                _ => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "Invalid page_size parameter; expected 1..100",
                    );
                }
            },
        };
        let snapshot = state
            .quic_metrics
            .list(role, protocol, include_closed, page, page_size);
        return json_response(&snapshot);
    }

    if let Some(id) = rest.strip_suffix("/sampling") {
        if req.method() != Method::DELETE {
            return method_not_allowed();
        }
        if id.is_empty() || id.contains('/') {
            return error_response(StatusCode::BAD_REQUEST, "Invalid connection id");
        }
        if state.quic_metrics.release_detail(id) {
            return json_response(&serde_json::json!({ "id": id, "released": true }));
        }
        return error_response(StatusCode::NOT_FOUND, "QUIC connection not found");
    }

    if rest.contains('/') {
        return error_response(StatusCode::NOT_FOUND, "Unknown QUIC connections endpoint");
    }

    if req.method() != Method::GET {
        return method_not_allowed();
    }

    match state.quic_metrics.detail(rest) {
        Some(detail) => json_response(&detail),
        None => error_response(StatusCode::NOT_FOUND, "QUIC connection not found"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::AdminState;
    use std::sync::Arc;

    fn sample_meta(role: QuicHopRole, protocol: QuicProtocol, node: &str) -> QuicConnectionMeta {
        QuicConnectionMeta {
            role,
            protocol,
            node: node.to_string(),
            config_version: 2,
            congestion_control: "auto".to_string(),
        }
    }

    pub(crate) fn check_api(
        url: &str,
        client: &bifrost_core::admin_http::Agent,
        state: SharedAdminState,
    ) {
        let base = format!("{url}/connections");
        // Empty list returns valid pagination structure.
        let empty: serde_json::Value = client.get(&base).call().unwrap().into_json().unwrap();
        assert_eq!(empty["total"], 0);
        assert_eq!(empty["page"], 1);
        assert_eq!(empty["sampling_interval_secs"], SAMPLE_INTERVAL_SECS);

        // Reject unsupported methods & invalid query parameters.
        assert!(matches!(
            client.post(&base).call(),
            Err(bifrost_core::admin_http::Error::Status(405, _))
        ));
        for bad_query in [
            "role=unknown",
            "protocol=trojan",
            "include_closed=maybe",
            "page=0",
            "page_size=0",
            "page_size=999",
        ] {
            assert!(matches!(
                client.get(&format!("{base}?{bad_query}")).call(),
                Err(bifrost_core::admin_http::Error::Status(400, _))
            ));
        }
        assert!(matches!(
            client.get(&format!("{base}/qc-missing")).call(),
            Err(bifrost_core::admin_http::Error::Status(404, _))
        ));
        assert!(matches!(
            client.get(&format!("{base}/qc-1/extra/path")).call(),
            Err(bifrost_core::admin_http::Error::Status(404, _))
        ));
        assert!(matches!(
            client.post(&format!("{base}/qc-missing")).call(),
            Err(bifrost_core::admin_http::Error::Status(405, _))
        ));
        assert!(matches!(
            client.get(&format!("{base}/qc-missing/sampling")).call(),
            Err(bifrost_core::admin_http::Error::Status(405, _))
        ));
        assert!(matches!(
            client.delete(&format!("{base}/qc-missing/sampling")).call(),
            Err(bifrost_core::admin_http::Error::Status(404, _))
        ));

        // Register inbound & upstream connections and test filtering, detail, and release.
        let h_in = state.quic_metrics.register(sample_meta(
            QuicHopRole::Inbound,
            QuicProtocol::Tuic,
            "listener",
        ));
        h_in.mark_handshake_ok(10);
        h_in.mark_auth_ok(3);
        h_in.add_payload_bytes(2048, 4096);
        h_in.record_sample(TransportSnapshot {
            rtt_us: Some(15_000),
            cwnd_bytes: Some(32_000),
            sent_packets: 20,
            lost_packets: 1,
            udp_rx_bytes: 2200,
            udp_tx_bytes: 4300,
            ..Default::default()
        });

        let h_up = state.quic_metrics.register(sample_meta(
            QuicHopRole::Upstream,
            QuicProtocol::Hysteria2,
            "sg-hy2",
        ));
        h_up.mark_closed("idle timeout");

        let filtered: serde_json::Value = client
            .get(&format!(
                "{base}?role=inbound&protocol=tuic&include_closed=false&page=1&page_size=10"
            ))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["active_count"], 1);
        assert_eq!(filtered["items"][0]["id"], h_in.id());
        assert_eq!(filtered["items"][0]["stages"]["forward_ok"], true);

        let detail: serde_json::Value = client
            .get(&format!("{base}/{}", h_in.id()))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(detail["summary"]["id"], h_in.id());
        assert_eq!(detail["detail_sampling_active"], true);
        assert_eq!(detail["samples"].as_array().unwrap().len(), 1);
        assert!(detail["samples"][0]["bytes_in_flight"].is_null());

        let released: serde_json::Value = client
            .delete(&format!("{base}/{}/sampling", h_in.id()))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(released["released"], true);
    }

    #[tokio::test]
    async fn api_handler_validates_filters_pagination_and_not_found() {
        let state = Arc::new(AdminState::new(19876));
        let h1 = state.quic_metrics.register(sample_meta(
            QuicHopRole::Inbound,
            QuicProtocol::Tuic,
            "listener",
        ));
        let h2 = state.quic_metrics.register(sample_meta(
            QuicHopRole::Upstream,
            QuicProtocol::Hysteria2,
            "sg-hy2",
        ));
        h2.mark_closed("application closed");

        let list = state.quic_metrics.list(
            Some(QuicHopRole::Inbound),
            Some(QuicProtocol::Tuic),
            false,
            1,
            10,
        );
        assert_eq!(list.total, 1);
        assert_eq!(list.items[0].id, h1.id());

        let page2 = state.quic_metrics.list(None, None, true, 2, 1);
        assert_eq!(page2.total, 2);
        assert_eq!(page2.items.len(), 1);
        assert_eq!(page2.items[0].id, h2.id());
    }
}

//! Import cumulative VPN snapshots without intercepting traffic or writing
//! packet contents. Keep the meter for as long as its connection is live.
use bifrost_admin::{
    usage::{Identity, Meter, Transport},
    AdminState,
};
use bifrost_vpn::Flow;
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

pub(super) fn start(admin: &Arc<AdminState>, root: &Path) {
    let state = Arc::downgrade(admin);
    let root = root.to_owned();
    tokio::spawn(async move {
        let mut active = HashMap::new();
        while state.strong_count() != 0 {
            if let Ok(rows) = bifrost_vpn::client_flows(&root).await {
                let Some(admin) = state.upgrade() else { break };
                update(&admin, &mut active, rows);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

struct Connection {
    meter: Meter,
    up: u64,
    down: u64,
}

fn update(admin: &AdminState, active: &mut HashMap<String, Connection>, rows: Vec<Flow>) {
    let mut next = HashMap::new();
    for row in rows {
        let mut conn = active.remove(&row.id).unwrap_or_else(|| {
            let host = if row.host.is_empty() {
                row.target.ip().to_string()
            } else {
                row.host.clone()
            };
            let network = match row.network.as_str() {
                "TCP" => "tcp",
                "UDP" => "udp",
                _ => "icmp",
            };
            let meter = admin.vpn_flow(
                Identity {
                    host: &host,
                    client_ip: &row.source.ip().to_string(),
                    account: None,
                    device: None,
                },
                &row.route,
                0,
                row.source.port(),
                Some(row.source),
                Transport::Client {
                    network,
                    port: row.target.port(),
                    elapsed: Duration::from_millis(row.elapsed_ms),
                },
            );
            Connection {
                meter,
                up: 0,
                down: 0,
            }
        });
        conn.meter.add(
            row.up.saturating_sub(conn.up),
            row.down.saturating_sub(conn.down),
        );
        conn.up = conn.up.max(row.up);
        conn.down = conn.down.max(row.down);
        if row.open {
            next.insert(row.id, conn);
        }
    }
    *active = next;
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_admin::TrafficDbStore;

    #[tokio::test]
    async fn vpn_flows_visible_in_network_and_metrics_without_recounting() {
        let tmp = tempfile::tempdir().unwrap();
        let store =
            Arc::new(TrafficDbStore::new(tmp.path().to_owned(), 500, 10000000, None).unwrap());
        let state = Arc::new(AdminState::new(0).with_traffic_db_store_shared(store.clone()));
        start(&state, tmp.path());
        tokio::task::yield_now().await;
        let mut active = HashMap::new();
        let mut row = Flow {
            id: "first".into(),
            source: "10.77.0.2:21345".parse().unwrap(),
            target: "192.0.2.1:443".parse().unwrap(),
            host: "app.example".into(),
            network: "TCP".into(),
            route: "hysteria2".into(),
            up: 10,
            down: 90,
            elapsed_ms: 400,
            open: true,
        };
        for _ in 0..3 {
            update(&state, &mut active, vec![row.clone()]);
        }
        assert_eq!(state.metrics_collector.get_active_connections(), 1);
        row.up = 15;
        row.down = 100;
        row.open = false;
        update(&state, &mut active, vec![row.clone()]);
        let hosts = store.aggregate_host_metrics();
        assert_eq!(hosts.len(), 1);
        assert_eq!(
            (
                hosts[0].host.as_str(),
                hosts[0].requests,
                hosts[0].bytes_sent,
                hosts[0].bytes_received
            ),
            ("app.example", 1, 15, 100)
        );
        assert_eq!(hosts[0].hysteria2_requests, 1);
        let apps = store.aggregate_app_metrics();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].bytes_received, 100);
        let metrics = state.metrics_collector.get_current();
        assert_eq!(
            (
                metrics.active_connections,
                metrics.bytes_sent,
                metrics.bytes_received
            ),
            (0, 15, 100)
        );
        for network in ["UDP", "ICMP"] {
            row.network = network.into();
            row.route = "Direct".into();
            row.host.clear();
            row.open = true;
            update(&state, &mut active, vec![row.clone()]);
            update(&state, &mut active, vec![]);
        }
        assert_eq!(state.metrics_collector.get_active_connections(), 0);
        assert_eq!(store.aggregate_host_metrics().len(), 2);
    }
}

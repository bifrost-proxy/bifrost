use super::*;
use tokio::sync::oneshot;

#[tokio::test]
async fn run_with_listener_ready_wires_socks_udp_inspector() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19510)
        .build();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = ProxyConfig {
        host: "127.0.0.1".to_string(),
        port: addr.port(),
        enable_socks: true,
        ..Default::default()
    };
    let server = ProxyServer::new(config).with_admin_state_shared(harness.state());
    let (ready_tx, ready_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = server
            .run_with_listener_ready(listener, Some(ready_tx))
            .await;
    });

    tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("server ready timed out")
        .expect("ready channel dropped");
    handle.abort();
}

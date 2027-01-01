use super::*;
use crate::handlers::im_gateway::{manager::http_tests::*, ImGatewayService};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn plugin_manager_spawn_restricts_real_runner_and_releases_lease() {
    let _lock = env_lock().lock().await;
    let lab = Lab::new();
    let dir = lab.dir.path();
    lab.ok(mount("local"));
    let manager = access::manager_lease(dir, "local", "me", "local:me").unwrap();
    let mut env = std::collections::BTreeMap::new();
    manager.attach(&mut env, None);
    let token = &env["BIFROST_PLUGIN_AGENT_TOKEN"];
    call(dir, token, paint("via-manager")).unwrap();

    // Keep the short-lived credential on loopback, out of prompts and logs.
    let capture = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service = Arc::new(ImGatewayService::new(dir));
    add_feishu_provider(&service, "local", "http://127.0.0.1:1", None, None);
    configure_mock_runner(
        &service,
        &format!(
            r#"import os, socket, sys
sys.stdin.buffer.read()
assert "BIFROST_PLUGIN_TOKEN" not in os.environ
with socket.create_connection(("127.0.0.1", {}), timeout=15) as conn:
    conn.sendall(os.environ["BIFROST_PLUGIN_AGENT_TOKEN"].encode())
    conn.recv(1)
print("finished")"#,
            capture.local_addr().unwrap().port()
        ),
    );
    let (addr, server) = spawn_im_gateway_server(service).await;
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!(
            "http://{addr}/_bifrost/api/im-gateway/manager/tasks/spawn"
        ))
        .header("x-bifrost-plugin", token)
        .json(
            &json!({"prompt":"Read palette", "providerId":"local", "parentSessionKey":"local:me",
            "workDir":dir,"silent":true,"notifyParent":false}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 202);
    let wait = Duration::from_secs(20);
    let (mut socket, _) = tokio::time::timeout(wait, capture.accept())
        .await
        .unwrap()
        .unwrap();
    let mut child = [0; 64];
    tokio::time::timeout(wait, socket.read_exact(&mut child))
        .await
        .unwrap()
        .unwrap();
    let child = std::str::from_utf8(&child).unwrap();
    assert_eq!(call(dir, child, read("a")).unwrap()["output"]["total"], 1);
    assert!(matches!(
        call(dir, child, paint("child")),
        Err(Error::Denied)
    ));
    assert!(matches!(call(dir, child, read("b")), Err(Error::Denied)));
    socket.write_all(b"1").await.unwrap();
    tokio::time::timeout(wait, async {
        while call(dir, child, json!({"op":"list"})).is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("runner retained a lease after completion");
    assert!(matches!(call(dir, child, read("a")), Err(Error::Denied)));
    assert_eq!(call(dir, token, read("a")).unwrap()["revision"], 1);
    server.abort();
}

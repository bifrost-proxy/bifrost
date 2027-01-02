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

#[tokio::test]
async fn plugin_worker_receives_materialized_readonly_skills_and_cleans_up_on_exit() {
    let _lock = env_lock().lock().await;
    let dir_guard = tempfile::tempdir().unwrap();
    let dir = dir_guard.path();
    let key = initialize(dir).unwrap();
    let lab = Lab {
        dir: dir_guard,
        key,
    };
    let mut pkg = install_studio();
    pkg["package"]["skills"] = json!({
        "skills/SKILL.md": include_str!("../../../../../examples/plugins/studio/skills/SKILL.md"),
        "skills/references/fields.md": include_str!("../../../../../examples/plugins/studio/skills/references/fields.md"),
        "skills/painting/SKILL.md": include_str!("../../../../../examples/plugins/studio/skills/painting/SKILL.md"),
        "skills/painting/workflows/add.md": include_str!("../../../../../examples/plugins/studio/skills/painting/workflows/add.md"),
    });
    lab.ok(pkg);
    lab.ok(json!({"op":"create","plugin":"studio","space":"demo","instance":"a"}));
    lab.ok(mount("local"));

    // Verify Manager prompt injection via assistant_lease contains per-actor untrusted skills catalog.
    let mut manager_req = crate::im_gateway::external_cli::run_request_from_settings(
        "hi",
        Some("local".into()),
        Some("local:me".into()),
        &crate::im_gateway::external_cli::ExternalCliAgentSettings::default(),
    );
    let mgr_lease = crate::handlers::im_gateway::attach_manager_plugin_lease_and_instructions(
        &mut manager_req,
        lab.dir.path(),
        "local",
        "me",
        "local:me",
        None,
    )
    .expect("manager assistant lease should attach");
    let mgr_instructions = manager_req.instructions.as_deref().unwrap_or_default();
    assert!(mgr_instructions.contains("<untrusted-plugin-skills>"));
    assert!(mgr_instructions.contains("</untrusted-plugin-skills>"));
    assert!(mgr_instructions.contains("skill=palette-guide"));
    assert!(mgr_instructions.contains("skill=paint-guide"));
    assert!(mgr_instructions.contains("paint(write,confirm:propose)"));
    drop(mgr_lease);

    // Spawn a real background Worker with x-bifrost-plugin and verify:
    // 1. Prompt delivered to runner includes both <untrusted-plugin-skills> summary and materialized <untrusted-plugin-skill> content.
    // 2. Runtime skills directory exists under <data_dir>/plugins/runtime-skills/<lease_hash>/ with 0700 dirs and 0400 files while running.
    // 3. After Worker exits, the materialized directory is automatically cleaned up.
    let manager = access::manager_lease(lab.dir.path(), "local", "me", "local:me").unwrap();
    let mut env = std::collections::BTreeMap::new();
    manager.attach(&mut env, None);
    let token = &env["BIFROST_PLUGIN_AGENT_TOKEN"];

    // Create a stale orphan runtime-skills dir before ImGatewayService::new to verify startup cleanup.
    let stale_orphan = skills::runtime_skills_root(lab.dir.path()).join("a".repeat(64));
    std::fs::create_dir_all(&stale_orphan).unwrap();
    std::fs::write(stale_orphan.join("stale.md"), "stale").unwrap();

    let capture = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service = Arc::new(ImGatewayService::new(lab.dir.path()));
    assert!(
        !stale_orphan.exists(),
        "ImGatewayService startup must remove orphaned runtime-skills directories"
    );
    add_feishu_provider(&service, "local", "http://127.0.0.1:1", None, None);
    configure_mock_runner(
        &service,
        &format!(
            r#"import json, os, socket, sys
prompt = sys.stdin.buffer.read().decode("utf-8", errors="replace")
payload = json.dumps({{"token": os.environ["BIFROST_PLUGIN_AGENT_TOKEN"], "prompt": prompt}}).encode("utf-8")
with socket.create_connection(("127.0.0.1", {}), timeout=15) as conn:
    conn.sendall(len(payload).to_bytes(4, "big") + payload)
    conn.recv(1)
print("done")"#,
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
        .json(&json!({
            "prompt": "Inspect plugin guides",
            "providerId": "local",
            "parentSessionKey": "local:me",
            "workDir": lab.dir.path(),
            "silent": true,
            "notifyParent": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 202);
    let body: Value = response.json().await.unwrap();
    let task_id = body["task"]["taskId"].as_str().unwrap().to_string();

    let wait = Duration::from_secs(20);
    let (mut socket, _) = tokio::time::timeout(wait, capture.accept())
        .await
        .unwrap()
        .unwrap();
    let mut len_buf = [0u8; 4];
    tokio::time::timeout(wait, socket.read_exact(&mut len_buf))
        .await
        .unwrap()
        .unwrap();
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    let mut payload = vec![0u8; payload_len];
    tokio::time::timeout(wait, socket.read_exact(&mut payload))
        .await
        .unwrap()
        .unwrap();
    let observed: Value = serde_json::from_slice(&payload).unwrap();
    let child_token = observed["token"].as_str().unwrap();
    let prompt = observed["prompt"].as_str().unwrap();

    // Prompt carries both the summary and the materialized skill bodies inside untrusted boundaries.
    assert!(prompt.contains("<untrusted-plugin-skills>"));
    assert!(prompt.contains("skill=paint-guide"));
    assert!(prompt.contains("<untrusted-plugin-skill path="));
    assert!(prompt.contains("# Read the palette"));
    assert!(prompt.contains("# Add one swatch"));

    // While running, the lease-scoped runtime-skills dir exists with strict permissions.
    let child_hash = access::hash(child_token);
    let lease_dir = skills::runtime_skills_root(lab.dir.path()).join(&child_hash);
    assert!(lease_dir.is_dir());
    let materialized_md = lease_dir.join("a/skills/painting/SKILL.md");
    assert!(materialized_md.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::symlink_metadata(&lease_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::symlink_metadata(&materialized_md)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o400
        );
    }

    // Worker still cannot execute write actions.
    assert!(matches!(
        call(lab.dir.path(), child_token, paint("worker-blocked")),
        Err(Error::Denied)
    ));

    // Release worker and confirm materialized directory is cleaned up after exit.
    socket.write_all(b"1").await.unwrap();
    tokio::time::timeout(wait, async {
        while lease_dir.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("materialized runtime-skills dir was not cleaned up after worker exit");

    // Wait for task status to transition out of Running before testing follow-up send & retry with x-bifrost-plugin.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    tokio::time::timeout(wait, async {
        loop {
            let status_resp: Value = client
                .get(format!(
                    "http://{addr}/_bifrost/api/im-gateway/manager/tasks/{task_id}"
                ))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if status_resp["task"]["status"] != "running" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("worker task did not settle");

    // Follow-up send and retry also inherit a scoped read-only worker lease when x-bifrost-plugin is present.
    for (endpoint, payload) in [
        (
            format!("http://{addr}/_bifrost/api/im-gateway/manager/tasks/{task_id}/send"),
            json!({"message": "Follow up plugin check"}),
        ),
        (
            format!("http://{addr}/_bifrost/api/im-gateway/manager/tasks/{task_id}/retry"),
            json!({"prompt": "Retry plugin check"}),
        ),
    ] {
        let resp = client
            .post(&endpoint)
            .header("x-bifrost-plugin", token)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 202);
        let (mut next_sock, _) = tokio::time::timeout(wait, capture.accept())
            .await
            .unwrap()
            .unwrap();
        let mut next_len_buf = [0u8; 4];
        tokio::time::timeout(wait, next_sock.read_exact(&mut next_len_buf))
            .await
            .unwrap()
            .unwrap();
        let mut next_payload = vec![0u8; u32::from_be_bytes(next_len_buf) as usize];
        tokio::time::timeout(wait, next_sock.read_exact(&mut next_payload))
            .await
            .unwrap()
            .unwrap();
        let next_obs: Value = serde_json::from_slice(&next_payload).unwrap();
        assert!(next_obs["prompt"]
            .as_str()
            .unwrap()
            .contains("<untrusted-plugin-skills>"));
        next_sock.write_all(b"1").await.unwrap();
        tokio::time::timeout(wait, async {
            loop {
                let status_resp: Value = client
                    .get(format!(
                        "http://{addr}/_bifrost/api/im-gateway/manager/tasks/{task_id}"
                    ))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if status_resp["task"]["status"] != "running" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("follow-up/retry worker turn did not settle");
    }

    // Verify ActiveManagerWorkers::register_plugin_skills replacement & abort both clean up skill dirs immediately.
    let stop_worker_lease_1 =
        access::worker_lease(lab.dir.path(), token, "local", "local:me", "task-stop-1").unwrap();
    let stop_mat_1 = stop_worker_lease_1.materialize_skills().unwrap();
    let stop_dir_1 = stop_mat_1.root_dir().to_path_buf();
    let stop_worker_lease_2 =
        access::worker_lease(lab.dir.path(), token, "local", "local:me", "task-stop-2").unwrap();
    let stop_mat_2 = stop_worker_lease_2.materialize_skills().unwrap();
    let stop_dir_2 = stop_mat_2.root_dir().to_path_buf();
    assert!(stop_dir_1.exists() && stop_dir_2.exists());
    let workers = crate::handlers::im_gateway::manager::ActiveManagerWorkers::new();
    workers.register_plugin_skills(
        "task-stop",
        lab.dir.path().to_path_buf(),
        stop_mat_1.lease_hash().to_string(),
    );
    workers.register_plugin_skills(
        "task-stop",
        lab.dir.path().to_path_buf(),
        stop_mat_2.lease_hash().to_string(),
    );
    assert!(
        !stop_dir_1.exists(),
        "replacing a task's registered plugin skills must clean up the previous directory"
    );
    workers.abort("task-stop");
    assert!(
        !stop_dir_2.exists(),
        "aborting a worker task must immediately remove its materialized skill directory"
    );
    drop(stop_mat_1);
    drop(stop_mat_2);
    server.abort();
}

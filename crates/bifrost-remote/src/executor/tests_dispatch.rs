use super::*;
use base64::Engine;

#[test]
fn execute_file_op_dispatches_all_file_and_transfer_operations() {
    use crate::types::{CommandKind, FileAccessScope, RemoteCommand};

    let _guard = crate::remote_shell_test_guard();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
    let data_dir = tempfile::tempdir().expect("data dir");
    let sandbox = tempfile::tempdir().expect("sandbox");
    let prev_dir = bifrost_storage::data_dir();
    bifrost_storage::set_data_dir(data_dir.path().to_path_buf());
    crate::file_policy_store::invalidate_cache_pub();

    let root_escaped = sandbox.path().to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        data_dir.path().join("file-access.toml"),
        format!(
            r#"[[grant]]
grant_id = "g-dispatch"
name = "dispatch-test"
roots = ["{root_escaped}"]
denies = []
write_denies = []
ops = ["read", "read_many", "list", "stat", "glob", "search", "hash", "outline", "write", "edit", "mkdir", "move", "delete", "apply_patch", "upload", "download"]
max_read_bytes = 2097152
max_write_bytes = 2097152
respect_gitignore = false
allow_overwrite = true
allow_recursive_delete = true
"#
        ),
    )
    .expect("write file-access.toml");
    crate::file_policy_store::invalidate_cache_pub();

    let executor = RemoteInvokeExecutor::new("127.0.0.1", 0);
    let cwd = sandbox.path().to_string_lossy().to_string();
    let run_file = |op: &str, scope: FileAccessScope, args: serde_json::Value| {
        let mut map = args.as_object().cloned().unwrap_or_default();
        map.insert("cwd".into(), serde_json::json!(cwd));
        let cmd = RemoteCommand {
            kind: CommandKind::File,
            command: op.to_string(),
            args_json: Some(serde_json::Value::Object(map).to_string()),
            grant_id: Some("g-dispatch".to_string()),
            file_access: scope,
            ..Default::default()
        };
        let exec = &executor;
        async move { exec.execute(&cmd).await }
    };

    // Write rejected when grant only has Read scope.
    let denied = run_file(
        "file.write",
        FileAccessScope::Read,
        serde_json::json!({
            "path": "denied.txt",
            "content_b64": base64::engine::general_purpose::STANDARD.encode(b"nope"),
        }),
    )
    .await;
    assert!(
        denied.is_err() || denied.as_ref().is_ok_and(|r| r.exit_code != 0),
        "expected write denied under Read scope, got {denied:?}"
    );

    let run_ok = |op: &'static str, args: serde_json::Value| {
        let fut = run_file(op, FileAccessScope::ReadWrite, args);
        async move { fut.await.expect("execute file op") }
    };

    // Core file ops: write, stat, read, read_many, edit, list, glob, search, hash, outline, mkdir, move, apply_patch, delete.
    let r = run_ok(
        "file.write",
        serde_json::json!({
            "path": "sample.rs",
            "content_b64": base64::engine::general_purpose::STANDARD.encode(b"pub fn hello() {}\npub struct World;\n"),
        }),
    )
    .await;
    assert_eq!(r.exit_code, 0, "file.write failed: {:?}", r.stderr);

    assert_eq!(
        run_ok("file.stat", serde_json::json!({ "path": "sample.rs" }))
            .await
            .exit_code,
        0
    );
    assert_eq!(
        run_ok("file.read", serde_json::json!({ "path": "sample.rs" }))
            .await
            .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.read_many",
            serde_json::json!({ "paths": ["sample.rs"] })
        )
        .await
        .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.edit",
            serde_json::json!({
                "path": "sample.rs",
                "edits": [{ "start_line": 2, "end_line": 2, "replacement": "pub struct EditedWorld;" }]
            })
        )
        .await
        .exit_code,
        0
    );
    assert_eq!(
        run_ok("file.list", serde_json::json!({})).await.exit_code,
        0
    );
    assert_eq!(
        run_ok("file.glob", serde_json::json!({ "pattern": "*.rs" }))
            .await
            .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.search",
            serde_json::json!({ "pattern": "EditedWorld" })
        )
        .await
        .exit_code,
        0
    );
    assert_eq!(
        run_ok("file.hash", serde_json::json!({ "path": "sample.rs" }))
            .await
            .exit_code,
        0
    );
    assert_eq!(
        run_ok("file.outline", serde_json::json!({ "path": "sample.rs" }))
            .await
            .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.mkdir",
            serde_json::json!({ "path": "sub/dir", "parents": true })
        )
        .await
        .exit_code,
        0
    );
    let patch_text = "--- a/sample.rs\n+++ b/sample.rs\n@@ -1,2 +1,2 @@\n-pub fn hello() {}\n+pub fn hello_patched() {}\n pub struct EditedWorld;\n";
    assert_eq!(
        run_ok(
            "file.apply_patch",
            serde_json::json!({ "patch_text": patch_text })
        )
        .await
        .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.move",
            serde_json::json!({ "path": "sample.rs", "to_path": "moved.rs" })
        )
        .await
        .exit_code,
        0
    );

    // Transfer ops: upload_small, upload_begin/chunk/commit, download_begin/chunk/status/abort.
    let small_bytes = b"small transfer payload";
    let small_sha = {
        use ring::digest::{digest, SHA256};
        digest(&SHA256, small_bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let up_small = run_ok(
        "file.upload_small",
        serde_json::json!({
            "path": "small.bin",
            "total_size": small_bytes.len(),
            "chunk_b64": base64::engine::general_purpose::STANDARD.encode(small_bytes),
            "content_b64": base64::engine::general_purpose::STANDARD.encode(small_bytes),
            "total_sha256": small_sha,
            "allow_overwrite": true,
        }),
    )
    .await;
    assert_eq!(up_small.exit_code, 0, "upload_small: {:?}", up_small.stderr);

    let up_begin = run_ok(
        "file.upload_begin",
        serde_json::json!({
            "path": "chunked.bin",
            "total_size": small_bytes.len(),
            "total_sha256": small_sha,
            "allow_overwrite": true,
        }),
    )
    .await;
    assert_eq!(up_begin.exit_code, 0, "upload_begin: {:?}", up_begin.stderr);
    let extract_tid = |resp: &crate::types::RemoteInvokeResponse| -> String {
        let v: serde_json::Value = serde_json::from_str(resp.stdout.as_deref().unwrap()).unwrap();
        v["upload_id"]
            .as_str()
            .or_else(|| v["download_id"].as_str())
            .or_else(|| v["transfer_id"].as_str())
            .unwrap_or_else(|| panic!("missing transfer id in {v}"))
            .to_string()
    };
    let up_tid = extract_tid(&up_begin);
    assert_eq!(
        run_ok(
            "file.upload_status",
            serde_json::json!({ "transfer_id": up_tid }),
        )
        .await
        .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.upload_chunk",
            serde_json::json!({
                "transfer_id": up_tid,
                "offset": 0,
                "transfer_offset": 0,
                "chunk_b64": base64::engine::general_purpose::STANDARD.encode(small_bytes),
            }),
        )
        .await
        .exit_code,
        0
    );
    assert_eq!(
        run_ok(
            "file.upload_commit",
            serde_json::json!({ "transfer_id": up_tid }),
        )
        .await
        .exit_code,
        0
    );

    let up_abort_begin = run_ok(
        "file.upload_begin",
        serde_json::json!({
            "path": "aborted.bin",
            "total_size": small_bytes.len(),
            "total_sha256": small_sha,
            "allow_overwrite": true,
        }),
    )
    .await;
    assert_eq!(up_abort_begin.exit_code, 0);
    let abort_tid = extract_tid(&up_abort_begin);
    assert_eq!(
        run_ok(
            "file.upload_abort",
            serde_json::json!({ "transfer_id": abort_tid }),
        )
        .await
        .exit_code,
        0
    );

    let dl_begin = run_ok(
        "file.download_begin",
        serde_json::json!({ "path": "chunked.bin" }),
    )
    .await;
    assert_eq!(
        dl_begin.exit_code, 0,
        "download_begin: {:?}",
        dl_begin.stderr
    );
    let dl_tid = extract_tid(&dl_begin);
    assert_eq!(
        run_ok(
            "file.download_chunk",
            serde_json::json!({ "transfer_id": dl_tid, "offset": 0, "transfer_offset": 0, "length": 64 }),
        )
        .await
        .exit_code,
        0
    );

    // Exercise RenameOnly / CopyOnly / ModeOnly patch policy check branches (handler rejects as unsupported).
    let ext_patch = "diff --git a/small.bin b/small2.bin\nrename from small.bin\nrename to small2.bin\ndiff --git a/small.bin b/small3.bin\ncopy from small.bin\ncopy to small3.bin\ndiff --git a/small.bin b/small.bin\nold mode 100644\nnew mode 100755\n";
    let ext_res = run_file(
        "file.apply_patch",
        FileAccessScope::ReadWrite,
        serde_json::json!({ "patch_text": ext_patch }),
    )
    .await;
    assert!(ext_res.is_err() || ext_res.as_ref().is_ok_and(|r| r.exit_code != 0));

    assert_eq!(
        run_ok("file.delete", serde_json::json!({ "path": "moved.rs" }))
            .await
            .exit_code,
        0
    );

    bifrost_storage::set_data_dir(prev_dir);
    crate::file_policy_store::invalidate_cache_pub();
    });
}

#[tokio::test]
async fn search_stream_via_service_streams_progress_results_done_and_error() {
    use crate::host::{
        RemoteHostContext, RemoteQueryBackend, RemoteSearchDone, RemoteSearchEvent,
        RemoteSearchProgress,
    };
    use crate::types::{CommandKind, RemoteCommand};
    use async_trait::async_trait;
    use bifrost_command::{CanonicalQueryCommand, SearchArgs, TrafficGetArgs, TrafficListArgs};

    struct MockSearchBackend {
        fail: bool,
    }

    #[async_trait]
    impl RemoteQueryBackend for MockSearchBackend {
        async fn list_traffic_json(&self, _args: &TrafficListArgs) -> Result<String> {
            Ok("{\"records\":[]}".to_string())
        }

        async fn get_traffic_json(&self, _args: &TrafficGetArgs) -> Result<String> {
            Ok("{\"id\":\"1\"}".to_string())
        }

        async fn search_stream(
            &self,
            _args: &SearchArgs,
            event_tx: tokio::sync::mpsc::Sender<RemoteSearchEvent>,
        ) -> Result<RemoteSearchDone> {
            let _ = event_tx
                .send(RemoteSearchEvent::Progress(RemoteSearchProgress {
                    total_searched: 10,
                    total_matched: 1,
                    next_cursor: Some(10),
                    has_more_hint: false,
                    iterations: 1,
                }))
                .await;
            let _ = event_tx
                .send(RemoteSearchEvent::ResultJson("{\"id\":\"r1\"}".to_string()))
                .await;
            if self.fail {
                return Err(BifrostError::Config("mock search error".to_string()));
            }
            Ok(RemoteSearchDone {
                total_searched: 10,
                total_matched: 1,
                next_cursor: None,
                has_more: false,
                partial_reason: None,
                search_id: "s-ok".to_string(),
            })
        }
    }

    let ok_exec = RemoteInvokeExecutor::new_with_host(
        "127.0.0.1",
        0,
        RemoteHostContext::default()
            .with_query_backend(std::sync::Arc::new(MockSearchBackend { fail: false })),
    );
    let cmd = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        query: Some(CanonicalQueryCommand::Search(SearchArgs {
            keyword: "needle".to_string(),
            ..Default::default()
        })),
        ..Default::default()
    };
    let ok_resp = ok_exec.execute(&cmd).await.expect("search ok");
    let ok_out = ok_resp.stdout.as_deref().unwrap_or("");
    assert!(ok_out.contains("event: progress"));
    assert!(ok_out.contains("event: result"));
    assert!(ok_out.contains("event: done"));

    let get_cmd = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        query: Some(CanonicalQueryCommand::TrafficGet(TrafficGetArgs {
            id: "1".to_string(),
            ..Default::default()
        })),
        ..Default::default()
    };
    assert_eq!(ok_exec.execute(&get_cmd).await.expect("get").exit_code, 0);

    let err_exec = RemoteInvokeExecutor::new_with_host(
        "127.0.0.1",
        0,
        RemoteHostContext::default()
            .with_query_backend(std::sync::Arc::new(MockSearchBackend { fail: true })),
    );
    let err_resp = err_exec.execute(&cmd).await.expect("search err frame");
    assert!(err_resp
        .stdout
        .as_deref()
        .unwrap_or("")
        .contains("event: error"));
}

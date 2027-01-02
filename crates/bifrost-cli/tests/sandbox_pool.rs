//! Run the actual CLI worker entry point, including bidirectional host callbacks.
use bifrost_automation::{policy::AutomationScope, AutomationManager};
use bifrost_sandbox::pool::{self, Lease, Mode, Workload};
use bifrost_script::*;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_bifrost");
const WAIT: Duration = Duration::from_secs(2);
const DIRECT: &str = "function FindProxyForURL(){return 'DIRECT'}";

fn bin_path() -> std::path::PathBuf {
    std::env::var_os("CARGO_BIN_EXE_bifrost")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(BIN))
}

fn lease() -> Lease {
    Lease::acquire(Workload::Pac, WAIT).unwrap()
}

fn failures() {
    let mut first = lease();
    let pid = first.pid();
    assert_ne!(pid, std::process::id());
    assert_eq!(
        Lease::acquire(Workload::Pac, Duration::from_millis(5))
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    let busy = json!({"Pac":[{"max_memory":4194304,"timeout_ms":30000},"while(true){}","",""]});
    let start = Instant::now();
    let err = first
        .call::<_, Value>(
            &busy,
            Duration::from_millis(50),
            None,
            |_, _| unreachable!(),
        )
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(first
        .call::<_, Value>(&busy, WAIT, None, |_, _| unreachable!())
        .is_err());
    drop(first);
    let mut replacement = lease();
    assert_ne!(pid, replacement.pid());
    let err = replacement
        .call::<_, Value>(&busy, WAIT, Some(Arc::new(|| true)), |_, _| unreachable!())
        .unwrap_err();
    assert!(err.to_string().contains("aborted"), "{err}");
    drop(replacement);
    let pac = PacEngine::new(PacEngineConfig {
        timeout_ms: 1000,
        ..Default::default()
    });
    assert_eq!(pac.evaluate(DIRECT, "", "").unwrap(), PacDecision::Direct);
    let mut broken = lease();
    let old = broken.pid();
    // A malformed job causes the worker to exit with an outstanding request.
    assert!(broken
        .call::<_, Value>(&json!(null), WAIT, None, |_, _| unreachable!())
        .is_err());
    drop(broken);
    for _ in 0..2 {
        let mut broken = lease();
        assert!(broken
            .call::<_, Value>(&json!(null), WAIT, None, |_, _| unreachable!())
            .is_err());
    }
    assert!(Lease::acquire(Workload::Pac, WAIT)
        .err()
        .unwrap()
        .to_string()
        .contains("backoff"));
    std::thread::sleep(Duration::from_millis(850));
    let new = lease().pid();
    assert_ne!(old, new);
    assert_eq!(pac.evaluate(DIRECT, "", "").unwrap(), PacDecision::Direct);
    assert!(pac.evaluate("not javascript!", "", "").is_err());
    assert_eq!(new, lease().pid());
    let short = PacEngine::new(PacEngineConfig {
        timeout_ms: 50,
        ..Default::default()
    });
    assert!(matches!(
        short.evaluate("while(true){}", "", ""),
        Err(ScriptError::Timeout(_))
    ));
    assert_eq!(pac.evaluate(DIRECT, "", "").unwrap(), PacDecision::Direct);
}

async fn scripts(engine: &ScriptEngine) {
    let ctx = ScriptContext {
        request_id: "id".into(),
        script_name: "test".into(),
        script_type: ScriptType::Request,
        values: Default::default(),
        matched_rules: vec![],
    };
    let mut req = RequestData::default();
    let mut res = ResponseData::default();
    let read = Arc::new(AtomicUsize::new(0));
    let count = read.clone();
    let lookup: ClientAppLookup = Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Some("test-app".into())
    });
    let pid = lease().pid();
    engine
        .save_script(
            ScriptType::Request,
            "named",
            "globalThis.secret=1;request.body=request.clientApp;",
        )
        .await
        .unwrap();
    let result = CLIENT_APP_LOOKUP
        .scope(
            lookup.clone(),
            engine.execute_request_script("named", &mut req, &ctx),
        )
        .await;
    assert!(result.success, "{result:?}");
    assert_eq!(req.body.as_deref(), Some("test-app"));
    engine
        .save_script(
            ScriptType::Response,
            "named",
            "response.body=typeof globalThis.secret;",
        )
        .await
        .unwrap();
    assert!(
        CLIENT_APP_LOOKUP
            .scope(
                lookup,
                engine.execute_response_script("named", &mut res, &ctx)
            )
            .await
            .success
    );
    assert_eq!(res.body.as_deref(), Some("undefined"));
    assert_eq!(read.load(Ordering::SeqCst), 1);
    assert_eq!(lease().pid(), pid);
    let preview = engine
        .test_script(ScriptType::Request, "throw Error('bad')", None, None, &ctx)
        .await;
    assert!(!preview.success);
    let inline = engine
        .execute_inline_rule(
            ScriptType::Response,
            "response.status=202",
            None,
            Some(&res),
            &ctx,
            None,
        )
        .await;
    assert!(inline.success, "{inline:?}");
    for kind in [ScriptType::Decode, ScriptType::Parser] {
        engine
            .save_script(
                kind,
                "bytes",
                "ctx.output={code:'ok',data:request.bodyBase64,msg:''};",
            )
            .await
            .unwrap();
        let ctx = ScriptContext {
            script_type: kind,
            ..ctx.clone()
        };
        let (out, _) = if kind == ScriptType::Decode {
            engine
                .execute_decode_script("bytes", "request", &req, &[0xff], &res, b"", &ctx)
                .await
        } else {
            engine
                .execute_parser_script("bytes", "request", &req, &[0xff], &res, b"", &ctx)
                .await
        }
        .unwrap();
        assert_eq!(out.data, "/w==");
    }
    let stream=engine.create_response_stream_worker("sse",Some("stream.mode='transform';let n=0;stream.onEvent=()=>String(++n);stream.onEnd=()=>String(n);"),&res,&ctx).await.unwrap();
    for n in 1..=2 {
        let step = stream
            .event(StreamScriptEvent {
                data: "x".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(step.outputs, vec![StreamScriptOutput::Raw(n.to_string())]);
    }
    assert_eq!(
        stream.end().await.unwrap().outputs,
        vec![StreamScriptOutput::Raw("2".into())]
    );
}

async fn repl(mgr: &AutomationManager) {
    use AutomationScope::{None, Observe};
    let eval = |code: &str| {
        let args = json!({"session_id":"pool","code":code});
        async move { mgr.execute_repl(&args, None, Observe).await.unwrap()["value"].clone() }
    };
    assert_eq!(eval("globalThis.n=41; n").await, 41);
    assert_eq!(eval("++n").await, 42);
    let denied = eval("__bifrost_proxy_api('devtools','eval','{}')").await;
    assert!(denied.as_str().unwrap().contains("control"), "{denied}");
    let unknown = eval("__bifrost_proxy_api('invalid','run','{}')").await;
    assert!(unknown.as_str().unwrap().contains("scope"));
    let calls = eval(
        r#"await Promise.all([
        __bifrost_computer_async('apps','{}'),
        __bifrost_browser_async('unknown','{}'),
        __bifrost_proxy_api_async('traffic','unknown','{}')
    ])"#,
    )
    .await;
    assert_eq!(calls.as_array().unwrap().len(), 3);
    assert!(
        calls.as_array().unwrap().iter().all(Value::is_string),
        "{calls}"
    );
    assert!(mgr
        .execute_repl(
            &json!({"session_id":"pool","code":"throw Error('oops')"}),
            None,
            Observe
        )
        .await
        .is_err());
    assert!(mgr
        .execute_repl(
            &json!({"session_id":"pool","code":"while(true){}","timeout_ms":150}),
            None,
            Observe
        )
        .await
        .is_err());
    mgr.execute_repl(&json!({"session_id":"pool","close":true}), None, Observe)
        .await
        .unwrap();
    assert_eq!(eval("typeof n").await, "undefined");
    let args = json!({"session_id":"pool","code":"while(true){}","timeout_ms":10000});
    let start = Instant::now();
    let (closed, ()) = tokio::join!(mgr.execute_repl(&args, None, Observe), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        mgr.execute_repl(&json!({"session_id":"pool","close":true}), None, Observe)
            .await
            .unwrap();
    });
    assert!(closed.is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(eval("1+2").await, 3);
    let (result, ()) = tokio::join!(mgr.execute_repl(&args, None, Observe), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        mgr.trigger_abort("test");
    });
    assert!(result.unwrap_err().to_string().contains("abort"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_pool_real_workers() {
    assert!(pool::configure(bin_path(), Mode::Process, 0).is_err());
    pool::configure(bin_path(), Mode::Process, 1).unwrap();
    assert!(pool::configure(bin_path(), Mode::Process, 1).is_err());
    let dir = tempfile::tempdir().unwrap();
    let engine = ScriptEngine::new(ScriptEngineConfig {
        scripts_dir: dir.path().to_owned(),
        ..Default::default()
    });
    engine.init().await.unwrap();
    failures();
    scripts(&engine).await;
    let short = ScriptEngine::new(ScriptEngineConfig {
        scripts_dir: dir.path().to_owned(),
        timeout_ms: 200,
        ..Default::default()
    });
    let ctx = ScriptContext {
        request_id: "slow".into(),
        script_name: "named".into(),
        script_type: ScriptType::Request,
        values: Default::default(),
        matched_rules: vec![],
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let rx = std::sync::Mutex::new(rx);
    let lookup: ClientAppLookup = Arc::new(move || {
        let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(6));
        Option::None
    });
    let start = Instant::now();
    let result = CLIENT_APP_LOOKUP
        .scope(
            lookup,
            short.execute_request_script("named", &mut RequestData::default(), &ctx),
        )
        .await;
    assert!(result.error.unwrap().contains("timeout"));
    assert!(start.elapsed() < Duration::from_secs(5));
    tx.send(()).unwrap();
    assert!(
        engine
            .execute_request_script("named", &mut RequestData::default(), &ctx)
            .await
            .success
    );
    repl(&AutomationManager::new(dir.path().to_owned(), None)).await;
}

#[test]
fn sandbox_pool_rejects_invalid_settings() {
    for (key, val) in [
        ("BIFROST_SANDBOX_MODE", "unknown"),
        ("BIFROST_SANDBOX_WORKERS", "33"),
        ("BIFROST_SANDBOX_WORKERS", "many"),
    ] {
        let output = std::process::Command::new(bin_path())
            .env_remove("BIFROST_SANDBOX_MODE")
            .env(key, val)
            .arg("--version")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid sandbox configuration"));
    }
}

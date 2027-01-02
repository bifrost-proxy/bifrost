//! Use a dedicated test executable to give the process-wide pool a one-worker budget.
use bifrost_sandbox::pool::{self, Lease, Mode, Workload};
use bifrost_script::{PacDecision, PacEngine, PacEngineConfig};
use std::process::Command;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_bifrost");
const WAIT: Duration = Duration::from_secs(1);

fn bin_path() -> std::path::PathBuf {
    std::env::var_os("CARGO_BIN_EXE_bifrost")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(BIN))
}

#[test]
fn shared_budget_and_early_retirement() {
    if std::env::var_os("BIFROST_BUDGET_TEST_CHILD").is_none() {
        for invalid in ["31", "16385", "x"] {
            let out = Command::new(bin_path())
                .args(["--version"])
                .env("BIFROST_SANDBOX_MEMORY_MB", invalid)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&out.stderr).contains("BIFROST_SANDBOX_MEMORY_MB"));
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .env("BIFROST_BUDGET_TEST_CHILD", "1")
            .env("BIFROST_SANDBOX_MEMORY_MB", "32")
            .arg("--exact")
            .arg("shared_budget_and_early_retirement")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    pool::configure(bin_path(), Mode::Process, 8).unwrap();
    let held = Lease::acquire(Workload::Rule, WAIT).unwrap();
    for job in [
        Workload::Stream,
        Workload::Repl,
        Workload::Decode,
        Workload::Parser,
        Workload::Preview,
    ] {
        let err = Lease::acquire(job, Duration::from_millis(5)).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        assert!(err.to_string().contains("memory budget"));
    }
    let old = held.pid();
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| Lease::acquire(Workload::Rule, WAIT).unwrap().pid());
        std::thread::sleep(Duration::from_millis(40));
        drop(held);
        assert_eq!(old, waiter.join().unwrap());
    });
    // An idle stateless worker should make way for a pinned stream.
    let stream = Lease::acquire(Workload::Stream, WAIT).unwrap();
    assert_ne!(old, stream.pid());
    drop(stream);
    let before = Lease::acquire(Workload::Pac, WAIT).unwrap().pid();
    let engine = PacEngine::new(PacEngineConfig {
        timeout_ms: 2000,
        max_memory: 32 * 1024 * 1024,
    });
    let script = "function FindProxyForURL(url) {
        return url.length === 4194304 ? 'DIRECT' : 'PROXY localhost:1234';
    }";
    assert_eq!(
        engine
            .evaluate(script, &"a".repeat(4 * 1024 * 1024), "localhost")
            .unwrap(),
        PacDecision::Direct
    );
    let after = Lease::acquire(Workload::Rule, WAIT).unwrap().pid();
    assert_ne!(before, after);
    assert_eq!(after, Lease::acquire(Workload::Decode, WAIT).unwrap().pid());
}

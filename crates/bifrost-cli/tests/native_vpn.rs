#![cfg(unix)]

// Run against the CLI built by Cargo. The Python fixture uses only disposable
// loopback listeners and its own profiles. It never opens a system adapter.
#[test]
fn native_vpn_import_probe_and_policy_preview() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::process::Command::new("python3")
        .arg(root.join("e2e-tests/tests/test_native_vpn.py"))
        .current_dir(&root)
        .env("BIFROST_BIN", env!("CARGO_BIN_EXE_bifrost"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("BIFROST_VPN_TEST_BIN")
        .output()
        .expect("start the native VPN interoperability test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "native VPN interoperability failed: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout.matches("PASS authenticated policy feeds").count(), 4);
    assert!(stdout.contains("PASS bidirectional full grant"), "{stdout}");
}

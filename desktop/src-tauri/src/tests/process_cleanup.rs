use super::*;

#[cfg(unix)]
#[test]
fn child_wait_timeout_terminates_stuck_process() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 5"])
        .spawn()
        .expect("spawn stuck child");
    let started_at = Instant::now();
    let error = wait_for_child_exit(&mut child, Duration::from_millis(100))
        .expect_err("stuck child should time out");

    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(started_at.elapsed() < Duration::from_secs(2));
    assert!(child.try_wait().expect("poll killed child").is_some());
}

#[cfg(unix)]
#[test]
fn desktop_quit_waits_for_successful_backend_stop_helper() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 0.05; exit 0"])
        .spawn()
        .expect("spawn successful stop helper");

    wait_for_backend_stop_helper(&mut child, Duration::from_secs(1))
        .expect("successful stop helper must allow Desktop exit");
}

#[cfg(unix)]
#[test]
fn desktop_quit_rejects_failed_backend_stop_helper() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 23"])
        .spawn()
        .expect("spawn failed stop helper");

    let error = wait_for_backend_stop_helper(&mut child, Duration::from_secs(1))
        .expect_err("failed stop helper must keep Desktop alive");
    assert!(error.to_string().contains("status"));
}

#[test]
fn failed_child_cleanup_is_idempotent_after_exit() {
    #[cfg(windows)]
    let mut child = Command::new("cmd").args(["/C", "exit 7"]).spawn().unwrap();
    #[cfg(not(windows))]
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 7"])
        .spawn()
        .unwrap();
    let original = child.wait().unwrap();
    let cleaned = super::super::kill_child_and_wait(&mut child, Duration::from_secs(1)).unwrap();
    assert_eq!(cleaned.code(), original.code());
    super::super::terminate_child(child).expect("already-reaped child needs no further cleanup");
}

#[test]
fn failed_child_cleanup_stops_a_live_child() {
    #[cfg(windows)]
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let status = super::super::kill_child_and_wait(&mut child, Duration::from_secs(2)).unwrap();
    assert!(!status.success());
    assert!(child.try_wait().unwrap().is_some());
}

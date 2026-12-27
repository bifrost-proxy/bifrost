//! Offline operator entry point. Never issues forced lease revoke/delete.
//! The caller supplies a separate mTLS/RBAC identity and authoritative
//! sanitized export; no production admin HTTP endpoint is exposed.
#[cfg(target_os = "linux")]
#[path = "../src/proxy/encrypted/tunnels/wireguard/private_network/ha_operator.rs"]
mod operator;
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match operator::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("Private HA is supported on Linux only.");
    std::process::ExitCode::FAILURE
}

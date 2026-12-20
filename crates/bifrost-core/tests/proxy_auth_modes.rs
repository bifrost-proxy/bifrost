//! Main listener policy only. Encrypted listeners have their own credentials.
use bifrost_core::access_control::{
    AccessControlConfig, AccessDecision, AccessMode, ClientAccessControl, ProxyAuthRateLimiter,
    UserPassAccountConfig, UserPassAuthConfig,
};
use std::net::IpAddr;

fn account(name: &str, password: &str) -> UserPassAccountConfig {
    UserPassAccountConfig {
        username: name.into(),
        password: Some(password.into()),
        enabled: true,
    }
}

#[test]
fn main_listener_auth_toggle_preserves_lan_and_source_policy() {
    for mode in [AccessMode::Whitelist, AccessMode::Interactive] {
        let mut control = ClientAccessControl::new(AccessControlConfig {
            mode,
            whitelist: vec!["192.0.2.8".into()],
            allow_lan: true,
            userpass: None,
        });
        let lan: IpAddr = "192.168.1.12".parse().unwrap();
        let outside: IpAddr = "203.0.113.1".parse().unwrap();
        let unlisted = |ip| match mode {
            AccessMode::Interactive => AccessDecision::Prompt(ip),
            _ => AccessDecision::Deny,
        };
        // Keep the strict preference even when the master switch is off.
        for (enabled, strict) in [(false, true), (true, false), (true, true), (false, true)] {
            let before = control.generation();
            control.set_userpass_config(Some(UserPassAuthConfig {
                enabled,
                loopback_requires_auth: strict,
                accounts: vec![account("phone", "phone-fixture")],
            }));
            assert!(control.generation() > before);
            for addr in ["127.0.0.1", "::1", "192.168.1.12", "fd00::2", "192.0.2.8"] {
                let decision = control.check_access(&addr.parse().unwrap());
                assert_eq!(decision, AccessDecision::Allow, "{mode:?} {addr}");
                assert_eq!(
                    control.should_defer_userpass(&decision),
                    enabled && strict,
                    "{mode:?} {addr} enabled={enabled} strict={strict}"
                );
            }
            let decision = control.check_access(&outside);
            assert_eq!(decision, unlisted(outside));
            assert_eq!(control.should_defer_userpass(&decision), enabled);
        }
        control.set_allow_lan(false);
        assert_eq!(control.check_access(&lan), unlisted(lan));
        assert_eq!(
            control.check_access(&"192.0.2.8".parse().unwrap()),
            AccessDecision::Allow
        );
    }
}

#[test]
fn rotating_and_retiring_one_account_preserves_the_other_and_redacts_status() {
    let control = ClientAccessControl::default();
    let mut config = UserPassAuthConfig {
        enabled: true,
        accounts: vec![
            account("phone", "first-fixture"),
            account("tablet", "tablet-fixture"),
        ],
        loopback_requires_auth: true,
    };
    control.set_userpass_config(Some(config.clone()));
    assert_eq!(
        control.verify_userpass("phone", "first-fixture").as_deref(),
        Some("phone")
    );
    control.record_userpass_success("phone", 100);
    control.record_userpass_success("tablet", 200);
    config.accounts[0] = account("phone", "rotated-fixture");
    control.set_userpass_config(Some(config.clone()));
    assert_eq!(control.verify_userpass("phone", "first-fixture"), None);
    assert_eq!(
        control
            .verify_userpass("phone", "rotated-fixture")
            .as_deref(),
        Some("phone")
    );
    config.accounts[0].enabled = false;
    control.set_userpass_config(Some(config.clone()));
    assert_eq!(control.verify_userpass("phone", "rotated-fixture"), None);
    let status = serde_json::to_value(control.userpass_status()).unwrap();
    assert_eq!(
        status["accounts"],
        serde_json::json!([
            {"username":"phone","enabled":false,"has_password":true,"last_connected_at":100},
            {"username":"tablet","enabled":true,"has_password":true,"last_connected_at":200}
        ])
    );
    config.accounts.remove(0);
    control.set_userpass_config(Some(config));
    assert_eq!(
        control
            .verify_userpass("tablet", "tablet-fixture")
            .as_deref(),
        Some("tablet")
    );
    let history = control.userpass_last_connected_at();
    assert_eq!(history.len(), 1);
    assert_eq!(history["tablet"], 200);
}

#[test]
fn concurrent_auth_accounting_and_reset_are_per_source() {
    let limiter = ProxyAuthRateLimiter::new();
    let first = "192.0.2.7".parse().unwrap();
    let second = "2001:db8::2".parse().unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                limiter.record_failure(first);
                limiter.record_failure(second);
            });
        }
    });
    assert_eq!(limiter.failure_count(&first), 4);
    limiter.record_success(&first);
    assert_eq!(limiter.failure_count(&first), 0);
    assert_eq!(limiter.failure_count(&second), 4);
}

#[test]
fn late_success_cannot_move_the_displayed_time_backwards() {
    let control = ClientAccessControl::new(AccessControlConfig {
        userpass: Some(UserPassAuthConfig {
            enabled: true,
            accounts: vec![account("phone", "phone-fixture")],
            loopback_requires_auth: true,
        }),
        ..Default::default()
    });
    for second in [100, 100, 102, 101] {
        control.record_userpass_success("phone", second);
    }
    assert_eq!(
        control.userpass_status().accounts[0].last_connected_at,
        Some(102)
    );
}

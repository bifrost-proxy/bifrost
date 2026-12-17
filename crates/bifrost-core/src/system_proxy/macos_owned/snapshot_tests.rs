use super::inventory::{Observation, Settings};
use super::*;

pub(super) struct SnapshotBackend {
    pub inventory: Inventory,
    pub snapshots: usize,
    pub writes: usize,
    fail_at_snapshot: Option<usize>,
    write_reply: &'static str,
}

pub(super) fn protocol(host: &str, port: u16) -> Protocol {
    Protocol {
        enabled: false,
        host: host.into(),
        port,
        authenticated: false,
    }
}

pub(super) fn fixture(count: usize) -> SnapshotBackend {
    SnapshotBackend {
        inventory: Inventory {
            services: (0..count)
                .map(|n| Observation {
                    id: Some(format!("service-{n}")),
                    name: format!("Wi-Fi 网络 {n}"),
                    enabled: true,
                    protected: false,
                    competing: false,
                    settings: Some(Settings {
                        http: protocol("corp-http", 8123),
                        https: protocol("", 0),
                        bypass: vec![format!("*.corp-{n}")],
                    }),
                })
                .collect(),
            all_ids: (0..count).map(|n| format!("service-{n}")).collect(),
        },
        snapshots: 0,
        writes: 0,
        fail_at_snapshot: None,
        write_reply: "cancel",
    }
}

impl Backend for SnapshotBackend {
    fn services(&mut self) -> Result<Vec<Service>> {
        panic!("unexpected list command")
    }
    fn inventory(&mut self) -> Result<Inventory> {
        self.snapshots += 1;
        if self.fail_at_snapshot == Some(self.snapshots) {
            return Err(BifrostError::Config(
                "RequiresAdmin: networksetup No enabled macOS network services".into(),
            ));
        }
        self.inventory.validate_native()?;
        Ok(self.inventory.clone())
    }
    fn read(&mut self, _: &str, _: Field) -> Result<Value> {
        panic!("unexpected field command")
    }
    fn write(&mut self, _: &str, _: &Operation) -> Result<()> {
        self.writes += 1;
        if matches!(self.write_reply, "denied_after" | "readback_lost") {
            let http = &mut self.inventory.services[0].settings.as_mut().unwrap().http;
            *http = protocol("127.0.0.1", 18880);
            http.enabled = true;
        }
        let message = match self.write_reply {
            "cancel" => "UserCancelled: User cancelled authorization",
            "denied" | "denied_after" => {
                "RequiresAdmin: networksetup failed (code Some(1)): not authorized"
            }
            "timeout" => "networksetup command timed out after 100ms",
            "unknown" => "unknown status RequiresAdmin: private",
            "readback_lost" | "ignored" => return Ok(()),
            _ => unreachable!(),
        };
        Err(BifrostError::Config(message.into()))
    }
}

pub(super) fn journal(os: &mut impl Backend) -> ManagedProxyState {
    let original = ProxyBackup {
        enable: false,
        host: "corp-http".into(),
        port: 8123,
        bypass: String::new(),
    };
    ManagedProxyState {
        schema_version: 3,
        generation: "stable".into(),
        original,
        target: ProxyBackup {
            enable: true,
            host: "127.0.0.1".into(),
            port: 18880,
            bypass: "localhost,::1".into(),
        },
        applied: false,
        phase: Some(ManagedSystemProxyPhase::Suspended),
        authorization_suppressed: false,
        macos_services: capture(os).unwrap(),
    }
}

#[test]
fn every_capture_and_verification_is_one_fresh_snapshot_regardless_of_size() {
    for count in [1, 4, 12, 24] {
        let mut os = fixture(count);
        let mut state = journal(&mut os);
        assert_eq!(state.macos_services.len(), count);
        assert_eq!(os.snapshots, 1);
        let serialized = serde_json::to_vec(&state).unwrap();
        for step in 1..=30 {
            assert!(observed_owned(&state, &mut os).unwrap());
            assert_eq!(os.snapshots, 1 + step);
        }
        assert_eq!(serde_json::to_vec(&state).unwrap(), serialized);
        os.inventory.services[0].name = "Renamed".into();
        assert!(observed_owned(&state, &mut os).unwrap());
        refresh_explicit_acquisition(&mut state, &mut os).unwrap();
        assert_eq!(state.macos_services.len(), count);
        assert_eq!(state.macos_services[0].name, "Renamed");
        assert_eq!(
            legacy_journal(&mut os, &state.target).unwrap()[0]
                .service_id
                .as_deref(),
            Some("service-0")
        );
        os.inventory.services[0]
            .settings
            .as_mut()
            .unwrap()
            .bypass
            .clear();
        assert!(!observed_owned(&state, &mut os).unwrap());
        assert_eq!(os.writes, 0);
    }
}

#[test]
fn location_switch_is_not_deletion_and_reused_names_are_never_adopted() {
    let mut os = fixture(2);
    let mut state = journal(&mut os);
    let old = os.inventory.services[0].clone();
    os.inventory.services[0].id = Some("new".into());
    os.inventory.all_ids.push("new".into());
    assert!(!observed_owned(&state, &mut os).unwrap());
    assert!(transition(&mut state, &mut os, Intent::Suspend, |_| Ok(())).is_err());
    assert!(!state.macos_services[0].fields[0].relinquished);
    os.inventory.all_ids.remove(0);
    let result = transition(&mut state, &mut os, Intent::Suspend, |_| Ok(())).unwrap();
    assert!(result.ownership_changed);
    assert!(state.macos_services[0]
        .fields
        .iter()
        .all(|f| f.relinquished));
    assert!(observed_owned(&state, &mut os).unwrap());
    assert_eq!(os.writes, 0);
    assert!(inventory::live(&mut os, &old, Field::Http).is_err());
    let restored: ServiceOwnership =
        serde_json::from_str(r#"{"name":"Wi-Fi","fields":[]}"#).unwrap();
    assert!(restored.matches(Some("old"), "Wi-Fi"));
    assert!(!restored.matches(Some("old"), "Renamed"));
}

#[test]
fn protected_missing_disabled_and_malformed_entries_never_authorize_a_write() {
    let mut os = fixture(3);
    let mut state = journal(&mut os);
    os.inventory.services[1].enabled = false;
    os.inventory.services[0].protected = true;
    os.inventory.services[0].settings = None;
    assert_eq!(capture(&mut os).unwrap().len(), 1);
    assert_eq!(os.inventory.clone().readable().count(), 2);
    assert!(os.inventory.services[0]
        .clone()
        .read(&mut os, Field::Http)
        .is_err());
    assert!(!observed_owned(&state, &mut os).unwrap());
    assert!(transition(&mut state, &mut os, Intent::Restore, |_| Ok(())).is_err());
    assert_eq!(os.writes, 0);
    os.inventory.services[0].protected = false;
    assert!(os.inventory.validate_native().is_err());
    let clean = fixture(2).inventory;
    for id in ["", ".", "..", "other/service", "bad\0id"] {
        let mut invalid = clean.clone();
        invalid.all_ids.push(id.into());
        assert!(invalid.validate_native().is_err());
    }
    let mut invalid = clean.clone();
    invalid.services[0]
        .settings
        .as_mut()
        .unwrap()
        .https
        .authenticated = true;
    // A credential hint protects only its protocol and shared bypass
    // during rollback, not a previously-owned sibling.
    invalid.validate_native().unwrap();
    invalid.services[0].protected = true;
    invalid.validate_native().unwrap();
    invalid.services[1].name.clone_from(&clean.services[0].name);
    assert!(invalid.validate_native().is_err());
    let name = Service {
        name: "Wi-Fi".into(),
        enabled: true,
    };
    assert!(Inventory::from_names(vec![name.clone(), name]).is_err());
    assert!(fixture(0).inventory.validate_native().is_err());
}

#[test]
fn protected_enabled_corporate_proxy_vetoes_unattended_acquisition() {
    let mut os = fixture(2);
    let corp = &mut os.inventory.services[1];
    let proxy = &mut corp.settings.as_mut().unwrap().http;
    proxy.enabled = true;
    proxy.authenticated = true;
    assert!(capture_for_acquisition(&mut os, true).unwrap().is_none());
    assert_eq!(os.snapshots, 1);
    assert_eq!(capture(&mut os).unwrap().len(), 1);
    os.inventory.services[1].enabled = false;
    assert!(capture_for_acquisition(&mut os, true).unwrap().is_some());
}

#[test]
fn failure_between_durable_intent_and_legacy_dispatch_cannot_claim_an_external_write() {
    let mut os = fixture(1);
    let mut state = journal(&mut os);
    state.macos_services[0].fields.truncate(1);
    // Initial operation snapshot, field refresh, then post-fsync guard.
    os.fail_at_snapshot = Some(os.snapshots + 3);
    let mut durable = state.clone();
    assert!(transition(&mut state, &mut os, Intent::Apply, |s| {
        durable = s.clone();
        Ok(())
    })
    .is_err());
    assert!(durable.macos_services[0].fields[0].pending.is_none());
    assert_eq!(os.writes, 0);
    let mut external = protocol(&state.target.host, state.target.port);
    external.enabled = true;
    os.inventory.services[0].settings.as_mut().unwrap().http = external;
    let result = transition(&mut durable, &mut os, Intent::Restore, |_| Ok(())).unwrap();
    assert!(result.ownership_changed);
    assert!(durable.macos_services[0].fields[0].relinquished);
    assert_eq!(os.writes, 0);
}

#[test]
fn legacy_guard_checks_sibling_authentication_without_losing_rollback() {
    let mut os = fixture(1);
    let before = os.inventory.services[0].clone();
    os.inventory.services[0]
        .settings
        .as_mut()
        .unwrap()
        .http
        .authenticated = true;
    assert!(inventory::live(&mut os, &before, Field::Https).is_err());
    let next = os.inventory.services[0].clone();
    assert!(inventory::live(&mut os, &next, Field::Https).is_ok());
    assert!(inventory::live(&mut os, &next, Field::Http).is_err());
    assert!(inventory::live(&mut os, &next, Field::Bypass).is_err());
}

#[test]
fn unknown_legacy_write_stops_immediately_and_cannot_request_privilege_retry() {
    for mode in [
        "denied_after",
        "timeout",
        "unknown",
        "readback_lost",
        "ignored",
        "denied",
        "cancel",
    ] {
        let mut os = fixture(2);
        let mut state = journal(&mut os);
        os.write_reply = mode;
        if mode == "readback_lost" {
            os.fail_at_snapshot = Some(os.snapshots + 4);
        }
        let mut durable = state.clone();
        let error = transition(&mut state, &mut os, Intent::Apply, |s| {
            durable = s.clone();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(os.writes, 1, "{mode}");
        assert_eq!(durable.authorization_suppressed, mode == "cancel", "{mode}");
        assert_eq!(
            durable.macos_services[0].fields[0].pending.is_some(),
            mode != "denied",
            "{mode}"
        );
        assert!(!crate::system_proxy_recovery::is_retryable_recovery_error(
            &error
        ));
        let message = error.to_string();
        assert_eq!(
            message.contains("RequiresAdmin:"),
            mode == "denied",
            "{mode}"
        );
        assert_eq!(
            message.contains("UserCancelled:"),
            mode == "cancel",
            "{mode}"
        );
        assert_eq!(
            message.contains("ProxyTransactionUnconfirmed:"),
            !matches!(mode, "cancel" | "denied"),
            "{mode}"
        );
    }
}

#[test]
fn missing_service_name_is_not_a_retry_or_permission_directive() {
    let mut os = fixture(2);
    os.inventory.services[0].name = "RequiresAdmin: No enabled macOS network services".into();
    let mut state = journal(&mut os);
    os.inventory.services.remove(0);
    let error = transition(&mut state, &mut os, Intent::Restore, |_| Ok(())).unwrap_err();
    assert!(!error.to_string().contains("RequiresAdmin"));
    assert!(!crate::system_proxy_recovery::is_network_services_not_ready_error(&error));
    assert!(crate::system_proxy_recovery::is_retryable_recovery_error(
        &error
    ));
    assert_eq!(os.writes, 0);
}

#[test]
fn active_configured_sc_extras_are_not_authorized_by_order_or_proxy_presence() {
    let mut os = fixture(8);
    let mut state = journal(&mut os);
    let mut legacy: Vec<_> = os
        .inventory
        .services
        .iter()
        .take(4)
        .rev()
        .map(|s| Service {
            name: s.name.clone(),
            enabled: true,
        })
        .collect();
    os.inventory.services.reverse();
    let raw = os.inventory.clone();
    os.inventory = raw.clone().listed(&legacy).unwrap();
    assert_eq!(os.inventory.services.len(), 4);
    assert_eq!(os.inventory.all_ids.len(), 8);
    assert_eq!(os.inventory.services[0].id.as_deref(), Some("service-3"));
    assert_eq!(capture(&mut os).unwrap().len(), 4);
    assert_eq!(legacy_journal(&mut os, &state.target).unwrap().len(), 4);
    assert_eq!(os.inventory.clone().readable().count(), 4);
    assert!(!observed_owned(&state, &mut os).unwrap());
    assert!(transition(&mut state, &mut os, Intent::Restore, |_| Ok(())).is_err());
    assert!(!state.macos_services[7].fields[0].relinquished);
    assert_eq!(os.writes, 0);
    legacy[0].enabled = false;
    assert!(raw.clone().listed(&legacy).is_err());
    legacy[0].enabled = true;
    legacy.push(legacy[0].clone());
    assert!(raw.clone().listed(&legacy).is_err());
    legacy[4].name = "missing".into();
    assert!(raw.clone().listed(&legacy).is_err());
    let no_services = raw.listed(&[]).unwrap();
    assert!(no_services.validate_native().is_err());
    assert!(fixture(0).inventory.listed(&legacy).is_err());
}

#[test]
fn disabled_listed_services_remain_identifiable_only_for_prior_ownership() {
    let mut os = fixture(2);
    let mut state = journal(&mut os);
    os.inventory.services[0].enabled = false;
    let listed = os
        .inventory
        .services
        .iter()
        .map(|s| Service {
            name: s.name.clone(),
            enabled: s.enabled,
        })
        .collect::<Vec<_>>();
    os.inventory = os.inventory.listed(&listed).unwrap();
    assert_eq!(capture(&mut os).unwrap().len(), 1);
    assert!(transition(&mut state, &mut os, Intent::Restore, |_| Ok(())).is_ok());
    assert_eq!(os.writes, 0);
}

#[test]
fn a_legacy_command_must_recheck_membership_after_the_fsync() {
    struct VisibilityRace(SnapshotBackend);
    impl Backend for VisibilityRace {
        fn inventory(&mut self) -> Result<Inventory> {
            self.0.snapshots += 1;
            let raw = self.0.inventory.clone();
            if self.0.snapshots < 3 {
                return Ok(raw);
            }
            let service = &raw.services[1];
            let visible = Service {
                name: service.name.clone(),
                enabled: true,
            };
            raw.listed(&[visible])
        }
        fn guard_inventory(&mut self, _: &str) -> Result<Inventory> {
            Ok(self.0.inventory.clone())
        }
        fn services(&mut self) -> Result<Vec<Service>> {
            unreachable!()
        }
        fn read(&mut self, _: &str, _: Field) -> Result<Value> {
            unreachable!()
        }
        fn write(&mut self, _: &str, _: &Operation) -> Result<()> {
            panic!("service now hidden from the legacy setter")
        }
    }
    let mut os = VisibilityRace(fixture(2));
    let mut state = journal(&mut os);
    state.macos_services.truncate(1);
    state.macos_services[0].fields.truncate(1);
    assert!(transition(&mut state, &mut os, Intent::Apply, |_| Ok(())).is_err());
    assert_eq!(os.0.snapshots, 3);
    assert!(state.macos_services[0].fields[0].pending.is_none());
}

#[test]
fn skip_hidden_dictionaries_before_read_and_disallow_guard_redirection() {
    use super::inventory::Selection;
    let mut raw = fixture(8).inventory;
    let names: Vec<_> = raw
        .services
        .iter()
        .take(4)
        .map(|s| Service {
            name: s.name.clone(),
            enabled: true,
        })
        .collect();
    let only = Selection::Guard("service-2".into());
    let listed = Selection::Listed(names);
    for excluded in &mut raw.services[4..] {
        excluded.settings = None; // an invalid shape if decoded
    }
    assert!(raw.validate_native().is_err());
    for (scope, count) in [(&listed, 4), (&only, 1)] {
        let mut snapshot = raw.clone();
        snapshot
            .services
            .retain(|s| scope.includes(s.id.as_deref().unwrap(), &s.name));
        let selected = scope.finish(snapshot).unwrap();
        selected.validate_native().unwrap();
        assert_eq!(selected.services.len(), count);
        assert_eq!(selected.all_ids.len(), 8);
    }
    assert!(only.finish(raw).is_err());
    assert!(only.finish(fixture(1).inventory).is_err());
}

use super::super::snapshot_tests::{fixture, journal, protocol};
use super::*;

#[derive(Default)]
struct Counters {
    dispatches: usize,
    staged: usize,
    commits: usize,
    applies: usize,
    locks: usize,
    unlocks: usize,
}

struct Adapter {
    disk: Inventory,
    staged: Option<Inventory>,
    calls: Counters,
    fail: &'static str,
    direct: bool,
    synced: bool,
}

fn injected() -> BifrostError {
    BifrostError::Config(
        "RequiresAdmin: networksetup No enabled macOS network services UserCancelled: private"
            .into(),
    )
}

impl Adapter {
    fn new(count: usize) -> Self {
        Self {
            disk: fixture(count).inventory,
            staged: None,
            calls: Counters::default(),
            fail: "",
            direct: true,
            synced: false,
        }
    }

    fn cycle(&mut self, state: &mut ManagedProxyState, intent: Intent) -> Result<TransitionResult> {
        super::super::transition(state, self, intent, |_| Ok(()))
    }

    fn inventory(&self) -> Result<Inventory> {
        if self.fail == "wake" {
            fixture(0).inventory.validate_native()?;
        }
        Ok(self.disk.clone())
    }
}

impl Backend for Adapter {
    fn requires_authorization(&self) -> bool {
        !self.direct
    }
    fn supports_batch(&self) -> bool {
        self.direct
    }
    fn services(&mut self) -> Result<Vec<Service>> {
        panic!("unexpected name lookup")
    }
    fn read(&mut self, _: &str, _: Field) -> Result<Value> {
        panic!("unexpected field lookup")
    }
    fn write(&mut self, _: &str, _: &Operation) -> Result<()> {
        panic!("unexpected fallback")
    }
    fn inventory(&mut self) -> Result<Inventory> {
        Adapter::inventory(self)
    }
    fn commit_batch(&mut self, batch: &Batch) -> Outcome {
        self.calls.dispatches += 1;
        let first = &mut self.disk.services[0];
        match self.fail {
            "not_started" => {
                first.settings = Some(batch.patches[0].desired.clone());
                return Outcome::Rejected;
            }
            "claim" => first.settings = Some(batch.patches[0].desired.clone()),
            "auth" => first.protected = true,
            "disabled" => first.enabled = false,
            "unlisted" => {
                let listed = self
                    .disk
                    .services
                    .iter()
                    .skip(1)
                    .map(|s| Service {
                        name: s.name.clone(),
                        enabled: s.enabled,
                    })
                    .collect::<Vec<_>>();
                self.disk = self.disk.clone().listed(&listed).unwrap();
            }
            "pac" => first.competing = true,
            "other_id" => first.id = Some("replacement".into()),
            "rename" => first.name = "USB renamed".into(),
            "roster_timeout" => return Outcome::RosterTimeout,
            "timeout" => return Outcome::Uncertain,
            _ => {}
        }
        let status = batch.execute(self);
        if self.fail == "lost" {
            return Outcome::Uncertain;
        }
        status
    }
}

impl Transaction for Adapter {
    fn lock(&mut self) -> Result<()> {
        self.calls.locks += 1;
        self.synced = false;
        if self.fail == "lock" {
            return Err(injected());
        }
        self.staged = Some(self.disk.clone());
        Ok(())
    }

    fn inventory(&mut self) -> Result<Inventory> {
        assert!(self.staged.is_some());
        if self.fail == "read" || self.synced && self.fail == "readback" {
            return Err(injected());
        }
        Adapter::inventory(self)
    }

    fn stage(&mut self, patch: &Patch) -> Result<()> {
        self.calls.staged += 1;
        if self.fail == "stage" && self.calls.staged == 2 {
            return Err(injected());
        }
        let service = self
            .staged
            .as_mut()
            .unwrap()
            .services
            .iter_mut()
            .find(|s| s.id.as_ref() == Some(&patch.id))
            .unwrap();
        assert_eq!(service.settings.as_ref(), Some(&patch.expected));
        service.settings = Some(patch.desired.clone());
        Ok(())
    }

    fn check_deadline(&self) -> Result<()> {
        if self.fail == "deadline" {
            return Err(injected());
        }
        Ok(())
    }
    fn commit(&mut self) -> Result<()> {
        self.calls.commits += 1;
        if self.fail == "before" {
            return Err(injected());
        }
        self.disk = self.staged.clone().unwrap();
        if self.fail == "after" {
            return Err(injected());
        }
        Ok(())
    }

    fn apply(&mut self) -> Result<()> {
        self.calls.applies += 1;
        if self.fail == "apply" {
            return Err(injected());
        }
        Ok(())
    }

    fn synchronize(&mut self) {
        self.synced = true;
        if self.fail == "drift" {
            self.disk.services[0].settings.as_mut().unwrap().http = protocol("other", 1234);
        }
    }

    fn unlock(&mut self) -> Result<()> {
        assert!(self.staged.take().is_some());
        self.calls.unlocks += 1;
        if self.fail == "unlock" {
            return Err(injected());
        }
        Ok(())
    }
}

fn pending(state: &ManagedProxyState) -> usize {
    state
        .macos_services
        .iter()
        .flat_map(|s| &s.fields)
        .filter(|f| f.pending.as_ref().is_some_and(|p| p.needs_apply))
        .count()
}

fn reload(state: &ManagedProxyState) -> ManagedProxyState {
    serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap()
}

#[test]
fn one_transaction_per_intent_including_repeated_pressure_cycles() {
    for count in [1, 4, 12, 24] {
        let mut api = Adapter::new(count);
        let mut state = journal(&mut api);
        let original = api.disk.clone();
        for round in 0..30 {
            for intent in [
                Intent::Apply,
                Intent::Suspend,
                Intent::Resume,
                Intent::Restore,
            ] {
                let mut snapshots = Vec::new();
                let result = super::super::transition(&mut state, &mut api, intent, |s| {
                    snapshots.push(pending(s));
                    Ok(())
                })
                .unwrap();
                assert!(result.changed && !result.ownership_changed);
                assert_eq!(snapshots, [0, 3 * count, 0]);
                assert_eq!(state.generation, "stable");
                assert_eq!(pending(&state), 0);
                assert!(!api.cycle(&mut state, intent).unwrap().changed);
            }
            assert_eq!(api.calls.dispatches, (round + 1) * 4);
            assert_eq!(api.calls.commits, api.calls.dispatches);
            assert_eq!(api.calls.applies, api.calls.dispatches);
            assert_eq!(api.calls.locks, api.calls.unlocks);
            assert_eq!(api.calls.staged, api.calls.commits * count);
            for (now, before) in api.disk.services.iter().zip(&original.services) {
                assert_eq!(now.settings, before.settings);
            }
        }
    }
}

#[test]
fn failures_before_commit_do_not_leave_new_authority_or_partial_effects() {
    for failure in [
        "lock",
        "stage",
        "read",
        "auth",
        "disabled",
        "other_id",
        "pac",
        "claim",
        "deadline",
        "not_started",
        "unlisted",
    ] {
        let mut api = Adapter::new(4);
        let mut state = journal(&mut api);
        let mut durable = reload(&state);
        api.fail = failure;
        let result = super::super::transition(&mut state, &mut api, Intent::Apply, |s| {
            durable = reload(s);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(api.calls.commits, 0);
        assert_eq!(api.calls.applies, 0);
        assert_eq!(
            api.calls.unlocks,
            usize::from(!matches!(failure, "lock" | "not_started"))
        );
        assert_eq!(pending(&durable), 0);
        assert_eq!(
            api.disk.services[usize::from(failure != "unlisted")].settings,
            fixture(4).inventory.services[1].settings
        );
        if matches!(failure, "claim" | "not_started") {
            api.fail = "";
            let result = api.cycle(&mut durable, Intent::Restore).unwrap();
            assert!(result.ownership_changed);
            assert!(durable.macos_services[0]
                .fields
                .iter()
                .all(|f| f.relinquished));
            assert_eq!(api.calls.commits, 0);
        }
    }
}

#[test]
fn prelock_timeout_restores_durable_state_and_keeps_older_apply_barriers() {
    for prior_commit in [false, true] {
        let mut api = Adapter::new(4);
        let mut state = journal(&mut api);
        if prior_commit {
            api.fail = "after";
            assert!(api.cycle(&mut state, Intent::Apply).is_err());
        }
        let prior = serde_json::to_vec(&state.macos_services).unwrap();
        let mut durable = reload(&state);
        api.fail = "roster_timeout";
        let error = super::super::transition(&mut state, &mut api, Intent::Apply, |next| {
            durable = reload(next);
            Ok(())
        })
        .unwrap_err();
        assert!(crate::system_proxy_recovery::is_retryable_recovery_error(
            &error
        ));
        assert!(!crate::system_proxy_recovery::is_network_services_not_ready_error(&error));
        assert!(!error.to_string().contains("RequiresAdmin"));
        assert_eq!(serde_json::to_vec(&durable.macos_services).unwrap(), prior);
        assert_eq!(api.calls.commits, usize::from(prior_commit));
        assert_eq!(api.calls.applies, 0);
        api.fail = "";
        api.cycle(&mut durable, Intent::Apply).unwrap();
        assert_eq!((api.calls.commits, api.calls.applies), (1, 1));
        assert_eq!(pending(&durable), 0);
    }
}

#[test]
fn ambiguous_commit_apply_transport_or_readback_cannot_trigger_elevation_or_recommit() {
    for failure in [
        "before", "after", "apply", "lost", "readback", "unlock", "timeout", "drift",
    ] {
        let mut api = Adapter::new(4);
        let mut state = journal(&mut api);
        api.fail = failure;
        let err = api.cycle(&mut state, Intent::Apply).unwrap_err();
        assert!(!crate::system_proxy_recovery::is_retryable_recovery_error(
            &err
        ));
        let message = err.to_string();
        for token in ["RequiresAdmin", "UserCancelled", "private"] {
            assert!(!message.contains(token));
        }
        assert_eq!(api.calls.dispatches, 1);
        assert_eq!(pending(&state), 12);
        api.fail = "";
        api.direct = false;
        assert!(api.cycle(&mut state, Intent::Apply).is_err());
        assert_eq!(api.calls.dispatches, 1);
        assert_eq!(pending(&state), 12);
        api.direct = true;
        let mut recovered = reload(&state);
        let previous = api.calls.commits;
        api.cycle(&mut recovered, Intent::Apply).unwrap();
        let not_committed = matches!(failure, "before" | "timeout");
        assert_eq!(api.calls.commits, previous + usize::from(not_committed));
        assert_eq!(pending(&recovered), 0);
        assert_eq!(recovered.phase(), ManagedSystemProxyPhase::Applied);
        assert_eq!(
            recovered.macos_services[0].fields[0].relinquished,
            failure == "drift"
        );
        if failure == "drift" {
            assert_eq!(
                api.disk.services[0].settings.as_ref().unwrap().http,
                protocol("other", 1234)
            );
        }
    }
}

#[test]
fn opposite_intent_preserves_apply_barrier_across_another_precommit_crash() {
    let mut api = Adapter::new(1);
    let mut state = journal(&mut api);
    api.fail = "after";
    assert!(api.cycle(&mut state, Intent::Apply).is_err());
    api.fail = "timeout";
    assert!(api.cycle(&mut state, Intent::Restore).is_err());
    assert_eq!(pending(&state), 3);
    api.fail = "lock";
    assert!(api.cycle(&mut state, Intent::Apply).is_err());
    assert_eq!(pending(&state), 3);
    api.fail = "";
    let mut recovered = reload(&state);
    api.cycle(&mut recovered, Intent::Apply).unwrap();
    assert_eq!(api.calls.commits, 1);
    assert_eq!(api.calls.applies, 1);
    assert!(observed_owned(&recovered, &mut api).unwrap());
}

#[test]
fn fresh_and_pre_upgrade_leases_can_restore_without_taking_over_a_new_pac() {
    for legacy in [false, true] {
        let mut api = Adapter::new(2);
        let mut state = journal(&mut api);
        let baseline = api.disk.services[0].settings.clone();
        api.cycle(&mut state, Intent::Apply).unwrap();
        if legacy {
            state.macos_services[0].service_id = None;
        }
        api.disk.services[0].competing = true;
        assert_eq!(capture(&mut api).unwrap().len(), 1);
        let edited = &mut api.disk.services[0].settings.as_mut().unwrap().https;
        *edited = protocol("external", 9000);
        api.cycle(&mut state, Intent::Restore).unwrap();
        assert_eq!(
            state.macos_services[0].service_id.as_deref(),
            Some("service-0")
        );
        assert!(api.disk.services[0].competing);
        let after = api.disk.services[0].settings.as_ref().unwrap();
        assert_eq!(after.http, baseline.unwrap().http);
        assert_eq!(after.https, protocol("external", 9000));
    }
}

#[test]
fn no_dispatch_on_persistence_failure_cancel_or_empty_wake_snapshot() {
    let mut api = Adapter::new(2);
    let mut state = journal(&mut api);
    let failure = super::super::transition(&mut state, &mut api, Intent::Apply, |s| {
        if pending(s) > 0 {
            return Err(std::io::Error::other("journal fsync failure").into());
        }
        Ok(())
    });
    assert!(failure.is_err());
    assert_eq!(api.calls.dispatches, 0);
    api.fail = "wake";
    let error = api.cycle(&mut state, Intent::Apply).unwrap_err();
    assert!(crate::system_proxy_recovery::is_network_services_not_ready_error(&error));
    api.fail = "";
    api.direct = false;
    state.authorization_suppressed = true;
    assert!(api
        .cycle(&mut state, Intent::Apply)
        .unwrap_err()
        .to_string()
        .contains("UserCancelled"));
    assert_eq!(api.calls.dispatches, 0);
    api.direct = true;
    api.fail = "rename";
    api.cycle(&mut state, Intent::Apply).unwrap();
    api.fail = "";
    api.cycle(&mut state, Intent::Restore).unwrap();
    assert_eq!(state.macos_services[0].name, "USB renamed");
}

#[test]
fn malformed_plans_are_rejected_before_lock_or_mutation() {
    let mut api = Adapter::new(2);
    let mut state = journal(&mut api);
    let (valid, _) = plan(
        &mut state,
        &api.disk,
        Intent::Apply,
        &mut Default::default(),
    )
    .unwrap();
    for mutation in 0..8 {
        let mut batch = valid.clone();
        match mutation {
            0 => batch.generation.clear(),
            1 => batch.patches.clear(),
            2 => batch.patches[0].id = "../other".into(),
            3 => batch.patches.push(batch.patches[0].clone()),
            4 => batch.patches[1].expected.http.authenticated = true,
            5 => batch.patches[1].desired.https.port = 0,
            6 => batch.patches[1].desired.bypass.push("bad\0entry".into()),
            _ => batch.patches[1].desired.http.host.clear(),
        }
        assert_eq!(batch.execute(&mut api), Outcome::Rejected);
        assert_eq!(api.calls.locks, 0);
    }
    let duplicate = state.macos_services[1].fields[0].clone();
    state.macos_services[0].fields.push(duplicate);
    assert!(api.cycle(&mut state, Intent::Apply).is_err());
    let mut wrong = valid.patches[0].desired.clone();
    assert!(replace(&mut wrong, Field::Http, &Value::Bypass(vec![])).is_err());
}

#[test]
fn unavailable_location_retains_pending_but_does_not_strand_shared_service() {
    let mut api = Adapter::new(2);
    let mut state = journal(&mut api);
    api.fail = "after";
    assert!(api.cycle(&mut state, Intent::Apply).is_err());
    api.fail = "";
    let away = api.disk.services.remove(0);
    assert!(api.cycle(&mut state, Intent::Restore).is_err());
    assert_eq!(pending(&state), 3);
    assert_eq!(state.phase(), ManagedSystemProxyPhase::Restoring);
    assert!(!api.disk.services[0].settings.as_ref().unwrap().http.enabled);
    api.disk.services.push(away);
    api.cycle(&mut state, Intent::Restore).unwrap();
    assert_eq!(pending(&state), 0);
    assert!(api
        .disk
        .services
        .iter()
        .all(|s| !s.settings.as_ref().unwrap().http.enabled));
}

#[test]
fn apply_refuses_unresolved_services_and_never_reactivates_replacements() {
    let mut api = Adapter::new(2);
    let mut state = journal(&mut api);
    api.disk.services[0].competing = true;
    assert!(api.cycle(&mut state, Intent::Apply).is_err());
    assert_eq!(api.calls.dispatches, 0);
    api.disk.services.remove(0);
    api.disk.all_ids.remove(0);
    assert!(
        api.cycle(&mut state, Intent::Apply)
            .unwrap()
            .ownership_changed
    );
    assert!(state.macos_services[0]
        .fields
        .iter()
        .all(|f| f.relinquished));
    assert_eq!(api.calls.staged, 1);
}

#[test]
fn post_enable_auth_never_strands_the_other_owned_protocol() {
    for guarded in [Field::Http, Field::Https] {
        let mut api = Adapter::new(1);
        let mut state = journal(&mut api);
        let baseline = api.disk.services[0].settings.clone().unwrap();
        api.cycle(&mut state, Intent::Apply).unwrap();
        let settings = api.disk.services[0].settings.as_mut().unwrap();
        let (edited, sibling) = if guarded == Field::Http {
            (&mut settings.http, Field::Https)
        } else {
            (&mut settings.https, Field::Http)
        };
        *edited = protocol("enterprise", 9000);
        edited.enabled = true;
        edited.authenticated = true;
        let external = settings.clone();
        assert!(capture(&mut api).unwrap().is_empty());
        assert!(api.cycle(&mut state, Intent::Resume).is_err());
        let result = api.cycle(&mut state, Intent::Restore).unwrap();
        assert!(result.ownership_changed);
        let after = api.disk.services[0].settings.as_ref().unwrap();
        assert_eq!(after.value(guarded), external.value(guarded));
        assert_eq!(after.value(sibling), baseline.value(sibling));
        assert_eq!(after.bypass, external.bypass);
        assert_eq!(api.calls.commits, 2);
        assert!(state.macos_services[0]
            .fields
            .iter()
            .all(|f| f.relinquished == (f.field != sibling)));
    }
}

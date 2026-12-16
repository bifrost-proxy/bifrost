//! Shared transaction plan, write-ahead journal and compare-under-lock protocol.
//! The worker never reads a caller-supplied path or decides which fields we own.
use super::inventory::{valid_id, Settings};
use super::*;
use std::collections::HashSet;

#[derive(Clone, Debug)]
// Native dispatch is compiled out of the dedicated command fixture.
#[cfg_attr(all(bifrost_proxy_test_io, not(test)), allow(dead_code))]
pub(in crate::system_proxy) struct Patch {
    pub id: String,
    pub enabled: bool,
    pub competing: bool,
    pub expected: Settings,
    pub desired: Settings,
}

#[derive(Clone, Debug)]
pub(in crate::system_proxy) struct Batch {
    pub generation: String,
    pub patches: Vec<Patch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Native dispatch is compiled out of the dedicated command fixture.
#[cfg_attr(all(bifrost_proxy_test_io, not(test)), allow(dead_code))]
pub(in crate::system_proxy) enum Outcome {
    Confirmed,
    /// No Commit or Apply was attempted, including failed preconditions.
    Rejected,
    /// The pre-lock roster timed out. No SystemConfiguration write started.
    RosterTimeout,
    /// No reliable outcome after entering Commit / Apply. Do not try another
    /// backend or propagate an error string that might trigger elevation.
    Uncertain,
}

#[cfg(any(test, all(target_os = "macos", not(bifrost_proxy_test_io))))]
pub(in crate::system_proxy) trait Transaction {
    fn lock(&mut self) -> Result<()>;
    fn inventory(&mut self) -> Result<Inventory>;
    fn stage(&mut self, patch: &Patch) -> Result<()>;
    fn check_deadline(&self) -> Result<()>;
    fn commit(&mut self) -> Result<()>;
    fn apply(&mut self) -> Result<()>;
    fn synchronize(&mut self);
    fn unlock(&mut self) -> Result<()>;
}

pub(super) fn uncertain() -> BifrostError {
    BifrostError::Config(
        "ProxyTransactionUnconfirmed: retain the journal and reconcile before any further action"
            .into(),
    )
}

fn invalid() -> BifrostError {
    BifrostError::Config("Invalid or conflicting proxy transaction; no changes committed".into())
}

fn valid_settings(settings: &Settings) -> bool {
    let valid_text = |s: &str| s.len() <= 4096 && !s.contains('\0');
    [&settings.http, &settings.https].iter().all(|p| {
        valid_text(&p.host)
            && (p.authenticated || !p.enabled || (!p.host.is_empty() && p.port != 0))
    }) && settings.bypass.len() <= 4096
        && settings.bypass.iter().all(|entry| valid_text(entry))
}

impl Batch {
    pub fn validate(&self) -> Result<()> {
        let mut ids = HashSet::new();
        if self.generation.is_empty()
            || self.generation.len() > 256
            || self.patches.is_empty()
            || self.patches.len() > 512
            || self.patches.iter().any(|patch| {
                !valid_id(&patch.id)
                    || !ids.insert(&patch.id)
                    || !valid_settings(&patch.expected)
                    || !valid_settings(&patch.desired)
                    || [Field::Http, Field::Https, Field::Bypass]
                        .into_iter()
                        .any(|field| {
                            (patch.expected.protects(field) || patch.desired.protects(field))
                                && patch.expected.value(field) != patch.desired.value(field)
                        })
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    #[cfg(any(test, all(target_os = "macos", not(bifrost_proxy_test_io))))]
    fn compare(&self, inventory: Inventory, after: bool) -> Result<()> {
        inventory.validate_native()?;
        for patch in &self.patches {
            let value = if after {
                &patch.desired
            } else {
                &patch.expected
            };
            if !inventory.services.iter().any(|entry| {
                entry.id.as_ref() == Some(&patch.id)
                    && !entry.protected
                    && entry.competing == patch.competing
                    && entry.enabled == patch.enabled
                    && entry.settings.as_ref() == Some(value)
            }) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    #[cfg(any(test, all(target_os = "macos", not(bifrost_proxy_test_io))))]
    pub fn execute(&self, api: &mut impl Transaction) -> Outcome {
        if self.validate().is_err() || api.lock().is_err() {
            return Outcome::Rejected;
        }
        let mut boundary = Outcome::Rejected;
        let result = (|| -> Result<()> {
            // Validate the entire read set before staging even the first path.
            self.compare(api.inventory()?, false)?;
            let mut changed = false;
            for patch in &self.patches {
                if patch.expected != patch.desired {
                    api.stage(patch)?;
                    changed = true;
                }
            }
            api.check_deadline()?;
            boundary = Outcome::Uncertain;
            if changed {
                api.commit()?;
            }
            // Equal values with a retained activation barrier are Apply-only.
            api.apply()?;
            api.synchronize();
            self.compare(api.inventory()?, true)
        })();
        let unlocked = api.unlock();
        if result.is_ok() && unlocked.is_ok() {
            Outcome::Confirmed
        } else {
            boundary
        }
    }
}

fn replace(settings: &mut Settings, field: Field, value: &Value) -> Result<()> {
    match (field, value) {
        (Field::Http, Value::Protocol(p)) => settings.http.clone_from(p),
        (Field::Https, Value::Protocol(p)) => settings.https.clone_from(p),
        (Field::Bypass, Value::Bypass(list)) => settings.bypass.clone_from(list),
        _ => return Err(invalid()),
    }
    Ok(())
}

fn plan(
    state: &mut ManagedProxyState,
    inventory: &Inventory,
    intent: Intent,
    result: &mut TransitionResult,
) -> Result<(Batch, Option<BifrostError>)> {
    inventory.validate_native()?;
    let mut unresolved = None;
    let mut patches = Vec::new();
    for owned in &mut state.macos_services {
        match inventory.align(owned, result, intent) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) if matches!(intent, Intent::Restore | Intent::Suspend) => {
                // One off-location or protected service may return later. Do
                // not leave other reachable services pointing at a dead proxy.
                unresolved.get_or_insert(error);
                continue;
            }
            Err(error) => return Err(error),
        }
        let observed = inventory.resolve(owned).ok_or_else(invalid)?;
        let expected = observed.settings.as_ref().ok_or_else(invalid)?;
        let mut target = expected.clone();
        let mut needs_apply = false;
        let mut seen = HashSet::new();
        for field in &mut owned.fields {
            if !seen.insert(field.field as u8) {
                return Err(invalid());
            }
            let current = expected.value(field.field);
            if field.relinquished || !reconcile(field, &current) {
                result.ownership_changed = true;
                continue;
            }
            let value = desired(field, &state.target, intent);
            let outstanding = field
                .pending
                .as_ref()
                .is_some_and(|pending| pending.needs_apply);
            needs_apply |= outstanding;
            if current.equivalent(&value) {
                continue;
            }
            replace(&mut target, field.field, &value)?;
            let mut possible_after = vec![value];
            if outstanding {
                // A different intent may supersede a committed, un-applied
                // endpoint (e.g. fail-open). If we crash before this Commit,
                // the previous value still needs activation on recovery.
                possible_after.push(current.clone());
            }
            field.pending = Some(PendingWrite {
                before: current,
                possible_after,
                needs_apply: true,
            });
        }
        if target != *expected || needs_apply {
            patches.push(Patch {
                id: observed.id.clone().ok_or_else(invalid)?,
                enabled: observed.enabled,
                competing: observed.competing,
                expected: expected.clone(),
                desired: target,
            });
        }
    }
    Ok((
        Batch {
            generation: state.generation.clone(),
            patches,
        },
        unresolved,
    ))
}

pub(super) fn transition(
    state: &mut ManagedProxyState,
    backend: &mut impl Backend,
    inventory: &Inventory,
    intent: Intent,
    persist: &mut impl FnMut(&ManagedProxyState) -> Result<()>,
) -> Result<TransitionResult> {
    let mut next = state.clone();
    let mut result = TransitionResult::default();
    let (batch, unresolved) = plan(&mut next, inventory, intent, &mut result)?;
    if !batch.patches.is_empty() {
        batch.validate()?;
        // All fields, including shared bypass, become durable in one fsync
        // boundary. No worker may start until the entire write-ahead succeeds.
        persist(&next)?;
        match backend.commit_batch(&batch) {
            cause @ (Outcome::Rejected | Outcome::RosterTimeout) => {
                // A concurrent actor may now have written exactly our desired
                // value. New intents never took effect; do not claim it later.
                // Restore any older barriers rather than clearing those too.
                persist(state)?;
                if cause == Outcome::RosterTimeout {
                    // Only the existing bounded recovery policy may re-observe.
                    return Err(BifrostError::Config(
                        "networksetup membership timeout before transaction".into(),
                    ));
                }
                return Err(invalid());
            }
            Outcome::Uncertain => {
                *state = next;
                return Err(uncertain());
            }
            Outcome::Confirmed => {}
        }
        for service in &mut next.macos_services {
            let Some(patch) = batch
                .patches
                .iter()
                .find(|patch| Some(&patch.id) == service.service_id.as_ref())
            else {
                continue;
            };
            for field in &mut service.fields {
                if !field.relinquished && field.pending.take().is_some() {
                    field.last_written = patch.desired.value(field.field);
                }
            }
        }
        result.changed = true;
    }
    *state = next;
    if let Some(error) = unresolved {
        persist(state)?;
        return Err(error);
    }
    Ok(result)
}

#[cfg(test)]
mod tests;

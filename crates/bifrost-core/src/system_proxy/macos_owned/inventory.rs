//! One operation-local, immutable observation. Never use a pre-fsync snapshot
//! to authorize a name-based write or as evidence of a successful mutation.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::system_proxy) struct Settings {
    pub http: Protocol,
    pub https: Protocol,
    pub bypass: Vec<String>,
}

impl Settings {
    pub fn value(&self, field: Field) -> Value {
        match field {
            Field::Http => Value::Protocol(self.http.clone()),
            Field::Https => Value::Protocol(self.https.clone()),
            Field::Bypass => Value::Bypass(self.bypass.clone()),
        }
    }

    pub fn protects(&self, field: Field) -> bool {
        match field {
            Field::Http => self.http.authenticated,
            Field::Https => self.https.authenticated,
            Field::Bypass => self.authenticated(),
        }
    }

    pub fn authenticated(&self) -> bool {
        self.http.authenticated || self.https.authenticated
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::system_proxy) struct Observation {
    pub id: Option<String>,
    pub name: String,
    pub enabled: bool,
    /// A missing Proxies protocol cannot be added implicitly. Other protected
    /// services retain their real endpoint values for read-only status queries.
    pub protected: bool,
    /// PAC, WPAD and SOCKS prevent new acquisitions but must not strand a
    /// previously owned HTTP(S) loopback during suspend or restore.
    pub competing: bool,
    pub settings: Option<Settings>,
}

impl Observation {
    pub fn read(&self, backend: &mut impl Backend, field: Field) -> Result<Value> {
        match &self.settings {
            Some(value) => Ok(value.value(field)),
            None if self.id.is_none() => backend.read(&self.name, field),
            None => Err(invalid()),
        }
    }
}

impl ServiceOwnership {
    pub fn matches(&self, id: Option<&str>, name: &str) -> bool {
        match self.service_id.as_deref() {
            Some(recorded) => Some(recorded) == id,
            None => self.name == name,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::system_proxy) struct Inventory {
    pub services: Vec<Observation>,
    /// IDs across locations, not just the active network set. A service absent
    /// from this set may still return when the network location changes.
    pub all_ids: Vec<String>,
}

fn invalid() -> BifrostError {
    BifrostError::Config("Incomplete or ambiguous SystemConfiguration service snapshot".into())
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id != "." && id != ".." && !id.contains(['/', '\0'])
}

/// Filter by identity *before* examining protocol dictionaries. A hidden
/// service can have a linked or unsupported layout which must not break
/// reads or prevent cleanup of other, independently eligible services.
#[cfg(any(test, all(target_os = "macos", not(bifrost_proxy_test_io))))]
pub(in crate::system_proxy) enum Selection {
    Listed(Vec<Service>),
    Guard(String),
}

#[cfg(any(test, all(target_os = "macos", not(bifrost_proxy_test_io))))]
impl Selection {
    pub fn includes(&self, id: &str, name: &str) -> bool {
        match self {
            Self::Listed(services) => services.iter().any(|s| s.name == name),
            Self::Guard(expected) => id == expected,
        }
    }

    pub fn finish(&self, inventory: Inventory) -> Result<Inventory> {
        match self {
            Self::Listed(eligible) => inventory.listed(eligible),
            Self::Guard(id) => {
                if inventory.services.len() != 1 || inventory.services[0].id.as_ref() != Some(id) {
                    return Err(invalid());
                }
                Ok(inventory)
            }
        }
    }
}

impl Inventory {
    pub fn from_names(services: Vec<Service>) -> Result<Self> {
        let mut names = HashSet::new();
        if services
            .iter()
            .any(|s| s.name.is_empty() || !names.insert(&s.name))
        {
            return Err(invalid());
        }
        Ok(Self {
            services: services
                .into_iter()
                .map(|service| Observation {
                    id: None,
                    name: service.name,
                    enabled: service.enabled,
                    protected: false,
                    competing: false,
                    settings: None,
                })
                .collect(),
            all_ids: vec![],
        })
    }

    pub fn validate_native(&self) -> Result<()> {
        if self.services.is_empty() {
            return Err(BifrostError::Config(
                "No enabled macOS network services are available".into(),
            ));
        }
        let all: HashSet<_> = self.all_ids.iter().collect();
        if all.len() != self.all_ids.len() || all.iter().any(|id| !valid_id(id)) {
            return Err(invalid());
        }
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        for service in &self.services {
            let id = service.id.as_ref().ok_or_else(invalid)?;
            if !ids.insert(id)
                || !all.contains(id)
                || !names.insert(&service.name)
                || service.name.is_empty()
                || service.name.contains('\0')
                || service.name.len() > 4096
                || (!service.protected && service.settings.is_none())
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    /// Match the legacy eligibility boundary exactly, in its original order.
    /// A hidden SC service is not a new acquisition candidate, but remains in
    /// all_ids: if previously owned, absence is NOT evidence of deletion.
    #[cfg(any(test, all(target_os = "macos", not(bifrost_proxy_test_io))))]
    pub fn listed(mut self, eligible: &[Service]) -> Result<Self> {
        if eligible.is_empty() {
            self.services.clear();
            return Ok(self);
        }
        if self.services.is_empty() {
            // A nonempty listing with no corresponding SC services is a
            // transient disagreement, not proof of an empty network set.
            return Err(invalid());
        }
        self.validate_native()?;
        let mut by_name: std::collections::HashMap<_, _> = self
            .services
            .drain(..)
            .map(|s| (s.name.clone(), s))
            .collect();
        for service in eligible {
            let observed = by_name.remove(&service.name).ok_or_else(invalid)?;
            if observed.enabled != service.enabled {
                return Err(invalid());
            }
            self.services.push(observed);
        }
        Ok(self)
    }

    pub fn readable(self) -> impl Iterator<Item = Observation> {
        self.services
            .into_iter()
            .filter(|s| s.id.is_none() || s.settings.is_some())
    }

    pub fn resolve(&self, owned: &ServiceOwnership) -> Option<&Observation> {
        self.services
            .iter()
            .find(|entry| owned.matches(entry.id.as_deref(), &entry.name))
    }

    pub fn align(
        &self,
        owned: &mut ServiceOwnership,
        result: &mut TransitionResult,
        intent: Intent,
    ) -> Result<bool> {
        if owned.fields.iter().all(|field| field.relinquished) {
            result.ownership_changed = true;
            return Ok(false);
        }
        let Some(service) = self.resolve(owned) else {
            if !self.all_ids.is_empty()
                && owned
                    .service_id
                    .as_ref()
                    .is_some_and(|id| !self.all_ids.contains(id))
            {
                // Proved deletion, not a location change or empty boot snapshot.
                // Do not transfer ownership to a same-name replacement.
                for field in &mut owned.fields {
                    field.pending = None;
                    field.relinquished = true;
                }
                result.ownership_changed = true;
                return Ok(false);
            }
            // Keep the existing bounded retry class without injecting an
            // arbitrary service name into permission/readiness classification.
            return Err(BifrostError::Config(
                "networksetup owned service unavailable".into(),
            ));
        };
        let auth = service.settings.as_ref().filter(|cfg| cfg.authenticated());
        if service.protected
            || ((service.competing || auth.is_some())
                && matches!(intent, Intent::Apply | Intent::Resume))
        {
            return Err(BifrostError::Config(
                "Protected proxy service changed; retaining original journal".into(),
            ));
        }
        // An external authentication change owns that protocol and the shared
        // bypass. Still restore an untouched sibling, never a dead loopback.
        if let Some(settings) = auth {
            for field in &mut owned.fields {
                if settings.protects(field.field) {
                    field.relinquished = true;
                    field.pending = None;
                    result.ownership_changed = true;
                }
            }
        }
        owned.name.clone_from(&service.name);
        owned.service_id.clone_from(&service.id);
        Ok(true)
    }
}

/// A field may still have an active proxy protocol in SCPreferences after
/// disappearing from the supported list. Recheck membership *after* fsync
/// before each legacy command. Ordinary readback never enumerates processes.
pub(super) fn authorize(
    backend: &mut impl Backend,
    expected: &Observation,
    field: Field,
) -> Result<Value> {
    if expected.id.is_none() {
        return backend.read(&expected.name, field);
    }
    let current = backend.inventory()?;
    checked(backend, expected, field, current)
}

/// Re-read an already selected identity without broadening the eligible set.
pub(super) fn live(
    backend: &mut impl Backend,
    expected: &Observation,
    field: Field,
) -> Result<Value> {
    let Some(id) = &expected.id else {
        return backend.read(&expected.name, field);
    };
    let current = backend.guard_inventory(id)?;
    checked(backend, expected, field, current)
}

fn checked(
    backend: &mut impl Backend,
    expected: &Observation,
    field: Field,
    current: Inventory,
) -> Result<Value> {
    let id = expected.id.as_ref().ok_or_else(invalid)?;
    let observed = current
        .services
        .iter()
        .find(|s| {
            s.id.as_ref() == Some(id)
                && s.name == expected.name
                && !s.protected
                && s.enabled == expected.enabled
                && s.competing == expected.competing
                && s.settings
                    .as_ref()
                    .zip(expected.settings.as_ref())
                    .is_some_and(|(now, before)| {
                        !now.protects(field)
                            && now.http.authenticated == before.http.authenticated
                            && now.https.authenticated == before.https.authenticated
                    })
        })
        .ok_or_else(invalid)?;
    observed.read(backend, field)
}

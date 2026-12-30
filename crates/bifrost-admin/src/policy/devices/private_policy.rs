//! Persistent, revision-fenced private-network policy. The public policy
//! binds permissions to exact managed UUIDs. Only explicit full grants
//! are symmetric across all ports and include ICMP echo.
use super::*;
use std::{
    collections::{BTreeSet, HashSet},
    sync::atomic::Ordering::{Acquire, Release},
};

const MAX_RULES: usize = 1024;
const MAX_GROUPS: usize = 128;
const MAX_MEMBERS: usize = 253;
const MAX_PORTS: usize = 128;
const MAX_JSON: usize = 256 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateRule {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub tcp: Vec<u16>,
    #[serde(default)]
    pub udp: Vec<u16>,
    /// Explicit, bidirectional all-port access. Never inferred from empty ports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateGroup {
    pub id: String,
    pub members: Vec<String>,
    // Missing mutual consent is explicitly denied.
    pub mutual: bool,
    #[serde(default)]
    pub tcp: Vec<u16>,
    #[serde(default)]
    pub udp: Vec<u16>,
    /// Explicit, bidirectional all-port access. Never inferred from empty ports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateNetworkPolicySpec {
    pub enabled: bool,
    pub rules: Vec<PrivateRule>,
    pub groups: Vec<PrivateGroup>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateNetworkPolicy {
    pub revision: u64,
    pub enabled: bool,
    pub rules: Vec<PrivateRule>,
    pub groups: Vec<PrivateGroup>,
}

fn canonical_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|uuid| !uuid.is_nil() && uuid.to_string() == value)
}

pub(super) fn valid_ports(tcp: &[u16], udp: &[u16], required: bool) -> bool {
    tcp.len().saturating_add(udp.len()) <= MAX_PORTS
        && (!required || !tcp.is_empty() || !udp.is_empty())
        && !tcp.contains(&0)
        && !udp.contains(&0)
        && tcp.iter().collect::<HashSet<_>>().len() == tcp.len()
        && udp.iter().collect::<HashSet<_>>().len() == udp.len()
}

fn valid_access(tcp: &[u16], udp: &[u16], full: bool, active: bool) -> bool {
    if full {
        active && tcp.is_empty() && udp.is_empty()
    } else {
        valid_ports(tcp, udp, active)
    }
}

impl PrivateRule {
    pub fn full_pair(&self, a: &str, b: &str) -> bool {
        self.full && ((self.from == a && self.to == b) || (self.from == b && self.to == a))
    }
}

impl PrivateNetworkPolicySpec {
    fn validate(&self) -> Result<(), String> {
        if self.rules.len() > MAX_RULES || self.groups.len() > MAX_GROUPS {
            return Err("Private policy exceeds rule or group limits".into());
        }
        for rule in &self.rules {
            if !canonical_uuid(&rule.from)
                || !canonical_uuid(&rule.to)
                || rule.from == rule.to
                || !valid_access(&rule.tcp, &rule.udp, rule.full, true)
            {
                return Err("Invalid private ACL: choose distinct device UUIDs and either destination ports or full access".into());
            }
        }
        let mut ids = HashSet::new();
        for group in &self.groups {
            if group.id.is_empty()
                || group.id.len() > 64
                || !group
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                || !ids.insert(group.id.as_str())
                || group.members.len() > MAX_MEMBERS
                || group.members.iter().any(|id| !canonical_uuid(id))
                || group.members.iter().collect::<HashSet<_>>().len() != group.members.len()
                || (group.mutual && group.members.len() < 2)
                || !valid_access(&group.tcp, &group.udp, group.full, group.mutual)
            {
                return Err("Invalid private group: unique ID, exact UUID members and mutual ports or explicit full access required".into());
            }
        }
        if serde_json::to_vec(self)
            .map_err(|_| "Invalid private policy")?
            .len()
            > MAX_JSON
        {
            return Err("Private policy exceeds storage limits".into());
        }
        Ok(())
    }

    fn referenced_devices(&self) -> BTreeSet<&str> {
        self.rules
            .iter()
            .flat_map(|r| [r.from.as_str(), r.to.as_str()])
            .chain(
                self.groups
                    .iter()
                    .flat_map(|g| g.members.iter().map(String::as_str)),
            )
            .collect()
    }

    fn into_policy(self, revision: u64) -> PrivateNetworkPolicy {
        PrivateNetworkPolicy {
            revision,
            enabled: self.enabled,
            rules: self.rules,
            groups: self.groups,
        }
    }
}

impl PrivateNetworkPolicy {
    pub fn spec(&self) -> PrivateNetworkPolicySpec {
        PrivateNetworkPolicySpec {
            enabled: self.enabled,
            rules: self.rules.clone(),
            groups: self.groups.clone(),
        }
    }

    pub(super) fn valid_persisted(&self) -> bool {
        self.revision != 0 && self.spec().validate().is_ok()
    }

    pub fn full_access(&self, from: &str, to: &str) -> bool {
        self.enabled
            && from != to
            && (self.rules.iter().any(|r| r.full_pair(from, to))
                || self.groups.iter().any(|g| {
                    g.full
                        && g.mutual
                        && g.members.iter().any(|id| id == from)
                        && g.members.iter().any(|id| id == to)
                }))
    }

    pub fn allows(&self, from: &str, to: &str, protocol: u8, port: u16) -> bool {
        if !self.enabled || from == to || port == 0 || !matches!(protocol, 6 | 17) {
            return false;
        }
        if self.full_access(from, to) {
            return true;
        }
        let contains = |tcp: &[u16], udp: &[u16]| {
            if protocol == 6 {
                tcp.contains(&port)
            } else {
                udp.contains(&port)
            }
        };
        self.rules
            .iter()
            .any(|r| r.from == from && r.to == to && contains(&r.tcp, &r.udp))
            || self.groups.iter().any(|g| {
                g.mutual
                    && g.members.iter().any(|id| id == from)
                    && g.members.iter().any(|id| id == to)
                    && contains(&g.tcp, &g.udp)
            })
    }

    /// Private DNS visibility does not confer any port access. A user can
    /// resolve its own device or a target explicitly visible via an ACL.
    pub fn visible(&self, from: &str, to: &str) -> bool {
        self.enabled
            && (from == to
                || self.full_access(from, to)
                || self.rules.iter().any(|r| r.from == from && r.to == to)
                || self.groups.iter().any(|g| {
                    g.mutual
                        && g.members.iter().any(|id| id == from)
                        && g.members.iter().any(|id| id == to)
                        && (!g.tcp.is_empty() || !g.udp.is_empty())
                }))
    }
}

impl State {
    pub(super) fn private_listener_available(&self) -> bool {
        self.listeners.get("wireguard").is_some_and(|listener| {
            !*listener.epoch.borrow()
                && matches!(
                    &listener.endpoint,
                    Endpoint::Wireguard {
                        private_network: true,
                        ..
                    }
                )
        })
    }

    fn validate_policy_references(&self, spec: &PrivateNetworkPolicySpec) -> Result<(), String> {
        let mut addresses = HashSet::new();
        let listener = self.listeners.get("wireguard");
        for id in spec.referenced_devices() {
            let row = self
                .store
                .rows
                .get(id)
                .ok_or("Unknown private device UUID")?;
            let Some(IpAddr::V4(ip)) = row.address else {
                return Err("Policy member is not a managed WireGuard device".into());
            };
            if row.protocol != "wireguard"
                || ip.octets()[..3] != [10, 77, 0]
                || !(2..=254).contains(&ip.octets()[3])
                || !addresses.insert(ip)
                || self
                    .store
                    .rows
                    .values()
                    .filter(|candidate| candidate.address == row.address)
                    .count()
                    != 1
                || listener.is_some_and(|l| l.has_startup(id) || !l.accepts(row))
            {
                return Err("Policy member is not a unique managed WireGuard device".into());
            }
        }
        Ok(())
    }

    pub(super) fn enabled_policy_revision(&self, revision: u64) -> bool {
        !self.broken
            && self.store.private_namespace_reserved
            && self.private_policy_snapshot.enabled
            && self.private_policy_snapshot.revision == revision
    }
}

impl Devices {
    /// Called by the wired data plane, not by the UI. Serialize marker
    /// changes with account/listener and strategy mutations.
    pub fn set_private_policy_runtime(&self, enabled: bool) {
        let _state = self.state.write();
        self.private_policy_runtime.store(enabled, Release);
    }

    pub fn private_policy_runtime(&self) -> bool {
        self.private_policy_runtime.load(Acquire)
    }
}

// Before rename, failure leaves the previous committed policy intact. A
// failed directory fsync after rename has ambiguous durability: disallow
// all private traffic and require a clean reopen, never apply optimistically.
enum SaveFailure {
    BeforeRename,
    AfterRename,
}

fn persist_private_store(path: &Path, store: &Store) -> Result<(), SaveFailure> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(SaveFailure::BeforeRename)?;
    let write = || -> std::io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        temp.write_all(&serde_json::to_vec(store)?)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    };
    write().map_err(|_| SaveFailure::BeforeRename)?;
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(|_| SaveFailure::AfterRename)?;
    #[cfg(not(unix))]
    let _ = SaveFailure::AfterRename;
    Ok(())
}

impl Center {
    pub fn private_network_policy(&self) -> Arc<PrivateNetworkPolicy> {
        let view = self.current.read();
        let state = self.devices.state.read();
        if view.broken || state.broken {
            return Arc::new(PrivateNetworkPolicy::default());
        }
        state.private_policy_snapshot.clone()
    }

    pub fn subscribe_private_network_policy(&self) -> watch::Receiver<u64> {
        self.devices.private_policy_changes.subscribe()
    }

    /// Hold one live policy revision through a *synchronous* enqueue/send.
    /// Never await or re-enter policy/device locks inside the callback.
    pub fn with_private_network_policy<R>(
        &self,
        revision: u64,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let view = self.current.read();
        let state = self.devices.state.read();
        if view.broken
            || !self.devices.private_policy_runtime()
            || !state.enabled_policy_revision(revision)
        {
            return None;
        }
        Some(action())
    }

    /// Same linearization boundary, plus both authenticated credential and
    /// listener generations. Do not nest this guard inside another guard.
    pub fn with_private_network_identity_delivery<R>(
        &self,
        revision: u64,
        source: &PrivateIdentity,
        target: Option<&PrivateIdentity>,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let view = self.current.read();
        let state = self.devices.state.read();
        if view.broken
            || !self.devices.private_policy_runtime()
            || !state.enabled_policy_revision(revision)
            || !state.validate_identity(source)
            || target.is_some_and(|target| !state.validate_identity(target))
        {
            return None;
        }
        Some(action())
    }

    /// Revalidate a previously admitted packet and synchronously deliver
    /// under the policy and device guards. Never cache a delivery decision.
    pub fn with_wireguard_delivery<R>(
        &self,
        revision: u64,
        from: &Account,
        to: &Account,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let view = self.current.read();
        let state = self.devices.state.read();
        if view.broken
            || !self.devices.private_policy_runtime()
            || !state.enabled_policy_revision(revision)
            || !state.live_wireguard(from)
            || !state.live_wireguard(to)
        {
            return None;
        }
        Some(action())
    }

    /// A rename may have committed but durability could not be proved.
    /// Mark the store unusable and wake every in-flight revision waiter;
    /// revision zero can never be an enabled, valid persisted authority.
    pub(super) fn invalidate_private_policy_storage(&self, state: &mut State) {
        self.devices.reserve_private_network();
        state.broken = true;
        state.private_services.clear();
        self.devices.private_policy_changes.send_replace(0);
    }

    fn commit_private_policy(
        &self,
        state: &mut State,
        mut next: Store,
    ) -> Result<Arc<PrivateNetworkPolicy>, String> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or("Private network requires persistent account storage")?;
        next.revision = next.revision.checked_add(1).ok_or("Revision overflow")?;
        match persist_private_store(&parent.join("devices.json"), &next) {
            Ok(()) => {}
            Err(SaveFailure::BeforeRename) => {
                return Err("Cannot persist private network policy".into())
            }
            Err(SaveFailure::AfterRename) => {
                self.invalidate_private_policy_storage(state);
                return Err("Private policy durability is uncertain; restart required, private access blocked".into());
            }
        }
        let policy = Arc::new(next.private_network_policy.clone().unwrap_or_default());
        if next.private_namespace_reserved {
            // Publish reservation first, then effective authorization. There
            // can be a brief deny window, never a host-LAN fallback window.
            self.devices.reserve_private_network();
        }
        state.store = next;
        state.private_policy_snapshot = policy.clone();
        if !policy.enabled {
            state.private_services.clear();
        }
        self.devices.changes.send_replace(state.store.revision);
        self.devices
            .private_policy_changes
            .send_replace(policy.revision);
        Ok(policy)
    }

    /// Legacy environment ACL is a bootstrap seed, not a competing policy
    /// authority. No env seed and no policy leaves a never-enabled WG
    /// listener unreserved/default-disabled for backwards compatibility.
    /// HA freezes this strategy: only an identical enabled, group-free
    /// startup seed is accepted, pending shared policy rollout support.
    pub fn seed_private_network_policy(
        &self,
        seed: Option<PrivateNetworkPolicySpec>,
        ha: bool,
    ) -> Result<Arc<PrivateNetworkPolicy>, String> {
        let _writer = self.writer.lock();
        let view = self.view();
        let mut state = self.devices.state.write();
        if ha {
            self.devices.enable_private_ha_mode();
        }
        if view.broken || state.broken {
            self.devices.reserve_private_network();
            return Err("Damaged account or policy storage".into());
        }
        if seed.is_some()
            && !state.store.private_namespace_reserved
            && self.devices.private_policy_runtime()
            && state.private_listener_available()
        {
            return Err("Private network startup initialization required; restart with an explicit private ACL".into());
        }
        if ha {
            let seed = seed
                .as_ref()
                .ok_or("HA requires explicit startup private policy")?;
            if !seed.enabled || !seed.groups.is_empty() {
                return Err("HA requires an enabled static ACL without private groups".into());
            }
            seed.validate()?;
            if state
                .store
                .private_network_policy
                .as_ref()
                .is_some_and(|policy| policy.spec() != *seed)
            {
                return Err(
                    "Persisted policy differs from HA authority; coordinated transition required"
                        .into(),
                );
            }
        }
        if state.store.private_network_policy.is_some() {
            // A valid persisted policy always wins over a single-gateway
            // legacy seed, including an explicitly disabled strategy.
            if (seed.is_some()
                || state.private_policy_snapshot.enabled
                || !state.store.pairs.is_empty()
                || !state.store.private_bindings.is_empty())
                && !state.store.private_namespace_reserved
            {
                let mut next = state.store.clone();
                next.private_namespace_reserved = true;
                return self.commit_private_policy(&mut state, next);
            }
            return Ok(state.private_policy_snapshot.clone());
        }
        let Some(seed) = seed else {
            // Older account stores could have private bindings but no durable
            // marker. Persist the reservation before any listener starts:
            // deleting the last old binding must not reopen the host LAN.
            if !state.store.private_namespace_reserved
                && (!state.store.pairs.is_empty() || !state.store.private_bindings.is_empty())
            {
                let mut next = state.store.clone();
                next.private_namespace_reserved = true;
                return self.commit_private_policy(&mut state, next);
            }
            return Ok(state.private_policy_snapshot.clone());
        };
        seed.validate()?;
        // Legacy ACLs may refer to provisioned IDs not present locally yet.
        // A missing ID still cannot produce an authenticated private identity.
        let mut next = state.store.clone();
        // The explicit startup seed pre-reserves the namespace even when
        // its policy is disabled. First hot activation cannot fence ordinary
        // connections that started before this reservation.
        next.private_namespace_reserved = true;
        next.private_network_policy = Some(seed.into_policy(1));
        self.commit_private_policy(&mut state, next)
    }

    fn private_policy_response(&self, state: &State) -> Value {
        let policy = &state.private_policy_snapshot;
        let ha_mode = self.devices.private_ha_mode();
        let listener_available = state.private_listener_available();
        let runtime = self.devices.private_policy_runtime();
        let supported = runtime && !ha_mode;
        let reserved = self.devices.private_network_reserved();
        let durable_reservation = reserved && state.store.private_namespace_reserved;
        json!({
            "revision": policy.revision,
            "enabled": policy.enabled,
            "rules": policy.rules,
            "groups": policy.groups,
            "supported": supported,
            "hot_update": supported && listener_available && durable_reservation,
            "effective": runtime && listener_available && durable_reservation && policy.enabled,
            "reserved": reserved,
            "initialization_required": supported && listener_available && !durable_reservation,
            "ha_mode": ha_mode,
            "listener_available": listener_available,
        })
    }

    fn update_private_policy_locked(
        &self,
        state: &mut State,
        expected_revision: u64,
        spec: PrivateNetworkPolicySpec,
    ) -> Result<Arc<PrivateNetworkPolicy>, String> {
        if expected_revision != state.private_policy_snapshot.revision {
            return Err("Revision conflict. Reload private policy.".into());
        }
        spec.validate()?;
        if spec == state.private_policy_snapshot.spec() {
            return Ok(state.private_policy_snapshot.clone());
        }
        if self.devices.private_ha_mode() {
            return Err(
                "Private policy edits are unavailable in HA mode; coordinated transition required"
                    .into(),
            );
        }
        if !self.devices.private_policy_runtime() || !state.private_listener_available() {
            return Err("Private network hot-update runtime unavailable".into());
        }
        if !state.store.private_namespace_reserved || !self.devices.private_network_reserved() {
            return Err("Private network startup initialization required; restart with an explicit private ACL".into());
        }
        // Emergency disable is a narrowing operation, even when a device
        // referenced by the existing legacy policy is missing/deleted.
        // Never require an operator to repair stale grants before stopping
        // all private traffic. New grants and re-enable remain validated.
        if spec.enabled
            || spec.rules != state.private_policy_snapshot.rules
            || spec.groups != state.private_policy_snapshot.groups
        {
            state.validate_policy_references(&spec)?;
        }
        let revision = expected_revision
            .checked_add(1)
            .ok_or("Private policy revision overflow")?;
        let mut next = state.store.clone();
        next.private_network_policy = Some(spec.into_policy(revision));
        self.commit_private_policy(state, next)
    }

    /// Trusted in-process callers and the authenticated API share the same
    /// durable CAS transaction. Returning the committed snapshot avoids a
    /// race with a concurrent subsequent update.
    pub fn set_private_network_policy(
        &self,
        expected_revision: u64,
        spec: PrivateNetworkPolicySpec,
    ) -> Result<Arc<PrivateNetworkPolicy>, String> {
        let _writer = self.writer.lock();
        let view = self.view();
        let mut state = self.devices.state.write();
        if view.broken || state.broken {
            return Err("Damaged account or policy storage".into());
        }
        self.update_private_policy_locked(&mut state, expected_revision, spec)
    }

    fn private_policy_api(&self, request: Option<ChangePolicy>) -> Result<Value, String> {
        let _writer = self.writer.lock();
        let view = self.view();
        let mut state = self.devices.state.write();
        if view.broken || state.broken {
            return Err("Damaged account or policy storage".into());
        }
        if let Some(request) = request {
            self.update_private_policy_locked(
                &mut state,
                request.revision,
                PrivateNetworkPolicySpec {
                    enabled: request.enabled,
                    rules: request.rules,
                    groups: request.groups,
                },
            )?;
        }
        Ok(self.private_policy_response(&state))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangePolicy {
    revision: u64,
    enabled: bool,
    rules: Vec<PrivateRule>,
    groups: Vec<PrivateGroup>,
}

pub(crate) async fn handle_private_network_policy(
    req: Request<
        impl hyper::body::Body<
            Data = hyper::body::Bytes,
            Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        >,
    >,
    center: Arc<Center>,
) -> Response<BoxBody> {
    let request = match *req.method() {
        Method::GET => None,
        Method::POST => {
            let Ok(body) = Limited::new(req.into_body(), MAX_JSON).collect().await else {
                return error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Private policy request too large",
                );
            };
            let Ok(change) = serde_json::from_slice(&body.to_bytes()) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid private policy request");
            };
            Some(change)
        }
        _ => return error_response(StatusCode::METHOD_NOT_ALLOWED, "Expected GET or POST"),
    };
    let mut response =
        match tokio::task::spawn_blocking(move || center.private_policy_api(request)).await {
            Ok(Ok(value)) => json_response(&value),
            Ok(Err(message)) => error_response(
                if message.starts_with("Revision conflict") {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_REQUEST
                },
                &message,
            ),
            Err(_) => error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Private policy task failed",
            ),
        };
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "00000000-0000-0000-0000-000000000001";
    const B: &str = "00000000-0000-0000-0000-000000000002";
    const C: &str = "00000000-0000-0000-0000-000000000003";

    fn fixture(dir: &Path) -> Center {
        let rows = [A, B, C]
            .into_iter()
            .zip(2..=4)
            .map(|(id, i)| {
                (
                    id.to_owned(),
                    json!({"protocol":"wireguard","name":id,"target":"auto","enabled":true,
                "secret":"fixture-only","feed_secret":null,"address":format!("10.77.0.{i}")}),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        std::fs::write(
            dir.join("devices.json"),
            serde_json::to_vec(&json!({"revision":1,"rows":rows})).unwrap(),
        )
        .unwrap();
        Center::open(dir)
    }

    fn attach(center: &Center) {
        center.devices.set_private_policy_runtime(true);
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: "test".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
    }

    fn rule() -> PrivateRule {
        PrivateRule {
            full: false,
            from: A.into(),
            to: B.into(),
            tcp: vec![443],
            udp: vec![53],
        }
    }

    #[test]
    fn explicit_full_access_is_pair_scoped_and_mutual() {
        let mut spec = PrivateNetworkPolicySpec {
            enabled: true,
            rules: vec![rule()],
            groups: vec![],
        };
        let legacy = serde_json::to_value(&spec).unwrap();
        assert!(legacy["rules"][0].get("full").is_none());
        spec.rules[0].full = true;
        assert!(spec.validate().is_err());
        spec.rules[0].tcp.clear();
        spec.rules[0].udp.clear();
        spec.validate().unwrap();
        let p = spec.clone().into_policy(1);
        assert!(p.visible(B, A) && p.allows(A, B, 6, 1) && p.allows(B, A, 17, 65535));
        assert!(!p.allows(A, B, 6, 0) && !p.allows(B, A, 47, 22));
        assert!(!p.full_access(A, A) && !p.full_access(A, C));
        spec.rules.clear();
        let mut g = group(false);
        g.full = true;
        g.tcp.clear();
        spec.groups.push(g);
        assert!(spec.validate().is_err());
        spec.groups[0].mutual = true;
        spec.validate().unwrap();
        let p = spec.clone().into_policy(2);
        assert!(p.full_access(B, C) && p.full_access(C, B));
        assert!(p.visible(C, B) && !p.visible(A, C));
        spec.enabled = false;
        assert!(!spec.into_policy(3).full_access(C, B));
    }

    fn group(mutual: bool) -> PrivateGroup {
        PrivateGroup {
            full: false,
            id: "family".into(),
            members: vec![B.into(), C.into()],
            mutual,
            tcp: vec![7455],
            udp: vec![],
        }
    }

    fn change(revision: u64, enabled: bool, mutual: bool) -> ChangePolicy {
        ChangePolicy {
            revision,
            enabled,
            rules: vec![rule()],
            groups: vec![group(mutual)],
        }
    }

    #[test]
    fn default_off_startup_reservation_and_live_revision_fence() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path());
        let default = center.seed_private_network_policy(None, false).unwrap();
        assert_eq!(default.revision, 0);
        assert!(!default.enabled);
        assert!(!center.devices.private_network_reserved());
        assert!(center
            .private_policy_api(Some(change(0, true, true)))
            .is_err());
        attach(&center);
        assert!(!center.devices.private_network_reserved());
        let initial = center.private_policy_api(None).unwrap();
        assert_eq!(initial["hot_update"], false);
        assert_eq!(initial["initialization_required"], true);
        assert_eq!(initial["effective"], false);
        assert!(center
            .private_policy_api(Some(change(0, true, true)))
            .unwrap_err()
            .contains("startup initialization required"));
        // A live worker cannot use the startup method to bypass reservation.
        assert!(center
            .seed_private_network_policy(Some(PrivateNetworkPolicySpec::default()), false)
            .is_err());
        drop(center);

        // Explicit startup opt-in reserves even if configured disabled. Only
        // after that startup may enable/disable and ACL changes be hot.
        let center = Center::open(dir.path());
        let seeded = center
            .seed_private_network_policy(Some(PrivateNetworkPolicySpec::default()), false)
            .unwrap();
        assert_eq!(seeded.revision, 1);
        assert!(!seeded.enabled);
        assert!(center.devices.private_network_reserved());
        attach(&center);
        assert_eq!(center.private_policy_api(None).unwrap()["hot_update"], true);
        let mut watch = center.subscribe_private_network_policy();
        let enabled = center
            .private_policy_api(Some(change(1, true, false)))
            .unwrap();
        assert_eq!(enabled["revision"], 2);
        assert_eq!(enabled["effective"], true);
        assert_eq!(enabled["reserved"], true);
        assert!(watch.has_changed().unwrap());
        watch.borrow_and_update();
        let old = center.private_network_policy();
        assert!(old.allows(A, B, 6, 443));
        assert!(old.allows(A, B, 17, 53));
        assert!(!old.allows(B, A, 6, 443));
        assert!(!old.allows(B, C, 6, 7455)); // membership alone grants nothing
        assert!(!old.visible(B, C));
        assert_eq!(center.with_private_network_policy(2, || 7), Some(7));
        assert!(center
            .private_policy_api(Some(change(1, false, false)))
            .unwrap_err()
            .starts_with("Revision conflict"));
        let updated = center
            .private_policy_api(Some(change(2, true, true)))
            .unwrap();
        assert_eq!(updated["revision"], 3);
        let current = center.private_network_policy();
        assert!(current.allows(B, C, 6, 7455));
        assert!(current.allows(C, B, 6, 7455));
        assert!(!current.allows(B, C, 17, 7455));
        assert!(!current.allows(B, C, 6, 22));
        assert!(!current.allows(A, C, 6, 7455));
        assert!(current.visible(B, C));
        assert_eq!(center.with_private_network_policy(2, || 7), None);
        assert_eq!(center.with_private_network_policy(3, || 7), Some(7));
        let accounts = center.devices.accounts("wireguard");
        assert_eq!(
            center.with_wireguard_delivery(3, &accounts[0], &accounts[1], || 7),
            Some(7)
        );
        assert_eq!(
            center.with_wireguard_delivery(2, &accounts[0], &accounts[1], || 7),
            None
        );
        let mut stale = accounts[1].clone();
        stale.revoked = watch::channel(false).0;
        assert_eq!(
            center.with_wireguard_delivery(3, &accounts[0], &stale, || 7),
            None
        );
        stale.rules_only = true;
        assert_eq!(
            center.with_wireguard_delivery(3, &stale, &accounts[0], || 7),
            None
        );
        let origin = center
            .devices
            .private_identity("wireguard", &accounts[0])
            .unwrap();
        assert_eq!(
            center.with_private_network_identity_delivery(3, &origin, None, || 8),
            Some(8)
        );

        let disabled = center
            .set_private_network_policy(
                3,
                PrivateNetworkPolicySpec {
                    enabled: false,
                    rules: vec![rule()],
                    groups: vec![group(true)],
                },
            )
            .unwrap();
        assert_eq!(disabled.revision, 4);
        assert!(!center.private_network_policy().enabled);
        assert!(center.devices.private_network_reserved());
        assert_eq!(center.with_private_network_policy(3, || 7), None);
        assert_eq!(
            center.with_private_network_identity_delivery(4, &origin, None, || 8),
            None
        );
        let reopened = Center::open(dir.path());
        assert!(reopened.devices.private_network_reserved());
        assert!(!reopened.private_network_policy().enabled);
        let conflicting_seed = PrivateNetworkPolicySpec {
            enabled: true,
            rules: vec![rule()],
            groups: vec![],
        };
        assert_eq!(
            reopened
                .seed_private_network_policy(Some(conflicting_seed), false)
                .unwrap()
                .revision,
            4
        );
        assert!(!reopened.private_network_policy().enabled);
    }

    #[test]
    fn seed_once_invalid_references_failed_persist_and_ha_reject_edits() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path());
        let seed = PrivateNetworkPolicySpec {
            enabled: true,
            rules: vec![rule()],
            groups: vec![],
        };
        assert_eq!(
            center
                .seed_private_network_policy(Some(seed.clone()), true)
                .unwrap()
                .revision,
            1
        );
        attach(&center);
        assert_eq!(
            center.private_policy_api(None).unwrap()["hot_update"],
            false
        );
        assert!(center
            .private_policy_api(Some(change(1, false, false)))
            .is_err());
        assert!(center
            .seed_private_network_policy(Some(PrivateNetworkPolicySpec::default()), true)
            .is_err());
        assert!(center.private_network_policy().enabled);

        let other = tempfile::tempdir().unwrap();
        let center = fixture(other.path());
        center
            .seed_private_network_policy(Some(PrivateNetworkPolicySpec::default()), false)
            .unwrap();
        attach(&center);
        let mut wildcard = change(1, true, false);
        wildcard.rules[0].to = "*".into();
        assert!(center.private_policy_api(Some(wildcard)).is_err());
        let mut unknown = change(1, true, false);
        unknown.rules[0].to = "00000000-0000-0000-0000-000000000099".into();
        assert!(center.private_policy_api(Some(unknown)).is_err());
        let mut zero = change(1, true, false);
        zero.rules[0].tcp = vec![0];
        assert!(center.private_policy_api(Some(zero)).is_err());
        let mut duplicate = change(1, true, true);
        duplicate.groups[0].members.push(B.into());
        assert!(center.private_policy_api(Some(duplicate)).is_err());
        assert_eq!(center.private_network_policy().revision, 1);
        assert!(center.devices.private_network_reserved());

        // Force an atomic rename failure before publication.
        std::fs::remove_file(other.path().join("devices.json")).unwrap();
        std::fs::create_dir(other.path().join("devices.json")).unwrap();
        assert!(center
            .private_policy_api(Some(change(1, true, true)))
            .is_err());
        assert_eq!(center.private_network_policy().revision, 1);
        assert!(!center.private_network_policy().enabled);
        assert!(center.devices.private_network_reserved());
    }

    #[test]
    fn startup_migrates_legacy_private_bindings_to_durable_reservation() {
        const PROXY: &str = "00000000-0000-0000-0000-000000000009";
        for persisted_policy in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            drop(fixture(dir.path()));
            let path = dir.path().join("devices.json");
            let mut old: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            old["rows"][PROXY] = json!({
                "protocol":"hysteria2","name":"legacy","target":"auto","enabled":true,
                "secret":"fixture-only","feed_secret":null,"address":null
            });
            old["private_bindings"] = json!({(PROXY):A});
            if persisted_policy {
                old["private_network_policy"] = json!({
                    "revision":7,"enabled":false,"rules":[],"groups":[]
                });
            }
            assert!(old.get("private_namespace_reserved").is_none());
            std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
            let center = Center::open(dir.path());
            assert!(center.devices.private_network_reserved());

            // No environment ACL on restart: preserve the disabled policy
            // and migrate the old binding's implicit namespace reservation.
            let snapshot = center.seed_private_network_policy(None, false).unwrap();
            assert!(!snapshot.enabled);
            assert_eq!(snapshot.revision, if persisted_policy { 7 } else { 0 });
            let current: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(current["private_namespace_reserved"], true);
            let revision = current["revision"].as_u64().unwrap();

            // Repeated startup is idempotent.
            center.seed_private_network_policy(None, false).unwrap();
            let repeated: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(repeated["revision"], revision);
            center
                .devices_api(Some(
                    serde_json::from_value(json!({
                        "action":"unbind_private","revision":revision,"id":PROXY
                    }))
                    .unwrap(),
                ))
                .unwrap();
            let after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert!(
                after.get("private_bindings").is_none()
                    || after["private_bindings"].as_object().unwrap().is_empty()
            );
            assert_eq!(after["private_namespace_reserved"], true);

            // Removing the last binding must never erase the reservation.
            let reopened = Center::open(dir.path());
            assert!(reopened.devices.private_network_reserved());
            let snapshot = reopened.seed_private_network_policy(None, false).unwrap();
            assert!(!snapshot.enabled);
            assert_eq!(snapshot.revision, if persisted_policy { 7 } else { 0 });
        }
    }

    #[test]
    fn legacy_dangling_acl_does_not_block_emergency_disable() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path());
        let seed = PrivateNetworkPolicySpec {
            enabled: true,
            rules: vec![PrivateRule {
                full: false,
                from: A.into(),
                to: "00000000-0000-0000-0000-000000000099".into(),
                tcp: vec![443],
                udp: vec![],
            }],
            groups: vec![],
        };
        // Environment migration preserves old exact UUID ACLs, even if a
        // device no longer exists. No identity can match the missing UUID.
        center
            .seed_private_network_policy(Some(seed.clone()), false)
            .unwrap();
        attach(&center);
        let disabled = center
            .set_private_network_policy(
                1,
                PrivateNetworkPolicySpec {
                    enabled: false,
                    ..seed.clone()
                },
            )
            .unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.revision, 2);
        assert_eq!(center.with_private_network_policy(1, || ()), None);
        assert!(center.set_private_network_policy(2, seed).is_err());
        assert!(!center.private_network_policy().enabled);
    }

    #[test]
    fn ambiguous_durability_invalidates_active_policy_watch_and_guard() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path());
        center
            .seed_private_network_policy(
                Some(PrivateNetworkPolicySpec {
                    enabled: true,
                    rules: vec![rule()],
                    groups: vec![],
                }),
                false,
            )
            .unwrap();
        attach(&center);
        let mut watcher = center.subscribe_private_network_policy();
        assert_eq!(*watcher.borrow_and_update(), 1);
        assert_eq!(center.with_private_network_policy(1, || 7), Some(7));
        {
            // Invoke the exact fail-closed transition used for ambiguous
            // rename durability without a platform-specific fsync fault.
            let mut state = center.devices.state.write();
            center.invalidate_private_policy_storage(&mut state);
        }
        assert!(watcher.has_changed().unwrap());
        assert_eq!(*watcher.borrow_and_update(), 0);
        assert_eq!(center.with_private_network_policy(1, || 7), None);
        assert!(!center.private_network_policy().enabled);
        assert!(center.devices.private_network_reserved());
        assert!(center.private_policy_api(None).is_err());
    }
}

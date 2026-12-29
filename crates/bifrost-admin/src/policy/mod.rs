//! Named encrypted-listener policies. Only references, never account secrets, are persisted.
use crate::handlers::{error_response, json_response, BoxBody};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
mod account;
mod balance;
pub use account::{Assignment, Override, Plan};
pub use balance::Reservation;
pub mod devices;
mod profile;
pub mod profile_sync;
mod tuic;
pub use tuic::TuicRuleFeed;
#[cfg(test)]
mod tests;
pub use profile::{compile, serve, Feed};

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Document {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_sync: Option<profile_sync::Settings>,
    pub nodes: Vec<Node>,
    pub sets: Vec<Set>,
    pub groups: Vec<Group>,
    pub routes: Vec<Route>,
    pub bindings: Vec<Binding>,
    pub plans: Vec<Plan>,
    pub assignments: Vec<Assignment>,
}
/// Shared list of supported upstream proxy node schemes.
pub const UPSTREAM_NODE_SCHEMES: [&str; 4] = ["trojan", "shadowsocks", "hysteria2", "tuic"];

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct NodeTls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub endpoint: String,
    pub credential: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<NodeTls>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_relay_mode: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Set {
    pub id: String,
    #[serde(default)]
    pub entries: Vec<String>,
    #[serde(default)]
    pub srs: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: String,
    pub options: Vec<String>,
    pub default: String,
    pub mode: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub weights: std::collections::BTreeMap<String, u16>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub set: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub protocol: String,
    pub user: String,
    pub target: String,
    #[serde(default)]
    pub device: String,
}
#[derive(Debug, Serialize)]
pub struct Decision<'a> {
    pub target: &'a str,
    pub matched: Option<&'a str>,
    pub proxy: Option<String>,
}
fn valid(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn host_valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|x| {
            !x.is_empty()
                && x.len() <= 63
                && x.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
fn matches_host(entry: &str, host: &str) -> bool {
    if entry.contains('/') {
        return entry.parse::<ipnet::IpNet>().is_ok_and(|net| {
            host.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| net.contains(&ip))
        });
    }
    if let Ok(ip) = entry.parse::<std::net::IpAddr>() {
        return host.parse() == Ok(ip);
    }
    let domain = entry.trim_start_matches('.');
    host.eq_ignore_ascii_case(domain)
        || host
            .get(..host.len().saturating_sub(domain.len()))
            .is_some_and(|prefix| {
                prefix.ends_with('.') && host[prefix.len()..].eq_ignore_ascii_case(domain)
            })
}

impl Document {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_sync()?;
        let mut ids = HashSet::new();
        for id in self
            .nodes
            .iter()
            .map(|n| &n.id)
            .chain(self.groups.iter().map(|g| &g.id))
            .chain(self.sets.iter().map(|s| &s.id))
        {
            if !valid(id)
                || matches!(
                    id.as_str(),
                    "auto" | "direct" | "inherit" | "deny" | "local"
                )
                || !ids.insert(id)
            {
                return Err(format!("Invalid, reserved or duplicate id: {id}"));
            }
        }
        for n in &self.nodes {
            let parsed = url::Url::parse(&n.endpoint).ok();
            let valid_url = parsed.as_ref().is_some_and(|u| {
                UPSTREAM_NODE_SCHEMES.contains(&u.scheme())
                    && u.host_str().is_some()
                    && u.port().is_some_and(|p| p > 0)
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
                    && u.path().is_empty()
                    && u.as_str() == n.endpoint
            });
            let scheme = parsed.as_ref().map(url::Url::scheme).unwrap_or("");
            let valid_tls = n.tls.as_ref().is_none_or(|tls| {
                tls.server_name
                    .as_deref()
                    .is_none_or(|sn| host_valid(sn) || sn.parse::<std::net::IpAddr>().is_ok())
            });
            let valid_udp_mode = match n.udp_relay_mode.as_deref() {
                None => true,
                Some("native" | "quic") => scheme == "tuic",
                Some(_) => false,
            };
            if !valid_url
                || !valid_tls
                || !valid_udp_mode
                || !valid(&n.credential)
                || !n
                    .credential
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err(format!("Invalid node {}", n.id));
            }
        }
        for s in &self.sets {
            if (s.entries.is_empty() && s.srs.is_none())
                || s.entries.iter().any(|e| {
                    !host_valid(e.trim_start_matches('.'))
                        && e.parse::<ipnet::IpNet>().is_err()
                        && e.parse::<std::net::IpAddr>().is_err()
                })
                || s.srs.as_ref().is_some_and(|u| {
                    !u.starts_with("https://raw.githubusercontent.com/")
                        || !u.ends_with(".srs")
                        || u.contains(['?', '#', '\\'])
                        || u.chars().any(char::is_whitespace)
                })
            {
                return Err(format!("Invalid set {}", s.id));
            }
        }
        let target =
            |s: &str| matches!(s, "auto" | "direct") || self.nodes.iter().any(|n| n.id == s);
        for g in &self.groups {
            if !matches!(
                g.mode.as_str(),
                "select" | "fixed" | "urltest" | "weighted" | "affinity" | "least"
            ) || !g.valid_members(self)
                || !g.options.contains(&g.default)
                || g.options.iter().any(|x| x != "local" && !target(x))
                || g.options.iter().collect::<HashSet<_>>().len() != g.options.len()
            {
                return Err(format!("Invalid group {}", g.id));
            }
        }
        let mut seen = HashSet::new();
        for r in &self.routes {
            if r.transport
                .as_deref()
                .is_some_and(|m| !matches!(m, "standard" | "tcp" | "fakeip" | "fakeip-tcp"))
                || !seen.insert(&r.set)
                || !self.sets.iter().any(|s| s.id == r.set)
                || !self.groups.iter().any(|g| g.id == r.group)
            {
                return Err(format!("Invalid route {} -> {}", r.set, r.group));
            }
        }
        let mut users = HashSet::new();
        for b in &self.bindings {
            if !matches!(
                b.protocol.as_str(),
                "ss" | "trojan" | "hysteria2" | "tuic" | "wireguard"
            ) || !valid(&b.user)
                || (!b.device.is_empty() && !valid(&b.device))
                || !users.insert((&b.protocol, &b.user))
                || (!target(&b.target) && b.target != "deny" && self.pool(&b.target).is_none())
            {
                return Err(format!("Invalid binding {}", b.user));
            }
        }
        self.validate_accounts()
    }
    pub fn decide<'a>(&'a self, protocol: &str, user: &str, host: &str) -> Decision<'a> {
        let binding = self
            .bindings
            .iter()
            .find(|b| b.protocol == protocol && b.user == user);
        self.decide_account(
            protocol,
            user,
            binding.map_or("inherit", |b| b.target.as_str()),
            host,
        )
    }
    pub fn decide_target<'a>(&'a self, mut target: &'a str, host: &str) -> Decision<'a> {
        if !matches!(target, "inherit" | "auto" | "direct" | "deny")
            && !self.nodes.iter().any(|n| n.id == target)
            && self.pool(target).is_none()
        {
            target = "deny";
        }

        let mut matched = None;
        if target == "auto" {
            target = "inherit";
            for r in &self.routes {
                if self.sets.iter().any(|s| {
                    s.id == r.set
                        && s.entries
                            .iter()
                            .any(|entry| matches_host(entry, host.trim_end_matches('.')))
                }) {
                    let Some(g) = self.groups.iter().find(|g| g.id == r.group) else {
                        target = "deny";
                        break;
                    };
                    matched = Some(r.set.as_str());
                    if g.is_pool() {
                        target = &g.id;
                    } else if !matches!(g.default.as_str(), "auto" | "local") {
                        target = &g.default
                    }
                    break;
                }
            }
        }
        let proxy = self.nodes.iter().find(|n| n.id == target).map(|n| {
            let mut rule = format!("{}?env={}", n.endpoint, n.credential);
            if let Some(sn) = n.tls.as_ref().and_then(|t| t.server_name.as_deref()) {
                rule.push_str("&sni=");
                rule.push_str(sn);
            }
            if let Some(mode) = n.udp_relay_mode.as_deref() {
                rule.push_str("&udp_relay_mode=");
                rule.push_str(mode);
            }
            rule
        });
        Decision {
            target,
            matched,
            proxy,
        }
    }
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct View {
    pub revision: u64,
    pub document: Document,
    history: Vec<(u64, Document)>,
    #[serde(skip)]
    pub broken: bool,
    #[serde(skip)]
    distribution: balance::Distribution,
}
#[derive(Default)]
pub struct Center {
    pub devices: devices::Devices,
    path: PathBuf,
    current: RwLock<Arc<View>>,
    pool_permits: Mutex<balance::Permits>,
    writer: Mutex<()>,
    receipts: Mutex<std::collections::BTreeMap<String, profile_sync::Receipt>>,
    fetches: Mutex<account::Ledger>,
    // Bounded by the current set of authenticated bindings, reset on publication.
    observed: Mutex<std::collections::BTreeMap<String, Observation>>,
}
#[derive(Default, Serialize)]
struct Observation {
    decisions: u64,
    last_target: String,
    last_set: Option<String>,
}
impl Center {
    pub fn observe(&self, snapshot: &View, protocol: &str, user: &str, decision: &Decision<'_>) {
        if decision.target == "inherit" && decision.matched.is_none() {
            return;
        }
        let mut observed = self.observed.lock();
        if snapshot.revision != self.view().revision {
            return;
        }
        let row = observed.entry(format!("{protocol}/{user}")).or_default();
        row.decisions = row.decisions.saturating_add(1);
        row.last_target = decision.target.to_owned();
        row.last_set = decision.matched.map(String::from);
    }
    fn stats(&self) -> Value {
        let counts = self.observed.lock();
        json!({"revision":self.view().revision,"accounts":&*counts,"fetches":&*self.fetches.lock(),"profile_sync":&*self.receipts.lock()})
    }

    pub fn open(dir: &Path) -> Self {
        let path = dir.join("policies.json");
        let state = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<View>(&bytes).ok().filter(|v| {
                v.document.validate().is_ok() && v.history.iter().all(|(_, d)| d.validate().is_ok())
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(View::default()),
            _ => None,
        }
        .unwrap_or_else(|| {
            tracing::error!("Invalid policy storage; encrypted routing blocked");
            View {
                broken: true,
                ..View::default()
            }
        });
        Self {
            devices: devices::Devices::open(dir),
            path,
            current: RwLock::new(Arc::new(state)),
            pool_permits: Default::default(),
            writer: Mutex::new(()),
            observed: Default::default(),
            receipts: Default::default(),
            fetches: Default::default(),
        }
    }
    pub fn view(&self) -> Arc<View> {
        self.current.read().clone()
    }

    /// Capture policy revision and credential-free device projection while
    /// the policy view is stable. No upstream or device secret material.
    pub fn private_ha_projection(
        &self,
        network: u128,
        key: &[u8; 32],
    ) -> Option<(u64, devices::PrivateHaProjection)> {
        let view = self.current.read();
        if view.broken {
            return None;
        }
        Some((
            view.revision,
            self.devices.private_ha_projection(network, key)?,
        ))
    }

    /// Short synchronous send gate. Do not re-enter policy/device locks
    /// or await in action; the local mutation cannot interleave with it.
    pub fn with_private_ha_guard<R>(
        &self,
        policy_revision: u64,
        device: &devices::PrivateHaGuard,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let view = self.current.read();
        if view.broken || view.revision != policy_revision {
            return None;
        }
        self.devices.with_private_ha_guard(device, action)
    }

    /// Gate a nonblocking transport enqueue on the live policy and device
    /// generations. Never await or reenter policy/device locks in action.
    pub fn with_private_identity_delivery<R>(
        &self,
        source: &devices::PrivateIdentity,
        target: Option<&devices::PrivateIdentity>,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let view = self.current.read();
        if view.broken {
            return None;
        }
        self.devices
            .with_private_identity_delivery(source, target, action)
    }

    fn publish(&self, revision: u64, document: Document) -> Result<Arc<View>, String> {
        document.validate()?;
        let _lock = self.writer.lock();
        let old = self.view();
        if old.broken || old.revision != revision {
            return Err("Revision conflict or damaged storage. Reload before publishing.".into());
        }
        let mut next = (*old).clone();
        next.history.push((revision, next.document));
        if next.history.len() > 10 {
            next.history.remove(0);
        }
        next.document = document;
        next.distribution = Default::default();
        next.revision = revision.checked_add(1).ok_or("Revision overflow")?;
        let save = || -> std::io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(
                self.path
                    .parent()
                    .ok_or_else(|| std::io::Error::other("Missing policy directory"))?,
            )?;
            file.write_all(&serde_json::to_vec(&next)?)?;
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
            Ok(())
        };
        save().map_err(|_| "Cannot persist policy")?;
        let next = Arc::new(next);
        let mut counts = self.observed.lock();
        let mut permits = self.pool_permits.lock();
        *self.current.write() = next.clone();
        permits.revoke(&next.document);
        counts.clear();
        Ok(next)
    }
    fn rollback(&self, revision: u64, to: u64) -> Result<Arc<View>, String> {
        let snapshot = self.view();
        let doc = snapshot
            .history
            .iter()
            .find(|(n, _)| *n == to)
            .ok_or("Revision not found")?;
        self.publish(revision, doc.1.clone())
    }
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Validate {
        document: Document,
    },
    Publish {
        revision: u64,
        document: Document,
    },
    Rollback {
        revision: u64,
        to: u64,
    },
    Explain {
        protocol: String,
        user: String,
        host: String,
    },
}
impl Center {
    fn execute(&self, a: Action) -> Result<Value, String> {
        match a {
            Action::Validate { document } => {
                document.validate()?;
                Ok(json!({"valid":true}))
            }
            Action::Publish { revision, document } => {
                self.publish(revision, document).map(|v| json!(&*v))
            }
            Action::Rollback { revision, to } => self.rollback(revision, to).map(|v| json!(&*v)),
            Action::Explain {
                protocol,
                user,
                host,
            } => {
                let v = self.view();
                if v.broken {
                    return Err("Invalid policy storage".into());
                }
                let managed = self.devices.target(&protocol, &user);
                let d = match managed.as_deref() {
                    Some(t) => v.document.decide_account(&protocol, &user, t, &host),
                    None => v.document.decide(&protocol, &user, &host),
                };
                Ok(json!(d))
            }
        }
    }
}
pub(crate) async fn handle(
    req: Request<Incoming>,
    state: crate::state::SharedAdminState,
    path: &str,
) -> Response<BoxBody> {
    if path == "/api/policy/stats" && req.method() == Method::GET {
        return json_response(&state.policies.stats());
    }
    if path != "/api/policy" {
        return error_response(StatusCode::NOT_FOUND, "Unknown policy endpoint");
    }
    if req.method() == Method::GET {
        let v = state.policies.view();
        if v.broken {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "Invalid policy storage");
        }
        return json_response(&*v);
    }
    if req.method() != Method::POST {
        return error_response(StatusCode::METHOD_NOT_ALLOWED, "Expected POST");
    }
    let Ok(body) = Limited::new(req.into_body(), 512 * 1024).collect().await else {
        return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Policy exceeds 512 KiB");
    };
    let Ok(action) = serde_json::from_slice::<Action>(&body.to_bytes()) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid policy request");
    };
    match tokio::task::spawn_blocking(move || state.policies.execute(action)).await {
        Ok(Ok(v)) => json_response(&v),
        Ok(Err(e)) => error_response(
            if e.starts_with("Revision conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            },
            &e,
        ),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Policy task failed"),
    }
}

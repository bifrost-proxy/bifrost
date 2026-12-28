//! Opt-in, directory of explicitly approved canonical device services.
//! Discovery is not an access grant. All returned records are filtered against
//! the current directional destination-port ACL while both authorities are held.
use super::*;
use std::net::Ipv4Addr;

const MAX_LEASES: usize = 256;
const MAX_PER_DEVICE: usize = 8;
const MAX_RESULTS: usize = 4;
const MIN_TTL_SECONDS: u16 = 5;
const MAX_TTL_SECONDS: u16 = 300;
const MAX_REQUEST: usize = 4096;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum PrivateServiceTransport {
    Tcp,
    Udp,
}
impl PrivateServiceTransport {
    fn protocol(self) -> u8 {
        match self {
            Self::Tcp => 6,
            Self::Udp => 17,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(deny_unknown_fields)]
pub(super) struct ServiceKey {
    device_id: String,
    service: String,
    transport: PrivateServiceTransport,
    port: u16,
}
fn valid_service(service: &str) -> bool {
    (1..=32).contains(&service.len())
        && service.as_bytes()[0].is_ascii_lowercase()
        && service
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !service.ends_with('-')
}
impl ServiceKey {
    fn valid(&self) -> bool {
        uuid::Uuid::parse_str(&self.device_id)
            .is_ok_and(|id| !id.is_nil() && id.to_string() == self.device_id)
            && valid_service(&self.service)
            && self.port != 0
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Advertisement {
    service: String,
    transport: PrivateServiceTransport,
    port: u16,
}

impl Advertisement {
    fn matches(&self, key: &ServiceKey) -> bool {
        self.service == key.service && self.transport == key.transport
    }
}

impl Store {
    fn auto_count(&self) -> usize {
        self.auto_services.values().map(Vec::len).sum()
    }

    pub(super) fn valid_advertisements(&self) -> bool {
        self.auto_count() <= MAX_LEASES
            && self.auto_services.iter().all(|(id, specs)| {
                let mut names = std::collections::BTreeSet::new();
                let network = self
                    .pairs
                    .values()
                    .find(|pair| &pair.id == id)
                    .map(|pair| &pair.network);
                self.rows
                    .get(id)
                    .is_some_and(|row| row.protocol == "wireguard")
                    && !specs.is_empty()
                    && specs.len() <= MAX_PER_DEVICE
                    && specs.iter().all(|spec| {
                        valid_service(&spec.service)
                            && spec.port != 0
                            && names.insert((&spec.service, spec.transport))
                            && network.is_none_or(|net| {
                                net.system_interface
                                    || match spec.transport {
                                        PrivateServiceTransport::Tcp => {
                                            net.tcp.contains(&spec.port)
                                        }
                                        PrivateServiceTransport::Udp => {
                                            net.udp.contains(&spec.port)
                                        }
                                    }
                            })
                    })
            })
    }

    pub(super) fn set_advertisements(
        &mut self,
        state: &State,
        id: &str,
        specs: Vec<Advertisement>,
    ) -> Result<(), String> {
        if specs.is_empty() {
            self.auto_services
                .remove(id)
                .ok_or("No automatic services on that device")?;
            return Ok(());
        }
        state
            .canonical_service_identity(id)
            .ok_or("Select a managed, enabled WireGuard identity")?;
        let now = Instant::now();
        let mut total = 0;
        let mut own = specs.len();
        for (key, lease) in &state.private_services {
            if lease.record(key, now, state).is_none() {
                continue;
            }
            total += 1;
            if key.device_id == id {
                if specs.iter().any(|s| s.matches(key)) {
                    return Err(
                        "Withdraw the existing lease before enabling automatic publication".into(),
                    );
                }
                own += 1;
            }
        }
        self.auto_services.insert(id.to_owned(), specs);
        if own > MAX_PER_DEVICE || total + self.auto_count() > MAX_LEASES {
            return Err("Private service directory capacity reached".into());
        }
        Ok(())
    }
}

impl State {
    fn live_services(&self, now: Instant) -> impl Iterator<Item = PrivateServiceRecord> + '_ {
        let leases = self
            .private_services
            .iter()
            .filter_map(move |(key, lease)| lease.record(key, now, self));
        let automatic = self
            .store
            .auto_services
            .iter()
            .filter_map(|(id, specs)| {
                let account = self.accounts.get(id)?;
                if !account.wireguard_status().online {
                    return None;
                }
                let address = self.canonical_service_identity(id)?.address();
                Some(specs.iter().map(move |spec| PrivateServiceRecord {
                    device_id: id.clone(),
                    service: spec.service.clone(),
                    transport: spec.transport,
                    port: spec.port,
                    address,
                    ttl_seconds: 5,
                }))
            })
            .flatten();
        leases.chain(automatic)
    }
}

pub(super) struct ServiceLease {
    owner: PrivateIdentity,
    expires: Instant,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PrivateServiceRecord {
    pub device_id: String,
    pub service: String,
    pub transport: PrivateServiceTransport,
    pub port: u16,
    pub address: Ipv4Addr,
    pub ttl_seconds: u16,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum ServiceChange {
    Publish {
        device_id: String,
        service: String,
        transport: PrivateServiceTransport,
        port: u16,
        ttl_seconds: u16,
    },
    Withdraw {
        device_id: String,
        service: String,
        transport: PrivateServiceTransport,
        port: u16,
    },
}

impl ServiceLease {
    fn record(
        &self,
        key: &ServiceKey,
        now: Instant,
        state: &State,
    ) -> Option<PrivateServiceRecord> {
        let ttl_seconds = self.expires.checked_duration_since(now)?.as_secs();
        if ttl_seconds == 0 || !state.validate_identity(&self.owner) {
            return None;
        }
        Some(PrivateServiceRecord {
            device_id: key.device_id.clone(),
            service: key.service.clone(),
            transport: key.transport,
            port: key.port,
            address: self.owner.address(),
            ttl_seconds: ttl_seconds.min(u64::from(MAX_TTL_SECONDS)) as u16,
        })
    }
}

impl Center {
    pub(super) fn private_services_available(&self, state: &State) -> bool {
        self.devices.private_policy_runtime()
            && !self.devices.private_ha_mode()
            && state.enabled_policy_revision(state.private_policy_snapshot.revision)
            && state.private_listener_available()
    }

    fn private_services_api(&self, change: Option<ServiceChange>) -> Result<Value, String> {
        let policy = self.current.read();
        let mut state = self.devices.state.write();
        let available = !policy.broken && self.private_services_available(&state);
        let now = Instant::now();
        // Reap before inserting so stale leases cannot exhaust the directory.
        let mut leases = std::mem::take(&mut state.private_services);
        leases.retain(|key, lease| lease.record(key, now, &state).is_some());
        state.private_services = leases;
        match change {
            Some(ServiceChange::Publish {
                device_id,
                service,
                transport,
                port,
                ttl_seconds,
            }) => {
                let key = ServiceKey {
                    device_id,
                    service,
                    transport,
                    port,
                };
                if !available {
                    return Err("Private service directory requires an enabled single-gateway WireGuard policy".into());
                }
                if !key.valid() || !(MIN_TTL_SECONDS..=MAX_TTL_SECONDS).contains(&ttl_seconds) {
                    return Err("Invalid service identity, port, transport or TTL".into());
                }
                let owner = state
                    .canonical_service_identity(&key.device_id)
                    .ok_or("Private WireGuard owner unavailable")?;
                let automatic = state
                    .store
                    .auto_services
                    .get(&key.device_id)
                    .map_or(&[][..], Vec::as_slice);
                if automatic.iter().any(|s| s.matches(&key)) {
                    return Err("Service is configured for automatic publication".into());
                }
                let previous = state
                    .private_services
                    .keys()
                    .find(|row| {
                        row.device_id == key.device_id
                            && row.service == key.service
                            && row.transport == key.transport
                    })
                    .cloned();
                if previous.is_none()
                    && (state.private_services.len() + state.store.auto_count() >= MAX_LEASES
                        || state
                            .private_services
                            .keys()
                            .filter(|row| row.device_id == key.device_id)
                            .count()
                            + automatic.len()
                            >= MAX_PER_DEVICE)
                {
                    return Err("Private service directory capacity reached".into());
                }
                // Port changes replace the previous lease, not append it.
                if let Some(previous) = previous {
                    state.private_services.remove(&previous);
                }
                state.private_services.insert(
                    key,
                    ServiceLease {
                        owner,
                        expires: now + Duration::from_secs(u64::from(ttl_seconds)),
                    },
                );
            }
            Some(ServiceChange::Withdraw {
                device_id,
                service,
                transport,
                port,
            }) => {
                let key = ServiceKey {
                    device_id,
                    service,
                    transport,
                    port,
                };
                if !key.valid() {
                    return Err("Invalid service identity, port or transport".into());
                }
                if state
                    .store
                    .auto_services
                    .get(&key.device_id)
                    .is_some_and(|specs| {
                        specs.iter().any(|s| s.matches(&key) && s.port == key.port)
                    })
                {
                    return Err(
                        "Edit the device's automatic services to withdraw this record".into(),
                    );
                }
                state.private_services.remove(&key);
            }
            None => {}
        }
        let records: Vec<_> = if available {
            state.live_services(now).collect()
        } else {
            vec![]
        };
        Ok(json!({"available":available,"records":records}))
    }

    /// Trusted in-process administrator entry point; HTTP uses the protected management route.
    pub fn approve_private_service(
        &self,
        device_id: String,
        service: String,
        transport: PrivateServiceTransport,
        port: u16,
        ttl_seconds: u16,
    ) -> Result<(), String> {
        self.private_services_api(Some(ServiceChange::Publish {
            device_id,
            service,
            transport,
            port,
            ttl_seconds,
        }))
        .map(|_| ())
    }

    /// Caller must have authenticated the actual WireGuard Account. Keep
    /// the callback synchronous and non-reentrant: serialize the complete
    /// reply and immediately enqueue it while identities and ACL are stable.
    /// No transport or routing permission is implied by discovery.
    pub fn with_private_service_records<R>(
        &self,
        revision: u64,
        requester: &Account,
        service: &str,
        transport: PrivateServiceTransport,
        action: impl FnOnce(&[PrivateServiceRecord]) -> R,
    ) -> Option<R> {
        if !valid_service(service) || requester.rules_only || requester.is_revoked() {
            return None;
        }
        let policy = self.current.read();
        let state = self.devices.state.read();
        if policy.broken
            || !self.private_services_available(&state)
            || !state.enabled_policy_revision(revision)
        {
            return None;
        }
        let requester_identity = state.canonical_service_identity(&requester.id)?;
        let live_account = state.accounts.get(&requester.id)?;
        if !requester.revoked.same_channel(&live_account.revoked)
            || requester.address != Some(requester_identity.address().into())
        {
            return None;
        }
        let now = Instant::now();
        let results: Vec<_> = state
            .live_services(now)
            .filter(|key| {
                key.service == service
                    && key.transport == transport
                    && state.private_policy_snapshot.allows(
                        requester_identity.device_id(),
                        &key.device_id,
                        transport.protocol(),
                        key.port,
                    )
            })
            .take(MAX_RESULTS)
            .collect();
        Some(action(&results))
    }
}

pub(crate) async fn handle_private_services(
    req: Request<
        impl hyper::body::Body<
            Data = hyper::body::Bytes,
            Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        >,
    >,
    center: Arc<Center>,
) -> Response<BoxBody> {
    let result = match *req.method() {
        Method::GET => center.private_services_api(None),
        Method::POST => {
            let Ok(body) = Limited::new(req.into_body(), MAX_REQUEST).collect().await else {
                return error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Private service request too large",
                );
            };
            let Ok(change) = serde_json::from_slice(&body.to_bytes()) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid private service request");
            };
            center.private_services_api(Some(change))
        }
        _ => return error_response(StatusCode::METHOD_NOT_ALLOWED, "Expected GET or POST"),
    };
    let mut response = match result {
        Ok(value) => json_response(&value),
        Err(message) => error_response(StatusCode::BAD_REQUEST, &message),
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
    const TCP: PrivateServiceTransport = PrivateServiceTransport::Tcp;
    const UDP: PrivateServiceTransport = PrivateServiceTransport::Udp;

    fn fixture(dir: &Path, count: usize, group: bool) -> Center {
        let ids: Vec<_> = (1..=count)
            .map(|i| format!("00000000-0000-0000-0000-{i:012}"))
            .collect();
        let rows=ids.iter().enumerate().map(|(i,id)|(id.clone(),json!({
            "protocol":"wireguard","name":id,"target":"auto","enabled":true,"secret":"fixture-only",
            "feed_secret":null,"address":format!("10.77.0.{}",i+2)
        }))).collect::<serde_json::Map<_,_>>();
        std::fs::write(
            dir.join("devices.json"),
            serde_json::to_vec(&json!({"revision":1,"rows":rows})).unwrap(),
        )
        .unwrap();
        let center = Center::open(dir);
        let rules = if group {
            vec![]
        } else {
            vec![PrivateRule {
                full: false,
                from: A.into(),
                to: B.into(),
                tcp: vec![7455],
                udp: vec![53],
            }]
        };
        let groups = if group {
            vec![PrivateGroup {
                full: false,
                id: "test".into(),
                members: ids,
                mutual: true,
                tcp: vec![7455],
                udp: vec![],
            }]
        } else {
            vec![]
        };
        center
            .seed_private_network_policy(
                Some(PrivateNetworkPolicySpec {
                    enabled: true,
                    rules,
                    groups,
                }),
                false,
            )
            .unwrap();
        center.devices.set_private_policy_runtime(true);
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: "fixture".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        center
    }
    fn account(center: &Center, id: &str) -> Account {
        center
            .devices
            .accounts("wireguard")
            .into_iter()
            .find(|a| a.id == id)
            .unwrap()
    }
    fn resolve(
        center: &Center,
        account: &Account,
        revision: u64,
        label: &str,
        transport: PrivateServiceTransport,
    ) -> Option<Vec<PrivateServiceRecord>> {
        center
            .with_private_service_records(revision, account, label, transport, |rows| rows.to_vec())
    }
    fn publish(
        center: &Center,
        owner: &str,
        label: &str,
        transport: PrivateServiceTransport,
        port: u16,
        ttl: u16,
    ) -> Result<(), String> {
        center.approve_private_service(owner.into(), label.into(), transport, port, ttl)
    }

    #[test]
    fn automatic_services_track_authenticated_presence_and_acl() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path(), 3, false);
        let set = |id: &str, services: Value| {
            let revision = center.devices.state.read().store.revision;
            center.devices_api(Some(
                serde_json::from_value(json!({
                    "revision":revision,"action":"set_services","id":id,"services":services
                }))
                .unwrap(),
            ))
        };
        let spec = json!({"service":"sill","transport":"tcp","port":7455});
        assert!(set("missing", json!([spec])).is_err());
        assert!(set(B, json!([])).is_err());
        assert!(set(B, json!([spec, spec])).is_err());
        for (name, port) in [("bad.", 7455), ("http", 0)] {
            assert!(set(B, json!([{"service":name,"transport":"tcp","port":port}])).is_err());
        }
        let many = |count| {
            Value::Array(
                (0..count)
                    .map(|i| json!({"service":format!("s{i}"),"transport":"tcp","port":7455}))
                    .collect(),
            )
        };
        assert!(set(B, many(9)).is_err());
        publish(&center, B, "http", TCP, 8080, 60).unwrap();
        assert!(set(B, many(8)).is_err());
        assert!(set(B, json!([{"service":"http","transport":"tcp","port":80}])).is_err());
        let a = account(&center, A);
        let c = account(&center, C);
        let b = account(&center, B);
        let rev = center.private_network_policy().revision;
        let view = set(B, json!([spec])).unwrap();
        assert_eq!(view["auto_services"][B], json!([spec]));
        assert!(publish(&center, B, "sill", TCP, 80, 10).is_err());
        assert!(center
            .private_services_api(Some(ServiceChange::Withdraw {
                device_id: B.into(),
                service: "sill".into(),
                transport: TCP,
                port: 7455,
            }))
            .unwrap_err()
            .contains("automatic"));
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        let presence = b.wireguard_session();
        presence.authenticated("127.0.0.1:12345".parse().unwrap());
        let rows = resolve(&center, &a, rev, "sill", TCP).unwrap();
        assert_eq!(
            (rows.len(), rows[0].port, rows[0].ttl_seconds),
            (1, 7455, 5)
        );
        assert!(resolve(&center, &c, rev, "sill", TCP).unwrap().is_empty());
        assert_eq!(
            center.private_services_api(None).unwrap()["records"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        presence.disconnected();
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        let stored = Center::open(dir.path());
        assert_eq!(stored.devices.state.read().store.auto_services[B].len(), 1);
        set(B, json!([])).unwrap();
        assert!(center.devices.state.read().store.auto_services.is_empty());
        center.devices.set_private_policy_runtime(false);
        assert!(set(B, json!([spec])).is_err());
    }

    #[test]
    fn exact_directional_port_and_authenticated_generation() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path(), 3, false);
        let a = account(&center, A);
        let b = account(&center, B);
        let c = account(&center, C);
        let rev = center.private_network_policy().revision;
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        publish(&center, B, "sill", TCP, 7455, 60).unwrap();
        publish(&center, B, "sill", TCP, 443, 60).unwrap();
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        publish(&center, B, "sill", TCP, 7455, 60).unwrap();
        publish(&center, B, "sill", UDP, 7455, 60).unwrap();
        publish(&center, C, "sill", TCP, 7455, 60).unwrap();
        let result = resolve(&center, &a, rev, "sill", TCP).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].device_id, B);
        assert_eq!(result[0].port, 7455);
        assert_eq!(result[0].address, Ipv4Addr::new(10, 77, 0, 3));
        assert!(resolve(&center, &a, rev, "sill", UDP).unwrap().is_empty());
        assert!(resolve(&center, &a, rev, "unknown", TCP)
            .unwrap()
            .is_empty());
        assert!(resolve(&center, &b, rev, "sill", TCP).unwrap().is_empty());
        assert!(resolve(&center, &c, rev, "sill", TCP).unwrap().is_empty());
        let forged = Account::new(A.into(), "fixture-only".into(), a.address);
        assert!(resolve(&center, &forged, rev, "sill", TCP).is_none());
        let mut feed = a.clone();
        feed.rules_only = true;
        assert!(resolve(&center, &feed, rev, "sill", TCP).is_none());
        let mut deny = center.private_network_policy().spec();
        deny.rules.clear();
        let next = center.set_private_network_policy(rev, deny).unwrap();
        assert!(resolve(&center, &a, rev, "sill", TCP).is_none());
        assert!(resolve(&center, &a, next.revision, "sill", TCP)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn explicit_lease_expiry_replacement_revocation_and_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path(), 3, false);
        let a = account(&center, A);
        let rev = center.private_network_policy().revision;
        for (owner, label, port, ttl) in [
            ("unknown", "sill", 7455, 30),
            (B, "*", 7455, 30),
            (B, "sill.local", 7455, 30),
            (B, "Sill", 7455, 30),
            (B, "sill", 0, 30),
            (B, "sill", 7455, 0),
            (B, "sill", 7455, 301),
        ] {
            assert!(publish(&center, owner, label, TCP, port, ttl).is_err());
        }
        publish(&center, B, "sill", TCP, 7455, 60).unwrap();
        center
            .devices
            .state
            .write()
            .private_services
            .values_mut()
            .next()
            .unwrap()
            .expires = Instant::now();
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        publish(&center, B, "sill", TCP, 7455, 60).unwrap();
        for i in 1..MAX_PER_DEVICE {
            publish(&center, B, &format!("service-{i}"), TCP, 7455, 60).unwrap();
        }
        assert!(publish(&center, B, "overflow", TCP, 7455, 60).is_err());
        publish(&center, B, "sill", TCP, 7455, 90).unwrap();
        center
            .private_services_api(Some(ServiceChange::Withdraw {
                device_id: B.into(),
                service: "sill".into(),
                transport: TCP,
                port: 7455,
            }))
            .unwrap();
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        publish(&center, B, "sill", TCP, 7455, 60).unwrap();
        account(&center, B).revoked.send_replace(true);
        assert!(resolve(&center, &a, rev, "sill", TCP).unwrap().is_empty());
        assert!(publish(&center, B, "sill", TCP, 7455, 60).is_err());
        {
            let mut state = center.devices.state.write();
            let address = state.store.rows[B].address;
            state.store.rows.get_mut(C).unwrap().address = address;
        }
        assert!(publish(&center, C, "sill", TCP, 7455, 60).is_err());
        center.devices.detach("wireguard");
        assert!(resolve(&center, &a, rev, "sill", TCP).is_none());
    }

    #[test]
    fn bounded_group_acl_and_disable_no_resurrection_ha_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let center = fixture(dir.path(), 7, true);
        let ids: Vec<_> = (2..=7)
            .map(|i| format!("00000000-0000-0000-0000-{i:012}"))
            .collect();
        let a = account(&center, A);
        for owner in &ids {
            publish(&center, owner, "sill", TCP, 7455, 60).unwrap();
        }
        let rev = center.private_network_policy().revision;
        assert_eq!(
            resolve(&center, &a, rev, "sill", TCP).unwrap().len(),
            MAX_RESULTS
        );
        assert!(resolve(&center, &a, rev, "sill", UDP).unwrap().is_empty());
        assert!(Center::open(dir.path())
            .devices
            .state
            .read()
            .private_services
            .is_empty());
        let mut deny = center.private_network_policy().spec();
        deny.groups[0].mutual = false;
        let denied = center.set_private_network_policy(rev, deny).unwrap();
        assert!(resolve(&center, &a, denied.revision, "sill", TCP)
            .unwrap()
            .is_empty());
        let mut off = denied.spec();
        off.enabled = false;
        let disabled = center
            .set_private_network_policy(denied.revision, off)
            .unwrap();
        assert!(center.devices.state.read().private_services.is_empty());
        assert!(resolve(&center, &a, disabled.revision, "sill", TCP).is_none());
        assert!(publish(&center, B, "sill", TCP, 7455, 60).is_err());
        let mut on = disabled.spec();
        on.enabled = true;
        on.groups[0].mutual = true;
        let enabled = center
            .set_private_network_policy(disabled.revision, on)
            .unwrap();
        assert!(resolve(&center, &a, enabled.revision, "sill", TCP)
            .unwrap()
            .is_empty());
        publish(&center, B, "sill", TCP, 7455, 60).unwrap();
        center.devices.enable_private_ha_mode();
        assert!(publish(&center, B, "sill", TCP, 7455, 60).is_err());
        assert!(resolve(&center, &a, enabled.revision, "sill", TCP).is_none());
        let unavailable = center.private_services_api(None).unwrap();
        assert_eq!(unavailable["available"], json!(false));
        assert_eq!(unavailable["records"], json!([]));
    }

    #[tokio::test]
    async fn http_handler_validation_and_invalid_withdraw() {
        let dir = tempfile::tempdir().unwrap();
        let center = Arc::new(fixture(dir.path(), 2, false));
        assert!(center
            .private_services_api(Some(ServiceChange::Withdraw {
                device_id: B.into(),
                service: "sill".into(),
                transport: TCP,
                port: 0,
            }))
            .is_err());
        let make_req = |method: Method, body: Vec<u8>| {
            Request::builder()
                .method(method)
                .uri("/api/policy/private-services")
                .body(http_body_util::Full::new(hyper::body::Bytes::from(body)))
                .unwrap()
        };
        let wrong_method =
            handle_private_services(make_req(Method::PUT, vec![]), center.clone()).await;
        assert_eq!(wrong_method.status(), StatusCode::METHOD_NOT_ALLOWED);
        let bad_json =
            handle_private_services(make_req(Method::POST, b"{invalid".to_vec()), center.clone())
                .await;
        assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);
        let too_large =
            handle_private_services(make_req(Method::POST, vec![b'x'; MAX_REQUEST + 1]), center)
                .await;
        assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}

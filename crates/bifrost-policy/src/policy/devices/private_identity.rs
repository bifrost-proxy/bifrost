//! Cross-protocol private identity is an explicit credential association,
//! never inferred from a client-supplied name, IP, or rule-feed identity.
use super::*;
use std::net::Ipv4Addr;

fn proxy_protocol(protocol: &str) -> bool {
    matches!(protocol, "hysteria2" | "tuic" | "ss" | "trojan")
}

/// Opaque, credential-free identity capability captured after listener
/// authentication. This is not a port/route authorization: the bridge
/// must still apply directional ACLs and the live WireGuard generation
/// at every flow and queued packet boundary.
#[derive(Clone)]
pub struct PrivateIdentity {
    protocol: String,
    source_id: String,
    canonical_id: String,
    ip: Ipv4Addr,
    source_generation: watch::Sender<bool>,
    canonical_generation: watch::Sender<bool>,
    source_listener: watch::Sender<bool>,
    canonical_listener: watch::Sender<bool>,
}
impl PrivateIdentity {
    pub fn device_id(&self) -> &str {
        &self.canonical_id
    }
    pub fn address(&self) -> Ipv4Addr {
        self.ip
    }
    pub fn is_revoked(&self) -> bool {
        *self.source_generation.borrow()
            || *self.canonical_generation.borrow()
            || *self.source_listener.borrow()
            || *self.canonical_listener.borrow()
    }
    pub async fn revoked(&self) {
        let mut source = self.source_generation.subscribe();
        let mut canonical = self.canonical_generation.subscribe();
        let mut source_listener = self.source_listener.subscribe();
        let mut canonical_listener = self.canonical_listener.subscribe();
        tokio::select! {
            _ = source.wait_for(|revoked| *revoked) => (),
            _ = canonical.wait_for(|revoked| *revoked) => (),
            _ = source_listener.wait_for(|revoked| *revoked) => (),
            _ = canonical_listener.wait_for(|revoked| *revoked) => (),
        }
    }
}

struct Member<'a> {
    record: &'a Record,
    listener: &'a Listener,
    account: &'a Account,
}
struct Association<'a> {
    source: Member<'a>,
    device: Member<'a>,
    canonical_id: &'a str,
    ip: Ipv4Addr,
}

impl State {
    fn member(&self, protocol: &str, id: &str) -> Option<Member<'_>> {
        if self.broken || uuid::Uuid::parse_str(id).is_err() {
            return None;
        }
        let record = self.store.rows.get(id)?;
        let listener = self.listeners.get(protocol)?;
        let account = self.accounts.get(id)?;
        if record.protocol != protocol
            || !record.enabled
            || record.target == "deny"
            || !listener.accepts(record)
            || listener.has_startup(id)
            || account.rules_only
            || account.is_revoked()
            || *listener.epoch.borrow()
        {
            return None;
        }
        Some(Member {
            record,
            listener,
            account,
        })
    }

    fn canonical(&self, id: &str) -> Option<(Member<'_>, Ipv4Addr)> {
        let member = self.member("wireguard", id)?;
        if !matches!(
            &member.listener.endpoint,
            Endpoint::Wireguard {
                private_network: true,
                ..
            }
        ) {
            return None;
        }
        let IpAddr::V4(ip) = member.record.address? else {
            return None;
        };
        if ip.octets()[..3] != [10, 77, 0]
            || !(2..=254).contains(&ip.octets()[3])
            || self
                .store
                .rows
                .values()
                .filter(|r| r.address == Some(ip.into()))
                .count()
                != 1
        {
            return None;
        }
        Some((member, ip))
    }

    // Both endpoints are direct WireGuard accounts. Resolve and validate
    // them against the same listener epoch and account generation under one
    // read guard, without minting temporary cross-protocol identities.
    pub(super) fn live_wireguard(&self, account: &Account) -> bool {
        !account.rules_only
            && !account.is_revoked()
            && self.canonical(&account.id).is_some_and(|(device, ip)| {
                account.address == Some(ip.into())
                    && account.revoked.same_channel(&device.account.revoked)
            })
    }

    pub(super) fn canonical_service_identity(&self, id: &str) -> Option<PrivateIdentity> {
        let (device, ip) = self.canonical(id)?;
        Some(PrivateIdentity {
            protocol: "wireguard".into(),
            source_id: id.into(),
            canonical_id: id.into(),
            ip,
            source_generation: device.account.revoked.clone(),
            canonical_generation: device.account.revoked.clone(),
            source_listener: device.listener.epoch.clone(),
            canonical_listener: device.listener.epoch.clone(),
        })
    }

    fn association<'a>(&'a self, protocol: &str, source_id: &'a str) -> Option<Association<'a>> {
        let source = self.member(protocol, source_id)?;
        let canonical_id = if protocol == "wireguard" {
            source_id
        } else if proxy_protocol(protocol) && source.record.address.is_none() {
            self.store.private_bindings.get(source_id)?.as_str()
        } else {
            return None;
        };
        let (device, ip) = self.canonical(canonical_id)?;
        Some(Association {
            source,
            device,
            canonical_id,
            ip,
        })
    }

    pub(super) fn check_private_source(&self, id: &str) -> Result<&Record, String> {
        let record = self.store.rows.get(id).ok_or("Unknown proxy device")?;
        if uuid::Uuid::parse_str(id).is_err()
            || !proxy_protocol(&record.protocol)
            || record.address.is_some()
        {
            return Err("Only a managed proxy credential can be associated".into());
        }
        Ok(record)
    }

    pub(super) fn check_private_binding(&self, id: &str, canonical_id: &str) -> Result<(), String> {
        let record = self.check_private_source(id)?;
        if self.member(&record.protocol, id).is_none() {
            return Err("Proxy credential unavailable".into());
        }
        if self.canonical(canonical_id).is_none() {
            return Err("Private WireGuard device unavailable".into());
        }
        Ok(())
    }
}
impl Devices {
    /// Requires the actual authenticated Account object returned by accounts(),
    /// not merely its public ID. Bootstrap credentials and rules-only TUIC
    /// aliases cannot produce a private identity.
    pub fn private_identity(
        &self,
        protocol: &str,
        authenticated: &Account,
    ) -> Option<PrivateIdentity> {
        if authenticated.rules_only || authenticated.is_revoked() {
            return None;
        }
        let state = self.state.read();
        let assoc = state.association(protocol, &authenticated.id)?;
        if !authenticated
            .revoked
            .same_channel(&assoc.source.account.revoked)
        {
            return None;
        }
        Some(PrivateIdentity {
            protocol: protocol.into(),
            source_id: authenticated.id.clone(),
            canonical_id: assoc.canonical_id.into(),
            ip: assoc.ip,
            source_generation: assoc.source.account.revoked.clone(),
            canonical_generation: assoc.device.account.revoked.clone(),
            source_listener: assoc.source.listener.epoch.clone(),
            canonical_listener: assoc.device.listener.epoch.clone(),
        })
    }

    /// Live revalidation is required for both newly created and queued flows:
    /// token validity alone does not prove the destination is still authorized.
    pub fn validate_private_identity(&self, identity: &PrivateIdentity) -> bool {
        self.state.read().validate_identity(identity)
    }

    /// Hold the same read lock that account/listener mutation takes for
    /// writing. The action must be synchronous and must not reenter policy.
    pub(in crate::policy) fn with_private_identity_delivery<R>(
        &self,
        source: &PrivateIdentity,
        target: Option<&PrivateIdentity>,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let state = self.state.read();
        if !state.validate_identity(source)
            || target.is_some_and(|target| !state.validate_identity(target))
        {
            return None;
        }
        Some(action())
    }
}

impl State {
    pub(super) fn validate_identity(&self, identity: &PrivateIdentity) -> bool {
        if identity.is_revoked() {
            return false;
        }
        self.association(&identity.protocol, &identity.source_id)
            .is_some_and(|assoc| {
                assoc.canonical_id == identity.canonical_id
                    && assoc.ip == identity.ip
                    && identity
                        .source_generation
                        .same_channel(&assoc.source.account.revoked)
                    && identity
                        .canonical_generation
                        .same_channel(&assoc.device.account.revoked)
                    && identity
                        .source_listener
                        .same_channel(&assoc.source.listener.epoch)
                    && identity
                        .canonical_listener
                        .same_channel(&assoc.device.listener.epoch)
                    && !identity.is_revoked()
            })
    }
}

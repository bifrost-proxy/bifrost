//! Credential-free projection and read-side generation fence for the
//! optional shared gateway authority. Not an HTTP/API secret export.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PrivateHaRow {
    pub id: String,
    pub protocol: String,
    pub name: String,
    pub target: String,
    pub enabled: bool,
    pub address: Option<IpAddr>,
}

/// Unserializable process-local guard. Listener replacement must invalidate
/// queued traffic even when durable row revision and service key match.
pub struct PrivateHaGuard {
    revision: u64,
    listeners: Vec<(String, watch::Sender<bool>)>,
}
pub struct PrivateHaProjection {
    pub revision: u64,
    pub credential_commitment: [u8; 32],
    pub gateway_public_key: String,
    pub reserved: Vec<IpAddr>,
    pub rows: Vec<PrivateHaRow>,
    pub bindings: BTreeMap<String, String>,
    pub guard: PrivateHaGuard,
}

/// Keyed, domain/network/revision-separated credential commitment. Raw
/// credentials and unkeyed password hashes never enter exported snapshots.
fn credential_commitment(
    state: &State,
    listener: &Listener,
    network: u128,
    key: &[u8; 32],
) -> Option<[u8; 32]> {
    use ring::hmac;
    if network == 0 || *key == [0; 32] {
        return None;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&key);
    fn field(ctx: &mut hmac::Context, bytes: &[u8]) {
        ctx.update(&(bytes.len() as u64).to_be_bytes());
        ctx.update(bytes);
    }
    field(&mut ctx, b"bifrost/private-ha/credential-commitment/v1");
    field(&mut ctx, &network.to_be_bytes());
    field(&mut ctx, &state.store.revision.to_be_bytes());
    let Endpoint::Wireguard { public_key, .. } = &listener.endpoint else {
        return None;
    };
    field(&mut ctx, public_key.as_bytes());
    field(&mut ctx, &(state.store.rows.len() as u64).to_be_bytes());
    for (id, row) in &state.store.rows {
        field(&mut ctx, id.as_bytes());
        field(&mut ctx, row.protocol.as_bytes());
        field(&mut ctx, row.secret.as_bytes());
        match &row.feed_secret {
            Some(secret) => {
                field(&mut ctx, &[1]);
                field(&mut ctx, secret.as_bytes());
            }
            None => field(&mut ctx, &[0]),
        }
    }
    let mut bootstrap = listener.bootstrap.iter().collect::<Vec<_>>();
    bootstrap.sort_by(|a, b| a.id.cmp(&b.id));
    if bootstrap.windows(2).any(|w| w[0].id == w[1].id) {
        return None;
    }
    field(&mut ctx, &(bootstrap.len() as u64).to_be_bytes());
    for account in bootstrap {
        field(&mut ctx, account.id.as_bytes());
        field(&mut ctx, account.secret.as_bytes());
        field(&mut ctx, &[u8::from(account.rules_only)]);
        match account.address {
            Some(ip) => {
                field(&mut ctx, &[1]);
                field(&mut ctx, ip.to_string().as_bytes());
            }
            None => field(&mut ctx, &[0]),
        }
    }
    ctx.sign().as_ref().try_into().ok()
}

impl Devices {
    /// Capture public device metadata under the store lock. Credential
    /// identity generation is the durable mutation revision of the store:
    /// cluster operators must replicate the exact credential store, never
    /// independently provision copies with matching revision numbers.
    pub fn private_ha_projection(
        &self,
        network: u128,
        key: &[u8; 32],
    ) -> Option<PrivateHaProjection> {
        let state = self.state.read();
        if state.broken
            || !self.private_network_reserved()
            || state.store.rows.values().any(|r| r.private_only)
        {
            return None;
        }
        let listener = state.listeners.get("wireguard")?;
        let Endpoint::Wireguard {
            public_key,
            reserved,
            private_network: true,
        } = &listener.endpoint
        else {
            return None;
        };
        if state.listeners.values().any(|l| *l.epoch.borrow()) {
            return None;
        }
        Some(PrivateHaProjection {
            revision: state.store.revision,
            credential_commitment: credential_commitment(&state, listener, network, key)?,
            gateway_public_key: public_key.clone(),
            reserved: reserved.clone(),
            rows: state
                .store
                .rows
                .iter()
                .map(|(id, row)| PrivateHaRow {
                    id: id.clone(),
                    protocol: row.protocol.clone(),
                    name: row.name.clone(),
                    target: row.target.clone(),
                    // Only store fields here; per-gateway live availability
                    // must not change the canonical committed payload.
                    enabled: row.enabled,
                    address: row.address,
                })
                .collect(),
            bindings: state.store.private_bindings.clone(),
            guard: PrivateHaGuard {
                revision: state.store.revision,
                listeners: state
                    .listeners
                    .iter()
                    .map(|(p, l)| (p.clone(), l.epoch.clone()))
                    .collect(),
            },
        })
    }

    /// Keep local device revision/listener generations stable through the
    /// short synchronous callback. No policy/device re-entry or await.
    pub(in crate::policy) fn with_private_ha_guard<R>(
        &self,
        guard: &PrivateHaGuard,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let state = self.state.read();
        if state.broken
            || state.store.revision != guard.revision
            || guard.listeners.len() != state.listeners.len()
            || !self.private_network_reserved()
            || !state.listeners.get("wireguard").is_some_and(|l| {
                matches!(
                    l.endpoint,
                    Endpoint::Wireguard {
                        private_network: true,
                        ..
                    }
                )
            })
            || guard.listeners.iter().any(|(p, epoch)| {
                *epoch.borrow()
                    || state
                        .listeners
                        .get(p)
                        .is_none_or(|current| !epoch.same_channel(&current.epoch))
            })
        {
            return None;
        }
        Some(action())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sanitized_snapshot_and_listener_revision_guard() {
        let dev = Devices::default();
        let endpoint = || Endpoint::Wireguard {
            public_key: "public-only".into(),
            reserved: vec![],
            private_network: true,
        };
        assert!(dev.private_ha_projection(9, &[7; 32]).is_none());
        dev.attach("wireguard", 1, endpoint(), vec![]);
        {
            let mut state = dev.state.write();
            state.store.revision = 5;
            state.store.rows.insert(
                "00000000-0000-0000-0000-000000000001".into(),
                Record {
                    protocol: "wireguard".into(),
                    name: "Mac".into(),
                    target: "inherit".into(),
                    enabled: true,
                    secret: "SHOULD_NEVER_EXPORT_1".into(),
                    feed_secret: Some("SHOULD_NEVER_EXPORT_2".into()),
                    address: Some(IpAddr::from([10, 77, 0, 2])),
                    private_only: false,
                },
            );
        }
        let first = dev.private_ha_projection(9, &[7; 32]).unwrap();
        let serialized = serde_json::to_string(&first.rows).unwrap();
        assert!(!serialized.contains("SHOULD_NEVER_EXPORT"));
        assert_eq!(first.revision, 5);
        assert_eq!(dev.with_private_ha_guard(&first.guard, || 42), Some(42));
        dev.attach("wireguard", 1, endpoint(), vec![]);
        assert!(dev.with_private_ha_guard(&first.guard, || ()).is_none());
        let replacement = dev.private_ha_projection(9, &[7; 32]).unwrap();
        assert_eq!(replacement.rows, first.rows);
        assert_eq!(
            replacement.credential_commitment,
            first.credential_commitment
        );
        assert_ne!(
            dev.private_ha_projection(9, &[8; 32])
                .unwrap()
                .credential_commitment,
            first.credential_commitment
        );
        assert_ne!(
            dev.private_ha_projection(10, &[7; 32])
                .unwrap()
                .credential_commitment,
            first.credential_commitment
        );
        assert!(dev.private_ha_projection(9, &[0; 32]).is_none());
        dev.state
            .write()
            .store
            .rows
            .values_mut()
            .next()
            .unwrap()
            .secret = "DIVERGENT".into();
        let divergent = dev.private_ha_projection(9, &[7; 32]).unwrap();
        assert_eq!(divergent.revision, first.revision);
        assert_eq!(divergent.rows, first.rows);
        assert_ne!(divergent.credential_commitment, first.credential_commitment);
        dev.state
            .write()
            .store
            .rows
            .values_mut()
            .next()
            .unwrap()
            .feed_secret = Some("DIVERGENT_FEED".into());
        assert_ne!(
            dev.private_ha_projection(9, &[7; 32])
                .unwrap()
                .credential_commitment,
            divergent.credential_commitment
        );

        dev.state.write().store.revision += 1;
        assert!(dev
            .with_private_ha_guard(&replacement.guard, || ())
            .is_none());
        dev.detach("wireguard");
        assert!(dev.private_ha_projection(9, &[7; 32]).is_none());
    }
}

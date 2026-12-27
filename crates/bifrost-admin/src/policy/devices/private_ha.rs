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
    pub gateway_public_key: String,
    pub reserved: Vec<IpAddr>,
    pub rows: Vec<PrivateHaRow>,
    pub bindings: BTreeMap<String, String>,
    pub guard: PrivateHaGuard,
}

impl Devices {
    /// Capture public device metadata under the store lock. Credential
    /// identity generation is the durable mutation revision of the store:
    /// cluster operators must replicate the exact credential store, never
    /// independently provision copies with matching revision numbers.
    pub fn private_ha_projection(&self) -> Option<PrivateHaProjection> {
        let state = self.state.read();
        if state.broken || !self.private_network_reserved() {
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
        assert!(dev.private_ha_projection().is_none());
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
                },
            );
        }
        let first = dev.private_ha_projection().unwrap();
        let serialized = serde_json::to_string(&first.rows).unwrap();
        assert!(!serialized.contains("SHOULD_NEVER_EXPORT"));
        assert_eq!(first.revision, 5);
        assert_eq!(dev.with_private_ha_guard(&first.guard, || 42), Some(42));
        dev.attach("wireguard", 1, endpoint(), vec![]);
        assert!(dev.with_private_ha_guard(&first.guard, || ()).is_none());
        let replacement = dev.private_ha_projection().unwrap();
        assert_eq!(replacement.rows, first.rows);
        dev.state.write().store.revision += 1;
        assert!(dev
            .with_private_ha_guard(&replacement.guard, || ())
            .is_none());
        dev.detach("wireguard");
        assert!(dev.private_ha_projection().is_none());
    }
}

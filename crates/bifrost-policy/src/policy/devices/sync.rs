use super::*;
use crate::policy::profile_sync::{self, Manifest, Mode, Request, Settings, Snapshot};

impl Center {
    // Take locks in the same order as policy publication. No network I/O under locks.
    pub fn sync_response(
        &self,
        protocol: &str,
        auth: &Account,
        query: &Request,
    ) -> Option<Vec<u8>> {
        let view = self.current.read();
        let state = self.devices.state.read();
        let signed = state.accounts.get(&auth.id)?;
        if view.broken
            || state.broken
            || auth.is_revoked()
            || auth.rules_only
            || !signed.revoked.same_channel(&auth.revoked)
            || state.store.rows.get(&auth.id)?.protocol != protocol
        {
            return None;
        }
        let id = state.store.owner(&auth.id).unwrap_or(&auth.id);
        let row = state.store.rows.get(id)?;
        let listener = state.listeners.get(&row.protocol)?;
        if !row.enabled
            || row.target == "deny"
            || listener.has_startup(id)
            || !listener.accepts(row)
            || *listener.epoch.borrow()
        {
            return None;
        }
        let pair = state.store.pairs.get(id);
        let private = if row.private_only {
            Some((id, row))
        } else if let Some(p) = pair {
            Some((&p.id, state.store.rows.get(&p.id)?))
        } else {
            None
        };
        if private.is_some_and(|(k, r)| {
            state.private_endpoint(k, r).is_none()
                || !state.private_policy_snapshot.enabled
                || !self.devices.private_policy_runtime()
                || self.devices.private_ha_mode()
        }) {
            return None;
        }
        if row.protocol == "wireguard" && !row.private_only {
            return None;
        }
        let doc = &view.document;
        let settings = doc.sync_for(&row.protocol, id).unwrap_or(&Settings {
            mode: Mode::RulesOnly,
            interval_seconds: 900,
            template: None,
        });
        let generation = view.revision.checked_add(state.store.revision)?;
        if let Request::Receipt(receipt) = query {
            if receipt.target > generation || receipt.active > generation {
                return None;
            }
            let mut reports = self.receipts.lock();
            let key = format!("{}/{id}", row.protocol);
            if reports.len() >= 4096 && !reports.contains_key(&key) {
                reports.retain(|k, _| {
                    k.split_once('/')
                        .is_some_and(|(_, id)| state.store.rows.contains_key(id))
                });
                if reports.len() >= 4096 {
                    return None;
                }
            }
            if reports
                .get(&key)
                .is_none_or(|r| r.client != receipt.client || r.sequence < receipt.sequence)
            {
                reports.insert(key, receipt.clone());
            }
            return Some(b"{}".to_vec());
        }
        let bytes = if settings.mode == Mode::Full {
            let bound = state.store.private_bindings.get(id);
            if let Some(peer) = bound {
                state.check_private_binding(id, peer).ok()?
            }
            let snapshot = build(
                doc,
                id,
                row,
                settings,
                pair,
                private.map(|(_, p)| p),
                bound.is_some(),
            )?;
            serde_json::to_vec(&snapshot)
                .ok()
                .filter(|b| b.len() <= profile_sync::LIMIT)?
        } else {
            vec![]
        };
        if let Request::Snapshot(g) = query {
            return (*g == generation && !bytes.is_empty()).then_some(bytes);
        }
        let manifest = Manifest {
            instance: format!("{}/{id}", row.protocol),
            generation,
            mode: settings.mode,
            interval_seconds: settings.interval_seconds,
            digest: profile_sync::digest(&bytes),
        };
        serde_json::to_vec(&manifest).ok()
    }
}

fn build(
    doc: &Document,
    id: &str,
    row: &Record,
    settings: &Settings,
    pair: Option<&managed::Pair>,
    private: Option<&Record>,
    bound: bool,
) -> Option<Snapshot> {
    let t = settings.template.clone().unwrap_or_default();
    let mut snapshot = Snapshot {
        profile: Value::Null,
        gateway_port: t.gateway_port,
        wireguard_port: t.wireguard_port,
        keepalive: t.keepalive,
        peer: private
            .and_then(|p| p.wireguard_public_identity())
            .map(|p| STANDARD.encode(p)),
        sources: Value::Null,
    };
    if row.private_only {
        snapshot.gateway_port = None;
        return Some(snapshot);
    }
    // Start from the same credential-free base as initial export. Credentials and
    // trust roots never enter this object, even transiently.
    let mut cfg: Value = serde_json::from_str(include_str!("sing-box.json")).ok()?;
    if let Some(v) = t.final_dns {
        cfg["dns"]["final"] = json!(v)
    }
    if let Some(v) = t.final_outbound {
        cfg["route"]["final"] = json!(v)
    }
    if let Some(v) = t.route_rules {
        cfg["route"]["rules"] = json!(v)
    }
    if let Some(v) = t.dns_rules {
        cfg["dns"]["rules"] = json!(v)
    }
    if let Some(v) = t.route_exclude_address {
        cfg["inbounds"][0]["route_exclude_address"] = json!(v)
    }
    if let Some(pair) = pair {
        export::private_routes(&mut cfg, "private-network");
        // Network::routes needs the endpoint for detour/system flags, but the
        // installed identity owns these flags. Only project its inbound rules.
        cfg["endpoints"] = json!([{"peers":[{}]}]);
        pair.network.routes(&mut cfg);
        cfg.as_object_mut()?.remove("endpoints");
    } else if bound {
        export::private_routes(&mut cfg, "gateway")
    }
    export::attach_feeds(&mut cfg);
    let sets = &mut cfg["route"]["rule_set"];
    snapshot.sources = sets.clone();
    for set in sets.as_array_mut()? {
        let uri = set["url"].as_str()?.parse().ok()?;
        let (_, bytes) = super::super::tuic::render(doc, &uri, &row.protocol, id).ok()?;
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        *set = json!({"type":"inline","tag":set["tag"],"rules":v["rules"]});
    }
    snapshot.profile = cfg;
    Some(snapshot)
}

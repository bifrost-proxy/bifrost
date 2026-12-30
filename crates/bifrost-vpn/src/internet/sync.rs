//! One writer per session. Neither an interrupted trial nor an unsuccessful
//! preflight ever replaces the saved, confirmed slot.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_proxy::vpn_egress::profile_sync::{
    self as wire, Manifest, Mode, Outcome, Receipt, Request, Snapshot,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
};
mod transport;
pub(crate) use transport::Pipe;
use transport::{PrivateTransport, Transport};
fn bad() -> io::Error {
    invalid("Invalid or unavailable managed VPN profile")
}
#[derive(Clone, Default)]
pub(crate) struct Status(Arc<std::sync::RwLock<Value>>);
impl Serialize for Status {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.read().unwrap().serialize(s)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Version {
    generation: u64,
    snapshot: Snapshot,
}
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    original: String,
    client: u64,
    sequence: u64,
    latest: Option<Manifest>,
    active: Option<Version>,
    previous: Option<Version>,
    rules: Option<Value>,
    pending: Option<u64>,
    isolated: Option<u64>,
    outcome: Option<Outcome>,
    receipt: Option<Receipt>,
}
impl Saved {
    fn generation(&self) -> u64 {
        self.active.as_ref().map_or(0, |v| v.generation)
    }
    fn observe(&mut self, m: &Manifest) -> io::Result<()> {
        if let Some(last) = &self.latest {
            if m.instance != last.instance
                || m.generation < last.generation
                || (m.generation == last.generation && m != last)
            {
                return Err(bad());
            }
        }
        self.latest = Some(m.clone());
        Ok(())
    }
    fn report(&mut self, outcome: Outcome) {
        self.outcome = Some(outcome);
        self.sequence = self.sequence.saturating_add(1);
        self.receipt = Some(Receipt {
            target: self.latest.as_ref().map_or(0, |m| m.generation),
            active: self.generation(),
            client: self.client,
            sequence: self.sequence,
            outcome,
        });
    }
}
pub(crate) struct State {
    path: PathBuf,
    base: Value,
    saved: Saved,
    status: Status,
}
pub(crate) fn remove(dest: &Path) -> io::Result<()> {
    let path = dest.with_extension("sync.json");
    if path.try_exists()? {
        fs::remove_file(path)?
    }
    Ok(())
}
impl State {
    pub fn open(dir: &Path, name: &str, p: &profile::Profile) -> io::Result<Option<Self>> {
        let dest = profile::path(dir, name)?;
        let bytes = profile::bytes(&dest)?;
        let base = profile::decode(&bytes)?;
        let path = dest.with_extension("sync.json");
        let managed = base["route"]["rule_set"].as_array().is_some_and(|a| {
            a.iter().any(|s| {
                s["url"]
                    .as_str()
                    .is_some_and(|url| url.starts_with("http://rules.bifrost.invalid/v1/rules?"))
            })
        });
        let private =
            p.keys.is_some() && p.gateway.is_none() && base["dns"]["final"] == "private-dns";
        if !(managed || private) {
            return Ok(None);
        }
        if p.peers.wide || !p.peers.members.is_empty() {
            return Err(invalid(
                "Managed sync requires a single private WireGuard subnet",
            ));
        }
        let original = wire::digest(&bytes);
        let saved = if path.try_exists()? {
            let mut b = vec![];
            fs::File::open(&path)?
                .take((3 * wire::LIMIT + 1) as u64)
                .read_to_end(&mut b)?;
            let state: Saved = serde_json::from_slice(&b).map_err(|_| bad())?;
            if state.original != original {
                return Err(bad());
            }
            state
        } else {
            Saved {
                original,
                client: rand::random(),
                sequence: 0,
                latest: None,
                active: None,
                previous: None,
                rules: None,
                pending: None,
                isolated: None,
                outcome: None,
                receipt: None,
            }
        };
        Ok(Some(Self {
            path,
            base,
            saved,
            status: Status::default(),
        }))
    }
    fn persist(&self, saved: &Saved) -> io::Result<()> {
        let dir = self.path.parent().ok_or_else(bad)?;
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        let bytes = serde_json::to_vec(saved)?;
        if bytes.len() > 3 * wire::LIMIT {
            return Err(bad());
        }
        f.write_all(&bytes)?;
        f.as_file().sync_all()?;
        f.persist(&self.path).map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }
    fn display(&self, phase: &str) {
        let m = self.saved.latest.as_ref();
        *self.status.0.write().unwrap() = json!({"phase":phase,"mode":m.map(|v|v.mode),"target":m.map(|v|v.generation),"active":self.saved.generation(),"interval_seconds":m.map(|v|v.interval_seconds)});
    }
    fn assemble(&self, v: Option<&Version>, remote: bool) -> io::Result<profile::Profile> {
        let mut cfg = self.base.clone();
        if let Some(v) = v {
            let s = &v.snapshot;
            let original = profile::parse(&serde_json::to_vec(&self.base)?)?;
            let public = original.keys.as_ref().map(|(secret, _)| {
                STANDARD.encode(boringtun::x25519::PublicKey::from(secret).as_bytes())
            });
            if public != s.peer {
                return Err(bad());
            }
            if original.gateway.is_some() {
                let mut gateway = cfg["outbounds"]
                    .as_array()
                    .and_then(|a| {
                        a.iter()
                            .find(|o| o["tag"] == original.gateway.as_ref().unwrap().tag)
                    })
                    .cloned()
                    .ok_or_else(bad)?;
                if let Some(port) = s.gateway_port {
                    gateway["server_port"] = json!(port)
                }
                // Never allow a snapshot to introduce a second identity or a credential
                // destination. Keep all gateway and private identity fields from import.
                let mut next = s.profile.clone();
                let out = next["outbounds"].as_array_mut().ok_or_else(bad)?;
                if out.iter().any(|o| o["type"] != "direct") {
                    return Err(bad());
                }
                for entry in cfg["outbounds"].as_array().ok_or_else(bad)? {
                    if entry["type"] == "direct" {
                        continue;
                    }
                    out.push(if entry["tag"] == gateway["tag"] {
                        gateway.clone()
                    } else {
                        entry.clone()
                    });
                }
                // The OS interfaces belong to the import, never to a remote update.
                if let Some(adapters) = cfg.get("inbounds") {
                    next["inbounds"] = adapters.clone();
                } else {
                    next.as_object_mut().ok_or_else(bad)?.remove("inbounds");
                }
                if !next["route"].is_object()
                    || next["route"]["rule_set"]
                        .as_array()
                        .is_none_or(|sets| sets.iter().any(|s| s["type"] != "inline"))
                {
                    return Err(bad());
                }
                let sources = s.sources.as_array().ok_or_else(bad)?;
                if sources.iter().any(|source| {
                    !source["url"].as_str().is_some_and(|url| {
                        url.starts_with("http://rules.bifrost.invalid/v1/rules?")
                    })
                }) {
                    return Err(bad());
                }
                if remote {
                    next["route"]["rule_set"] = s.sources.clone()
                }
                next["endpoints"] = cfg["endpoints"].take();
                if next["endpoints"].is_null() {
                    next.as_object_mut().unwrap().remove("endpoints");
                }
                cfg = next;
            } else if !s.profile.is_null() || s.gateway_port.is_some() {
                return Err(bad());
            }
            if public.is_some() {
                let peer = &mut cfg["endpoints"][0]["peers"][0];
                if let Some(port) = s.wireguard_port {
                    peer["port"] = json!(port)
                }
                if let Some(interval) = s.keepalive {
                    peer["persistent_keepalive_interval"] = json!(interval)
                }
            }
        }
        if !remote && v.map_or(0, |v| v.generation) == self.saved.generation() {
            if let Some(rules) = &self.saved.rules {
                cfg["route"]["rule_set"] = rules.clone();
            }
        }
        let mut p = profile::parse(&serde_json::to_vec(&cfg)?)?;
        if v.is_some() && p.keys.is_some() {
            let imported = profile::parse(&serde_json::to_vec(&self.base)?)?;
            if imported.plan.restricted
                && (!p.plan.restricted
                    || p.plan
                        .inbound
                        .iter()
                        .any(|rule| !imported.plan.inbound.contains(rule)))
            {
                return Err(bad());
            }
        }
        p.sync_status = self.status.clone();
        Ok(p)
    }
}

mod lifecycle;

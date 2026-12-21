//! Aggregate counters, independent of capture retention. Only authenticated
//! bindings supply device names. A shared client IP is never a device identity.
mod persistence;
pub use persistence::UsageWriter;
mod vpn;
use crate::TrafficRecord;
use lru::LruCache;
use parking_lot::Mutex;
use serde::Serialize;
use std::{collections::HashMap, num::NonZeroUsize, sync::Arc, time::Instant};
pub use vpn::Transport;

const KEYS: usize = 4096;
const WINDOW: usize = 3;
const TRACKED: usize = 16384;
type Counter = Arc<Mutex<Bucket>>;

#[derive(Clone, Copy, Default, Serialize, PartialEq, Eq, Debug)]
pub struct Totals {
    pub(crate) requests: u64,
    pub(crate) flows: u64,
    pub(crate) upload_bytes: u64,
    pub(crate) download_bytes: u64,
    pub(crate) upload_bps: u64,
    pub(crate) download_bps: u64,
}

impl Totals {
    fn active(self) -> bool {
        self.requests != 0 || self.flows != 0 || self.upload_bytes != 0 || self.download_bytes != 0
    }
}

#[derive(Default)]
struct Bucket {
    totals: Totals,
    recent: [(u64, u64, u64); WINDOW],
}
impl Bucket {
    fn add(&mut self, second: u64, up: u64, down: u64) {
        self.totals.upload_bytes = self.totals.upload_bytes.saturating_add(up);
        self.totals.download_bytes = self.totals.download_bytes.saturating_add(down);
        let slot = &mut self.recent[second as usize % WINDOW];
        if slot.0 != second {
            *slot = (second, 0, 0);
        }
        slot.1 += up;
        slot.2 += down;
    }
    fn read(&self, now: u64) -> Totals {
        let mut t = self.totals;
        for &(second, up, down) in &self.recent {
            if now.saturating_sub(second) < WINDOW as u64 {
                t.upload_bps += up;
                t.download_bps += down;
            }
        }
        t.upload_bps /= WINDOW as u64;
        t.download_bps /= WINDOW as u64;
        t
    }
}

#[derive(Default)]
struct Group {
    keys: HashMap<String, Counter>,
    unknown: Counter,
    overflow: Counter,
}
impl Group {
    fn get(&mut self, key: Option<&str>) -> Counter {
        let Some(key) = key.filter(|k| !k.is_empty()) else {
            return self.unknown.clone();
        };
        if let Some(v) = self.keys.get(key) {
            return v.clone();
        }
        if self.keys.len() >= KEYS || key.len() > 512 {
            return self.overflow.clone();
        }
        self.keys.entry(key.to_owned()).or_default().clone()
    }
    fn clear(&mut self) {
        // Active tunnels still hold these counters. Reset them in place so the
        // next packet appears without re-counting a connection or its history.
        self.keys.retain(|_, counter| {
            *counter.lock() = Bucket::default();
            Arc::strong_count(counter) > 1
        });
        *self.unknown.lock() = Bucket::default();
        *self.overflow.lock() = Bucket::default();
    }
    fn rows(&self, now: u64) -> Vec<Row> {
        let mut rows: Vec<_> = self
            .keys
            .iter()
            .map(|(k, v)| Row {
                name: Some(k.clone()),
                overflow: false,
                totals: v.lock().read(now),
            })
            .collect();
        for (counter, overflow) in [(&self.unknown, false), (&self.overflow, true)] {
            let totals = counter.lock().read(now);
            if totals.active() {
                rows.push(Row {
                    name: None,
                    overflow,
                    totals,
                });
            }
        }
        rows.retain(|row| row.totals.active());
        rows.sort_unstable_by_key(|r| {
            std::cmp::Reverse(
                r.totals
                    .upload_bytes
                    .saturating_add(r.totals.download_bytes),
            )
        });
        rows
    }
}

#[derive(Serialize)]
pub struct Row {
    name: Option<String>,
    overflow: bool,
    #[serde(flatten)]
    totals: Totals,
}
#[derive(Serialize)]
pub struct Snapshot {
    total: Totals,
    window_seconds: usize,
    accounts: Vec<Row>,
    devices: Vec<Row>,
    hosts: Vec<Row>,
    client_ips: Vec<Row>,
}

#[derive(Clone)]
pub struct Meter {
    start: Instant,
    counters: [Counter; 5],
    live: Option<Arc<vpn::Live>>,
    protocol: Option<Arc<vpn::ProtocolMeter>>,
}
impl Meter {
    pub fn add(&self, up: u64, down: u64) {
        if up == 0 && down == 0 {
            return;
        }
        if let Some(live) = &self.live {
            live.add(up, down);
        }
        if let Some(protocol) = &self.protocol {
            protocol.add(up, down);
        }
        let second = self.start.elapsed().as_secs();
        // Hold the total through all four additions so a checkpoint or clear
        // cannot split a packet across two generations of counters.
        let mut total = self.counters[0].lock();
        total.add(second, up, down);
        for counter in &self.counters[1..] {
            counter.lock().add(second, up, down);
        }
    }
}
struct Request {
    meter: Meter,
    up: u64,
    down: u64,
}
struct State {
    start: Instant,
    total: Counter,
    accounts: Group,
    devices: Group,
    hosts: Group,
    ips: Group,
    requests: LruCache<String, Request>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            total: Counter::default(),
            accounts: Group::default(),
            devices: Group::default(),
            hosts: Group::default(),
            ips: Group::default(),
            requests: LruCache::new(NonZeroUsize::new(TRACKED).unwrap()),
        }
    }
}
impl State {
    fn begin(&mut self, identity: Identity<'_>, flow: bool) -> Meter {
        let host = identity.host.trim_end_matches('.').to_ascii_lowercase();
        let counters = [
            self.total.clone(),
            self.accounts.get(identity.account),
            self.devices.get(identity.device),
            self.hosts.get(Some(&host)),
            self.ips.get(Some(identity.client_ip)),
        ];
        for counter in &counters {
            let mut b = counter.lock();
            if flow {
                b.totals.flows = b.totals.flows.saturating_add(1);
            } else {
                b.totals.requests = b.totals.requests.saturating_add(1);
            }
        }
        Meter {
            start: self.start,
            counters,
            live: None,
            protocol: None,
        }
    }
    fn request(&mut self, id: &str, identity: Identity<'_>, flow: bool) {
        if !self.requests.contains(id) {
            let meter = self.begin(identity, flow);
            self.requests.put(
                id.to_string(),
                Request {
                    meter,
                    up: 0,
                    down: 0,
                },
            );
        }
    }
}

#[derive(Clone, Copy)]
pub struct Identity<'a> {
    pub account: Option<&'a str>,
    pub device: Option<&'a str>,
    pub host: &'a str,
    pub client_ip: &'a str,
}
#[derive(Default)]
pub struct Usage {
    state: Mutex<State>,
    store: Mutex<Option<persistence::Store>>,
}
impl Usage {
    pub fn flow(&self, identity: Identity<'_>) -> Meter {
        self.state.lock().begin(identity, true)
    }
    pub fn register(&self, id: &str, identity: Identity<'_>) {
        self.state.lock().request(id, identity, false);
    }

    // Records are cumulative snapshots. A late timing, app or header update
    // must never count the same bytes or request twice.
    pub(crate) fn observe(&self, r: &TrafficRecord, before: Option<(usize, usize)>) {
        if before == Some((r.upload_bytes, r.download_bytes)) {
            return;
        }
        let mut state = self.state.lock();
        if before.is_none() {
            state.request(
                &r.id,
                Identity {
                    account: r.account_name.as_deref(),
                    device: None,
                    host: &r.host,
                    client_ip: &r.client_ip,
                },
                r.is_tunnel,
            );
        }
        if let Some(req) = state.requests.get_mut(&r.id) {
            // SQLite can fall back to request/response size (including headers)
            // when a body has zero bytes. Never import that estimate during
            // an unrelated timing, status or opposite-direction update.
            let up = if before.is_some_and(|(up, _)| up == r.upload_bytes) {
                req.up
            } else {
                r.upload_bytes as u64
            };
            let down = if before.is_some_and(|(_, down)| down == r.download_bytes) {
                req.down
            } else {
                r.download_bytes as u64
            };
            req.meter
                .add(up.saturating_sub(req.up), down.saturating_sub(req.down));
            req.up = req.up.max(up);
            req.down = req.down.max(down);
        }
    }
    pub fn progress(&self, id: &str, up: u64, down: u64) {
        if let Some(req) = self.state.lock().requests.get_mut(id) {
            req.up += up;
            req.down += down;
            req.meter.add(up, down);
        }
    }
    pub(crate) fn clear(&self) -> std::io::Result<()> {
        let mut store = self.store.lock();
        if let Some(store) = store.as_mut() {
            store.reset()?;
        }
        let mut state = self.state.lock();
        state.requests.clear();
        let counter = state.total.clone();
        let mut total = counter.lock();
        *total = Bucket::default();
        state.accounts.clear();
        state.devices.clear();
        state.hosts.clear();
        state.ips.clear();
        Ok(())
    }
    pub(crate) fn totals(&self) -> Totals {
        let s = self.state.lock();
        let totals = s.total.lock().read(s.start.elapsed().as_secs());
        totals
    }
    pub fn snapshot(&self) -> Snapshot {
        let s = self.state.lock();
        let now = s.start.elapsed().as_secs();
        let guard = s.total.lock();
        let total = guard.read(now);
        Snapshot {
            total,
            window_seconds: WINDOW,
            accounts: s.accounts.rows(now),
            devices: s.devices.rows(now),
            hosts: s.hosts.rows(now),
            client_ips: s.ips.rows(now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn super_performance_usage_counts_deltas_per_identity_and_expires_speed() {
        let usage = Usage::default();
        let identity = Identity {
            account: Some("trojan/a"),
            device: Some("tablet"),
            client_ip: "192.0.2.2",
            host: "Site.Test.",
        };
        let m = usage.flow(identity);
        m.add(24, 60);
        m.add(3, 0);
        let mut r = TrafficRecord::new("r".into(), "GET".into(), "https://site.test/a".into());
        r.client_ip = "192.0.2.2".into();
        r.upload_bytes = 4;
        usage.observe(&r, None);
        usage.progress("r", 0, 18);
        r.download_bytes = 42;
        usage.observe(&r, Some((4, 0)));
        usage.observe(&r, None);
        let s = usage.snapshot();
        assert_eq!((s.total.requests, s.total.flows), (1, 1));
        assert_eq!((s.total.upload_bytes, s.total.download_bytes), (31, 102));
        assert_eq!(s.hosts.len(), 1);
        assert_eq!(s.hosts[0].name.as_deref(), Some("site.test"));
        assert_eq!(s.client_ips[0].totals.download_bytes, 102);
        assert_eq!(s.devices[0].totals.download_bytes, 60);
        assert_eq!(s.accounts[0].name.as_deref(), Some("trojan/a"));
        assert_eq!(s.accounts[1].name, None);
        assert_eq!(s.total.download_bps, 34);
        assert_eq!(s.total.upload_bps, 10);
        usage.state.lock().start -= std::time::Duration::from_secs(4);
        assert_eq!(usage.snapshot().total.download_bps, 0);
        usage.clear().unwrap();
        assert_eq!(usage.snapshot().total.requests, 0);
        assert!(usage.snapshot().hosts.is_empty());
        m.add(30, 90);
        let s = usage.snapshot();
        assert_eq!(
            (s.total.flows, s.total.upload_bytes, s.total.download_bytes),
            (0, 30, 90)
        );
        assert_eq!(s.hosts[0].totals.download_bytes, 90);
        assert_eq!(s.devices[0].totals.upload_bytes, 30);
        assert_eq!(s.client_ips[0].totals.upload_bytes, 30);
    }

    #[test]
    fn super_performance_usage_ignores_rehydrated_header_estimates() {
        let usage = Usage::default();
        let mut r = TrafficRecord::new("header".into(), "GET".into(), "http://site.test/".into());
        usage.observe(&r, None);
        r.upload_bytes = 96;
        r.download_bytes = 128;
        usage.observe(&r, Some((96, 128)));
        r.download_bytes = 300;
        usage.observe(&r, Some((96, 128)));
        assert_eq!(usage.snapshot().total.upload_bytes, 0);
        assert_eq!(usage.snapshot().total.download_bytes, 300);
        r.upload_bytes = 100;
        usage.observe(&r, Some((96, 300)));
        let t = usage.snapshot().total;
        assert_eq!(
            (t.requests, t.upload_bytes, t.download_bytes),
            (1, 100, 300)
        );
    }

    #[test]
    fn super_performance_tunnel_counts_progress_and_final_snapshot_once() {
        let usage = Usage::default();
        let mut r = TrafficRecord::new(
            "t".into(),
            "CONNECT".into(),
            "tunnel://example.test:443".into(),
        );
        r.is_tunnel = true;
        usage.observe(&r, None);
        usage.progress("t", 120, 240);
        let live = usage.snapshot().total;
        assert_eq!((live.flows, live.requests, live.download_bps), (1, 0, 80));
        r.upload_bytes = 120;
        r.download_bytes = 250;
        usage.observe(&r, Some((0, 0)));
        let final_usage = usage.snapshot().total;
        assert_eq!(
            (final_usage.upload_bytes, final_usage.download_bytes),
            (120, 250)
        );
    }

    #[test]
    fn super_performance_usage_bounds_names_and_prevents_duplicate_requests() {
        let u = Usage::default();
        let host = "a".repeat(513);
        for _ in 0..2 {
            u.register(
                "k",
                Identity {
                    account: None,
                    device: None,
                    client_ip: "::1",
                    host: &host,
                },
            );
        }
        let s = u.snapshot();
        assert_eq!(s.total.requests, 1);
        assert!(s.hosts[0].overflow);
        assert!(!s.devices[0].overflow);
        assert_eq!(s.devices[0].name, None);
        let mut b = Bucket::default();
        b.add(0, 21, 0);
        b.add(3, 0, 30);
        assert_eq!(b.read(3).upload_bps, 0);
        assert_eq!(b.read(3).download_bps, 10);
    }
}

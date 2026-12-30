//! Each index points to the original profile entry. No credentials in reports.
pub(crate) mod quality;
use super::*;
use bifrost_proxy::vpn_egress::{Client, Uplink};
use gateway::Gateway;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{sync::Notify, time::timeout};

pub fn duration(s: &str) -> io::Result<Duration> {
    let bad = || invalid("Invalid duration");
    let mut total = 0.;
    let mut rest = s;
    while !rest.is_empty() {
        let n = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .ok_or_else(bad)?;
        let value = rest[..n].parse::<f64>().map_err(|_| bad())?;
        let (unit, factor) = [
            ("ms", 0.001),
            ("us", 1e-6),
            ("µs", 1e-6),
            ("ns", 1e-9),
            ("s", 1.),
            ("m", 60.),
            ("h", 3600.),
            ("d", 86400.),
        ]
        .into_iter()
        .find(|(u, _)| rest[n..].starts_with(u))
        .ok_or_else(bad)?;
        total += value * factor;
        rest = &rest[n + unit.len()..];
    }
    Duration::try_from_secs_f64(total)
        .ok()
        .filter(|d| !d.is_zero())
        .ok_or_else(bad)
}
fn bad() -> io::Error {
    invalid("Invalid outbound, detour or selection group")
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    #[serde(rename = "type")]
    kind: String,
    tag: String,
    outbounds: Vec<String>,
    default: Option<String>,
    url: Option<String>,
    interval: Option<String>,
    idle_timeout: Option<String>,
    tolerance: Option<u16>,
    #[serde(default)]
    interrupt_exist_connections: bool,
}
struct Probe {
    pub uri: hyper::Uri,
    interval: Duration,
    idle: Duration,
    tolerance: u16,
}
struct Group {
    members: Vec<usize>,
    test: Option<Probe>,
    interrupt: bool,
}
enum Kind {
    Direct,
    Proxy(Box<Gateway>, Option<usize>),
    Group(Group),
}
struct State {
    selected: usize,
    disabled: bool,
    delay: Option<u64>,
    last_test: Option<Instant>,
    touched: Option<Instant>,
    quality: quality::NodeQuality,
    selection_reason: &'static str,
    last_switch: Option<Instant>,
    last_switch_epoch: Option<u64>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            selected: 0,
            disabled: false,
            delay: None,
            last_test: None,
            touched: None,
            quality: quality::NodeQuality::default(),
            selection_reason: "default",
            last_switch: None,
            last_switch_epoch: None,
        }
    }
}
struct Item {
    tag: String,
    kind: Kind,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    Ok(u64),
    Timeout,
    Failed,
}
#[derive(Default)]
pub struct Graph {
    items: Vec<Item>,
    pub test: Notify,
    servers: std::sync::OnceLock<Vec<Option<(SocketAddr, u32)>>>,
    clients: tokio::sync::Mutex<std::collections::HashMap<Vec<usize>, Arc<Client>>>,
    decisions: Mutex<quality::DecisionLog>,
}
impl Graph {
    pub fn parse(out: &[Value]) -> io::Result<Self> {
        if out.len() > 256 {
            return Err(bad());
        }
        let mut tags = Vec::new();
        for o in out {
            let tag = match o.get("tag") {
                Some(t) => t.as_str().ok_or_else(bad)?,
                None if o["type"] == "direct" => "direct",
                None => "gateway",
            };
            if tag.is_empty() || tags.contains(&tag) || tag.len() > 256 {
                return Err(bad());
            }
            tags.push(tag);
        }
        let lookup = |t: &str| tags.iter().position(|x| *x == t).ok_or_else(bad);
        let mut items = Vec::new();
        for (i, o) in out.iter().enumerate() {
            let mut state = State::default();
            let kind = match o["type"].as_str() {
                Some("direct") => Kind::Direct,
                Some("selector" | "urltest") => {
                    let s: Spec = serde_json::from_value(o.clone()).map_err(|_| bad())?;
                    let members = s
                        .outbounds
                        .iter()
                        .map(|m| lookup(m))
                        .collect::<io::Result<Vec<_>>>()?;
                    if s.tag != tags[i]
                        || members.is_empty()
                        || members.len() != members.iter().collect::<HashSet<_>>().len()
                    {
                        return Err(bad());
                    }
                    state.selected = match s.default.as_deref() {
                        None | Some("") => members[0],
                        Some(tag) => lookup(tag)?,
                    };
                    if !members.contains(&state.selected) {
                        return Err(bad());
                    }
                    let test = if s.kind == "urltest" {
                        if s.default.is_some() {
                            return Err(bad());
                        }
                        let uri = s
                            .url
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("https://www.gstatic.com/generate_204")
                            .parse::<hyper::Uri>()
                            .map_err(|_| bad())?;
                        let interval = duration(
                            s.interval
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("3m"),
                        )?;
                        let idle = duration(
                            s.idle_timeout
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("30m"),
                        )?;
                        if interval > idle
                            || interval < Duration::from_secs(1)
                            || !matches!(uri.scheme_str(), Some("http" | "https"))
                            || uri.host().is_none()
                            || uri.authority().unwrap().as_str().contains('@')
                        {
                            return Err(bad());
                        }
                        Some(Probe {
                            uri,
                            interval,
                            idle,
                            tolerance: s.tolerance.filter(|n| *n > 0).unwrap_or(50),
                        })
                    } else {
                        if s.url.is_some()
                            || s.interval.is_some()
                            || s.idle_timeout.is_some()
                            || s.tolerance.is_some()
                        {
                            return Err(bad());
                        }
                        None
                    };
                    Kind::Group(Group {
                        members,
                        test,
                        interrupt: s.interrupt_exist_connections,
                    })
                }
                _ => {
                    let mut config = o.clone();
                    let detour = config
                        .as_object_mut()
                        .ok_or_else(bad)?
                        .remove("detour")
                        .map(|v| lookup(v.as_str().ok_or_else(bad)?))
                        .transpose()?;
                    if config["tls"].get("utls").is_some() {
                        return Err(invalid(
                            "tls.utls is unsupported, including chrome over HY2",
                        ));
                    }
                    if config["tls"]["insecure"] == true {
                        return Err(invalid(
                            "tls.insecure is disabled. Supply a trusted certificate instead",
                        ));
                    }
                    let node = Gateway::extract(&[config]).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("Unsupported outbound or transport at outbounds[{i}]"),
                        )
                    })?;
                    if detour.is_some() && node.hy.as_ref().is_some_and(|h| h.hopping()) {
                        return Err(invalid("HY2 port hopping requires a direct UDP uplink"));
                    }
                    Kind::Proxy(Box::new(node), detour)
                }
            };
            items.push(Item {
                tag: tags[i].into(),
                kind,
                state: Mutex::new(state),
                changed: watch::channel(0).0,
            })
        }
        let graph = Self {
            items,
            ..Default::default()
        };
        let mut depths = vec![0; out.len()];
        for i in 0..out.len() {
            graph.depth(i, &mut depths)?;
        }
        Ok(graph)
    }
    fn depth(&self, i: usize, depths: &mut [usize]) -> io::Result<usize> {
        match depths[i] {
            usize::MAX => return Err(invalid("Outbound dependency cycle")),
            0 => {}
            d => return Ok(d),
        }
        depths[i] = usize::MAX;
        let mut depth = 1;
        match &self.items[i].kind {
            Kind::Group(g) => {
                for m in &g.members {
                    depth = depth.max(1 + self.depth(*m, depths)?)
                }
            }
            Kind::Proxy(_, Some(m)) => {
                depth += self.depth(*m, depths)?;
            }
            _ => {}
        }
        if depth > 16 {
            return Err(invalid("Outbound dependency chain too deep"));
        }
        depths[i] = depth;
        Ok(depth)
    }
    pub fn index(&self, tag: &str) -> io::Result<usize> {
        self.items.iter().position(|i| i.tag == tag).ok_or_else(bad)
    }
    pub fn primary(&self, default: usize) -> Option<Gateway> {
        let selected = self
            .route(default)
            .ok()
            .and_then(|p| p.path.last().copied())
            .and_then(|i| self.items.get(i));
        selected
            .into_iter()
            .chain(&self.items)
            .find_map(|item| match &item.kind {
                Kind::Proxy(g, _) => Some(*g.clone()),
                _ => None,
            })
    }
    pub fn tags<'a>(&'a self, route: &Route) -> Vec<&'a str> {
        route
            .path
            .iter()
            .map(|&i| self.items[i].tag.as_str())
            .collect()
    }
    pub fn protocol(&self, route: &Route) -> Option<&'static str> {
        route.path.last().and_then(|&i| match &self.items[i].kind {
            Kind::Proxy(g, _) => Some(g.protocol.name()),
            _ => None,
        })
    }
    pub fn default_index(&self) -> usize {
        self.items
            .iter()
            .position(|x| !matches!(x.kind, Kind::Direct))
            .unwrap_or(0)
    }
    fn group(&self, i: usize) -> io::Result<&Group> {
        match &self.items.get(i).ok_or_else(bad)?.kind {
            Kind::Group(g) => Ok(g),
            _ => Err(bad()),
        }
    }
    pub fn enable(&self, i: usize, on: bool) -> io::Result<bool> {
        let item = self.items.get(i).ok_or_else(bad)?;
        if !matches!(item.kind, Kind::Proxy(..)) {
            return Err(bad());
        }
        let changed = {
            let mut s = item.state.lock().unwrap();
            let changed = s.disabled == on;
            s.disabled = !on;
            if on {
                s.quality.reset_circuit();
            }
            changed
        };
        if changed {
            item.changed.send_modify(|n| *n += 1);
            self.test.notify_one();
        }
        Ok(changed)
    }
    pub fn select(&self, i: usize, m: usize) -> io::Result<bool> {
        let group = self.group(i)?;
        if group.test.is_some() || !group.members.contains(&m) {
            return Err(bad());
        }
        self.route(m)?;
        Ok(self.set_selection(i, m, group, "manual_select", Instant::now()))
    }
    fn set_selection(
        &self,
        i: usize,
        m: usize,
        g: &Group,
        reason: &'static str,
        now: Instant,
    ) -> bool {
        let item = &self.items[i];
        let (changed, prev) = {
            let mut s = item.state.lock().unwrap();
            let prev = s.selected;
            let changed = prev != m;
            s.selection_reason = reason;
            if changed {
                s.selected = m;
                s.last_switch = Some(now);
                s.last_switch_epoch = Some(quality::now_epoch_secs());
                if g.interrupt {
                    item.changed.send_modify(|n| *n += 1)
                }
            } else if s.last_switch.is_none() {
                s.last_switch = Some(now);
                s.last_switch_epoch = Some(quality::now_epoch_secs());
            }
            (changed, prev)
        };
        if changed {
            let old_score = self.effective_score(prev, now);
            let new_score = self.effective_score(m, now);
            self.decisions
                .lock()
                .unwrap()
                .push(quality::DecisionRecord {
                    timestamp: quality::now_epoch_secs(),
                    group_index: i,
                    group_tag: item.tag.clone(),
                    from_index: prev,
                    from_tag: self.items[prev].tag.clone(),
                    to_index: m,
                    to_tag: self.items[m].tag.clone(),
                    reason: reason.into(),
                    old_score,
                    new_score,
                });
        }
        changed
    }
    fn effective_score(&self, idx: usize, now: Instant) -> u8 {
        let Some(item) = self.items.get(idx) else {
            return 0;
        };
        let s = item.state.lock().unwrap();
        s.quality.health_score(s.disabled, now)
    }
    pub(crate) fn record_connect_success(&self, route: &Route, rtt_ms: u64) {
        let Some(&leaf) = route.path.last() else {
            return;
        };
        if let Some(item) = self.items.get(leaf) {
            let mut s = item.state.lock().unwrap();
            s.quality.record_connect_success(rtt_ms, Instant::now());
            s.delay = Some(rtt_ms);
        }
    }
    pub(crate) fn record_connect_failure(&self, route: &Route, timed_out: bool) {
        let Some(&leaf) = route.path.last() else {
            return;
        };
        let now = Instant::now();
        let tripped = self.items.get(leaf).is_some_and(|item| {
            item.state
                .lock()
                .unwrap()
                .quality
                .record_connect_failure(timed_out, now)
        });
        if tripped {
            self.reevaluate_groups_for(leaf, now);
        }
    }
    pub(crate) fn record_forward_result(&self, route: &Route, ok: bool) {
        let Some(&leaf) = route.path.last() else {
            return;
        };
        let now = Instant::now();
        let tripped = self.items.get(leaf).is_some_and(|item| {
            item.state
                .lock()
                .unwrap()
                .quality
                .record_forward_result(ok, now)
        });
        if tripped {
            self.reevaluate_groups_for(leaf, now);
        }
    }
    fn member_candidate(
        &self,
        member: usize,
        probe_ok: Option<bool>,
        now: Instant,
    ) -> quality::Candidate {
        let enabled = self.route(member).is_ok();
        let s = self.items[member].state.lock().unwrap();
        let disabled = s.disabled || !enabled;
        quality::Candidate {
            member,
            enabled: !disabled,
            score: s.quality.health_score(disabled, now),
            rtt_ms: s.quality.ewma_rtt_ms.or_else(|| s.delay.map(|d| d as f64)),
            circuit_open: s.quality.is_open(now),
            cooldown_remaining_ms: s.quality.cooldown_remaining_ms(now),
            probe_ok,
        }
    }
    pub(crate) fn reevaluate_group(
        &self,
        group_idx: usize,
        probe_results: Option<&[(usize, bool)]>,
        now: Instant,
    ) -> bool {
        let Some(item) = self.items.get(group_idx) else {
            return false;
        };
        let Kind::Group(g) = &item.kind else {
            return false;
        };
        let Some(t) = &g.test else {
            return false;
        };
        let (current, last_switch) = {
            let s = item.state.lock().unwrap();
            (s.selected, s.last_switch)
        };
        let candidates: Vec<quality::Candidate> = g
            .members
            .iter()
            .map(|&m| {
                let probe_ok = probe_results
                    .and_then(|rows| rows.iter().find_map(|&(idx, ok)| (idx == m).then_some(ok)));
                self.member_candidate(m, probe_ok, now)
            })
            .collect();
        let Some(choice) = quality::choose_member(
            current,
            last_switch,
            t.tolerance,
            quality::MIN_DWELL,
            quality::SCORE_HYSTERESIS,
            &candidates,
            now,
        ) else {
            return false;
        };
        if self.route(choice.member).is_err() {
            return false;
        }
        self.set_selection(group_idx, choice.member, g, choice.reason, now)
    }
    fn group_uses_node(&self, group_idx: usize, target: usize) -> bool {
        let Some(item) = self.items.get(group_idx) else {
            return false;
        };
        let selected = item.state.lock().unwrap().selected;
        if selected == target {
            return true;
        }
        self.route(selected)
            .is_ok_and(|route| route.path.contains(&target))
    }
    pub(crate) fn reevaluate_groups_for(&self, affected: usize, now: Instant) -> bool {
        let mut switched_any = false;
        for (i, item) in self.items.iter().enumerate() {
            let Kind::Group(g) = &item.kind else {
                continue;
            };
            if g.test.is_none() {
                continue;
            }
            if (g.members.contains(&affected) || self.group_uses_node(i, affected))
                && self.reevaluate_group(i, None, now)
            {
                switched_any = true;
            }
        }
        switched_any
    }
    pub fn routing_summary(&self) -> quality::RoutingSummary {
        let now = Instant::now();
        let mut summary = quality::RoutingSummary::default();
        let mut score_sum = 0u64;
        let mut score_count = 0u64;
        let mut rtt_sum = 0.0f64;
        let mut rtt_count = 0u64;
        for item in &self.items {
            if matches!(item.kind, Kind::Group(_)) {
                continue;
            }
            let s = item.state.lock().unwrap();
            summary.observe(&s.quality, s.disabled, now);
            if !s.disabled {
                score_sum += u64::from(s.quality.health_score(false, now));
                score_count += 1;
                if let Some(rtt) = s.quality.ewma_rtt_ms {
                    rtt_sum += rtt;
                    rtt_count += 1;
                }
            }
        }
        summary.finalize(score_sum, score_count, rtt_sum, rtt_count);
        summary
    }
    pub fn summary_report(&self) -> Value {
        serde_json::to_value(self.routing_summary()).unwrap_or_else(|_| json!({}))
    }
    pub fn decisions_report(&self) -> Value {
        serde_json::to_value(self.decisions.lock().unwrap().snapshot())
            .unwrap_or_else(|_| json!([]))
    }
    pub fn report(&self) -> Value {
        let now = Instant::now();
        Value::Array(
            self.items
                .iter()
                .enumerate()
                .map(|(i, o)| {
                    let s = o.state.lock().unwrap();
                    let mut v = json!({
                        "index": i,
                        "tag": o.tag,
                        "enabled": !s.disabled,
                        "latency_ms": s.delay,
                        "quality": s.quality.report(s.disabled, now),
                    });
                    match &o.kind {
                        Kind::Proxy(p, d) => {
                            v["type"] = p.protocol.name().into();
                            v["detour"] = json!(d);
                        }
                        Kind::Group(g) => {
                            v["type"] = if g.test.is_some() {
                                "urltest"
                            } else {
                                "selector"
                            }
                            .into();
                            v["selected"] = s.selected.into();
                            v["selected_tag"] = self
                                .items
                                .get(s.selected)
                                .map(|m| m.tag.clone())
                                .unwrap_or_default()
                                .into();
                            v["members"] = json!(g.members);
                            v["selection_reason"] = s.selection_reason.into();
                            v["last_switch"] = json!(s.last_switch_epoch);
                            if let Some(t) = &g.test {
                                v["tolerance_ms"] = t.tolerance.into();
                                v["dwell_remaining_ms"] = quality::dwell_remaining_ms(
                                    s.last_switch,
                                    quality::MIN_DWELL,
                                    now,
                                )
                                .into();
                            }
                        }
                        Kind::Direct => v["type"] = "direct".into(),
                    }
                    v
                })
                .collect(),
        )
    }
    pub fn route(&self, mut i: usize) -> io::Result<Route> {
        let mut r = Route::default();
        loop {
            let item = self.items.get(i).ok_or_else(bad)?;
            let mut s = item.state.lock().unwrap();
            if s.disabled {
                return Err(invalid("Outbound disabled"));
            }
            r.cancel.push(item.changed.subscribe());
            match &item.kind {
                Kind::Direct => break,
                Kind::Group(_) => {
                    s.touched = Some(Instant::now());
                    i = s.selected;
                }
                Kind::Proxy(_, detour) => {
                    r.path.push(i);
                    if let Some(n) = detour {
                        i = *n
                    } else {
                        break;
                    }
                }
            }
        }
        r.path.reverse();
        Ok(r)
    }
    // A live profile trial may change ports but must never discover a new uplink via its own TUN.
    pub fn pin(&self, old: &Self, index: u32) -> io::Result<()> {
        let mut servers = vec![];
        for item in &self.items {
            servers.push(if let Kind::Proxy(g, _) = &item.kind {
                let i = old.index(&g.tag)?;
                let Kind::Proxy(prev, _) = &old.items[i].kind else {
                    return Err(bad());
                };
                if prev.host != g.host {
                    return Err(bad());
                }
                g.ech.inherit(&prev.ech)?;
                let (mut dst, iface) = match old.servers.get() {
                    Some(addrs) => addrs[i].ok_or_else(bad)?,
                    None => (
                        SocketAddr::new(g.host.parse().map_err(|_| bad())?, g.port),
                        index,
                    ),
                };
                dst.set_port(g.port);
                Some((dst, iface))
            } else {
                None
            })
        }
        self.servers.set(servers).map_err(|_| bad())
    }
    pub async fn prepare(&self) -> io::Result<()> {
        if self.servers.get().is_some() {
            return Ok(());
        }
        let mut servers = Vec::new();
        for item in &self.items {
            servers.push(match &item.kind {
                Kind::Proxy(g, _) => {
                    g.ech.prepare().await?;
                    let dst = timeout(
                        Duration::from_secs(8),
                        tokio::net::lookup_host((g.host.as_str(), g.port)),
                    )
                    .await??
                    .find(|a| profile::valid_gateway(a.ip()))
                    .ok_or_else(bad)?;
                    Some((dst, routes::uplink(dst)?))
                }
                _ => None,
            })
        }
        let _ = self.servers.set(servers);
        Ok(())
    }
    pub async fn client(&self, r: &Route) -> io::Result<Arc<Client>> {
        let servers = self.servers.get().ok_or_else(bad)?;
        let mut cache = self.clients.lock().await;
        let mut prev = None;
        for (k, &i) in r.path.iter().enumerate() {
            let key = &r.path[..=k];
            if let Some(c) = cache.get(key) {
                prev = Some(c.clone());
                continue;
            }
            let Kind::Proxy(g, _) = &self.items[i].kind else {
                return Err(bad());
            };
            let (server, index) = servers[i].ok_or_else(bad)?;
            let mut client = Client::new(
                server,
                g.name.clone(),
                g.password.clone(),
                g.ca.clone(),
                g.protocol.clone(),
                Uplink {
                    index,
                    bind: routes::pin_udp,
                    tcp: |s, i, v| routes::bind(&socket2::SockRef::from(s), i, v),
                },
            )
            .with_ech(g.ech.get()?)
            .with_tls_options(g.pins.clone(), g.websocket.clone())
            .with_quic_options(g.hy.clone(), g.early)
            .with_stream_options(g.mux, g.http_obfs.clone());
            if let Some(parent) = prev {
                client = client.via(parent)
            }
            let client = Arc::new(client);
            if cache.len() >= 512 {
                cache.clear()
            }
            cache.insert(key.to_vec(), client.clone());
            prev = Some(client);
        }
        prev.ok_or_else(bad)
    }
}
#[derive(Default)]
pub struct Route {
    pub path: Vec<usize>,
    cancel: Vec<watch::Receiver<u64>>,
}
impl Route {
    pub async fn interrupted(&mut self) {
        let mut waits = self
            .cancel
            .iter_mut()
            .map(|w| Box::pin(w.changed()))
            .collect::<Vec<_>>();
        if waits.is_empty() {
            std::future::pending::<()>().await
        } else {
            let _ = futures_util::future::select_all(&mut waits).await;
        }
    }
}
impl Graph {
    pub(crate) fn advance_expired_circuits(&self, now: Instant) -> Vec<usize> {
        let mut recovered = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if item.state.lock().unwrap().quality.advance_circuit(now) {
                recovered.push(i);
            }
        }
        recovered
    }
    pub(crate) fn is_circuit_open(&self, member: usize, now: Instant) -> bool {
        if self
            .items
            .get(member)
            .is_some_and(|item| item.state.lock().unwrap().quality.is_open(now))
        {
            return true;
        }
        self.route(member).is_ok_and(|route| {
            route.path.iter().any(|&idx| {
                self.items
                    .get(idx)
                    .is_some_and(|item| item.state.lock().unwrap().quality.is_open(now))
            })
        })
    }
    pub(crate) fn probeable_members(&self, members: &[usize], now: Instant) -> Vec<usize> {
        members
            .iter()
            .copied()
            .filter(|&m| self.route(m).is_ok() && !self.is_circuit_open(m, now))
            .collect()
    }
    pub async fn probes(&self, index: u32, updates: &crate::refresh::Updates) {
        let mut force = true;
        loop {
            let tick_now = Instant::now();
            let half_open = self.advance_expired_circuits(tick_now);
            for (i, item) in self.items.iter().enumerate() {
                let Kind::Group(g) = &item.kind else { continue };
                let Some(t) = &g.test else { continue };
                let recovery_due = half_open
                    .iter()
                    .any(|&idx| g.members.contains(&idx) || self.group_uses_node(i, idx));
                {
                    let mut s = item.state.lock().unwrap();
                    if !force
                        && !recovery_due
                        && (s.last_test.is_some_and(|last| last.elapsed() < t.interval)
                            || s.touched.is_none_or(|x| x.elapsed() > t.idle))
                    {
                        continue;
                    }
                    s.last_test = Some(Instant::now());
                }
                let mut probe_results = Vec::new();
                for batch in g.members.chunks(8) {
                    let active_members = self.probeable_members(batch, tick_now);
                    let outcomes = futures_util::future::join_all(
                        active_members
                            .iter()
                            .map(|&m| self.sample_outcome(m, &t.uri, index)),
                    )
                    .await;
                    let sample_now = Instant::now();
                    for (m, outcome) in active_members.into_iter().zip(outcomes) {
                        let mut s = self.items[m].state.lock().unwrap();
                        match outcome {
                            ProbeOutcome::Ok(ms) => {
                                s.delay = Some(ms);
                                s.quality.record_probe_success(ms, sample_now);
                                probe_results.push((m, true));
                            }
                            ProbeOutcome::Timeout => {
                                s.delay = None;
                                s.quality.record_probe_failure(true, sample_now);
                                probe_results.push((m, false));
                            }
                            ProbeOutcome::Failed => {
                                s.delay = None;
                                s.quality.record_probe_failure(false, sample_now);
                                probe_results.push((m, false));
                            }
                        }
                    }
                }
                if self.reevaluate_group(i, Some(&probe_results), Instant::now()) {
                    updates.request("selection");
                }
            }
            force = tokio::select! {
                _ = self.test.notified() => true,
                _ = tokio::time::sleep(Duration::from_secs(1)) => false,
            };
        }
    }
    pub(crate) async fn sample(&self, i: usize, uri: &hyper::Uri, index: u32) -> Option<u64> {
        match self.sample_outcome(i, uri, index).await {
            ProbeOutcome::Ok(ms) => Some(ms),
            ProbeOutcome::Timeout | ProbeOutcome::Failed => None,
        }
    }
    pub(crate) async fn sample_outcome(
        &self,
        i: usize,
        uri: &hyper::Uri,
        index: u32,
    ) -> ProbeOutcome {
        let Ok(route) = self.route(i) else {
            return ProbeOutcome::Failed;
        };
        let tls = uri.scheme_str() == Some("https");
        let Some(host) = uri.host().map(|h| h.trim_matches(['[', ']'])) else {
            return ProbeOutcome::Failed;
        };
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
        let start = Instant::now();
        let res = timeout(Duration::from_secs(8), async {
            let stream: bifrost_proxy::vpn_egress::Connection = if route.path.is_empty() {
                let remote = tokio::net::lookup_host((host, port))
                    .await?
                    .find(|a| profile::valid_gateway(a.ip()))
                    .ok_or_else(bad)?;
                let socket = if remote.is_ipv4() {
                    tokio::net::TcpSocket::new_v4()?
                } else {
                    tokio::net::TcpSocket::new_v6()?
                };
                routes::bind(&socket2::SockRef::from(&socket), index, remote.is_ipv6())?;
                Box::new(socket.connect(remote).await?)
            } else {
                self.client(&route).await?.tcp(host, port).await?
            };
            policy::remote::http(
                stream,
                host,
                uri.path_and_query().map_or("/", |x| x.as_str()),
                tls,
                None,
            )
            .await
        })
        .await;
        match res {
            Ok(Ok(_)) => ProbeOutcome::Ok(start.elapsed().as_millis() as u64),
            Err(_) => ProbeOutcome::Timeout,
            Ok(Err(err)) if err.kind() == io::ErrorKind::TimedOut => ProbeOutcome::Timeout,
            Ok(Err(_)) => ProbeOutcome::Failed,
        }
    }
}

#[cfg(test)]
mod quality_tests;
#[cfg(test)]
mod tests;

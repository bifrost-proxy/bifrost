//! Publication-local schedulers. A diagnostic lookup never moves a live cursor.
use super::*;
use std::time::{Duration, Instant};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

// A drain preserves established streams, but publishing an explicit account
// denial must also interrupt streams that predate the latest pool revision.
// Closing the sender latches the denial even if the account is re-enabled.
#[derive(Default)]
pub(super) struct Permits(HashMap<(String, String), tokio::sync::watch::Sender<()>>);
impl Permits {
    pub(super) fn revoke(&mut self, doc: &Document) {
        self.0.retain(|(protocol, user), tx| {
            tx.receiver_count() != 0
                && !doc
                    .bindings
                    .iter()
                    .any(|b| b.protocol == *protocol && b.user == *user && b.target == "deny")
        });
    }
}
impl Center {
    pub fn pool_permit(
        &self,
        revision: u64,
        protocol: &str,
        user: &str,
    ) -> tokio::sync::watch::Receiver<()> {
        let mut permits = self.pool_permits.lock();
        if self.view().revision != revision {
            return tokio::sync::watch::channel(()).1;
        }
        permits
            .0
            .entry((protocol.to_owned(), user.to_owned()))
            .or_insert_with(|| tokio::sync::watch::channel(()).0)
            .subscribe()
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct Distribution(Arc<Mutex<HashMap<String, Pool>>>);

#[derive(Default, Debug)]
struct Pool {
    scores: Vec<i64>,
    active: Vec<u64>,
    retry: Vec<Option<Instant>>,
    cursor: usize,
}

/// One reservation per logical stream or UDP association. Only the publication
/// that assigned it may reuse it. The last holder releases the slot.
#[derive(Debug)]
pub struct Reservation {
    state: Distribution,
    group: String,
    member: usize,
}
impl Reservation {
    pub fn failed(&self) {
        let mut table = self.state.0.lock();
        let pool = table.get_mut(&self.group).unwrap();
        pool.retry[self.member] = Some(Instant::now() + Duration::from_secs(15));
        pool.scores.fill(0);
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.state.0.lock().get_mut(&self.group).unwrap().active[self.member] -= 1;
    }
}

impl Document {
    pub(super) fn pool(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id && g.is_pool())
    }
}
impl Group {
    pub(super) fn is_pool(&self) -> bool {
        matches!(self.mode.as_str(), "weighted" | "affinity" | "least")
    }
    pub(super) fn valid_members(&self, doc: &Document) -> bool {
        if !self.is_pool() {
            return self.weights.is_empty();
        }
        self.options.len() <= 128
            && self
                .options
                .iter()
                .all(|id| doc.nodes.iter().any(|n| n.id == *id))
            && self.weights.keys().all(|id| self.options.contains(id))
    }
    fn weight(&self, id: &str) -> u16 {
        self.weights.get(id).copied().unwrap_or(1)
    }
    fn reserve(
        &self,
        state: &Distribution,
        protocol: &str,
        user: &str,
    ) -> Option<Arc<Reservation>> {
        let n = self.options.len();
        let mut table = state.0.lock();
        let pool = table.entry(self.id.clone()).or_insert_with(|| Pool {
            scores: vec![0; n],
            active: vec![0; n],
            retry: vec![None; n],
            cursor: 0,
        });
        let now = Instant::now();
        let mut best: Option<usize> = None;
        let mut total = 0;
        let mut min = f64::INFINITY;
        for k in 0..n {
            let i = (pool.cursor + k) % n;
            let id = &self.options[i];
            let w = self.weight(id);
            if w == 0 || pool.retry[i].is_some_and(|t| t > now) {
                continue;
            }
            let rank = match self.mode.as_str() {
                "affinity" => {
                    let mut hash = DefaultHasher::new();
                    (protocol, user, &self.id, id).hash(&mut hash);
                    let u = ((hash.finish() >> 11) as f64 + 1.) / 9007199254740993_f64;
                    -u.ln() / f64::from(w)
                }
                "least" => (pool.active[i] + 1) as f64 / f64::from(w),
                _ => {
                    total += i64::from(w);
                    pool.scores[i] += i64::from(w);
                    -pool.scores[i] as f64
                }
            };
            if rank < min {
                best = Some(i);
                min = rank
            }
        }
        let member = best?;
        if self.mode == "least" {
            pool.cursor = (member + 1) % n
        }
        pool.scores[member] -= total;
        pool.active[member] += 1;
        Some(Arc::new(Reservation {
            state: state.clone(),
            group: self.id.clone(),
            member,
        }))
    }
}

impl View {
    /// Apply account constraints before reserving a member. Recheck policy
    /// on subsequent datagrams even if the same association still exists.
    pub fn dispatch<'a>(
        &'a self,
        decision: Decision<'a>,
        protocol: &str,
        user: &str,
        previous: Option<&Arc<Reservation>>,
    ) -> (Decision<'a>, Option<Arc<Reservation>>) {
        let Some(group) = self.document.pool(decision.target) else {
            return (decision, None);
        };
        let lease = previous
            .filter(|p| p.group == group.id && Arc::ptr_eq(&p.state.0, &self.distribution.0))
            .cloned()
            .or_else(|| group.reserve(&self.distribution, protocol, user));
        let node = lease
            .as_ref()
            .map_or("deny", |l| group.options[l.member].as_str());
        let mut picked = self.document.decide_target(node, "");
        picked.matched = decision.matched;
        (picked, lease)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn account_denial_closes_only_its_live_permits_across_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let center = Center::open(dir.path());
        let mut stream = center.pool_permit(0, "trojan", "alice");
        let other = center.pool_permit(0, "trojan", "bob");
        center.publish(0, Document::default()).unwrap();
        assert!(stream.has_changed().is_ok());
        assert!(center
            .pool_permit(0, "trojan", "alice")
            .has_changed()
            .is_err());
        let doc = serde_json::from_value(
            json!({"bindings":[{"protocol":"trojan","user":"alice","target":"deny"}]}),
        )
        .unwrap();
        center.publish(1, doc).unwrap();
        center.publish(2, Document::default()).unwrap();
        assert!(stream.changed().await.is_err());
        assert!(other.has_changed().is_ok());
        assert!(center
            .pool_permit(3, "trojan", "alice")
            .has_changed()
            .is_ok());
    }
    fn view(mode: &str) -> View {
        let mut doc = super::super::tests::fixture();
        doc.nodes.push(
            serde_json::from_value(
                json!({"id":"hk","endpoint":"tuic://hk.test:8443","credential":"HK"}),
            )
            .unwrap(),
        );
        let group = &mut doc.groups[0];
        group.mode = mode.into();
        group.options[1] = "hk".into();
        group.weights = [("sg".into(), 3), ("hk".into(), 2)].into();
        doc.validate().unwrap();
        View {
            document: doc,
            ..View::default()
        }
    }
    fn pick(v: &View) -> Decision<'_> {
        v.dispatch(
            v.document.decide("trojan", "phone", "example.org"),
            "trojan",
            "phone",
            None,
        )
        .0
    }
    #[test]
    fn weighted_pools_are_local_and_previews_do_not_consume_turns() {
        let v = view("weighted");
        let mut sg = 0;
        for _ in 0..100 {
            assert_eq!(
                v.document.decide("trojan", "phone", "example.org").target,
                "video"
            );
            let d = pick(&v);
            assert_eq!(d.matched, Some("media"));
            assert!(d.proxy.is_some());
            sg += usize::from(d.target == "sg");
        }
        assert_eq!(sg, 60);
        let d = v.document.decide("ss", "phone", "example.org");
        assert_eq!(v.dispatch(d, "ss", "phone", None).0.target, "direct");
    }
    #[test]
    fn affinity_and_drain_are_fail_closed() {
        let mut v = view("affinity");
        let id = pick(&v).target.to_string();
        assert_eq!(pick(&v).target, id);
        v.document.bindings[0].target = "video".into();
        v.document.validate().unwrap();
        v.document.groups[0].weights.insert(id.clone(), 0);
        assert_ne!(pick(&v).target, id);
        for w in v.document.groups[0].weights.values_mut() {
            *w = 0
        }
        assert_eq!(pick(&v).target, "deny");
        v.document.groups[0].mode = "weighted".into();
        assert_eq!(pick(&v).target, "deny");
        v.document.groups[0].weights.insert("ghost".into(), 1);
        assert!(v.document.validate().is_err());
        v.document.groups[0].weights.clear();
        v.document.groups[0].options.push("direct".into());
        assert!(v.document.validate().is_err());
    }

    #[test]
    fn least_counts_logical_sessions_and_reuses_only_current_leases() {
        let v = view("least");
        let open = |last: Option<&Arc<Reservation>>| {
            v.dispatch(
                v.document.decide("trojan", "phone", "example.org"),
                "trojan",
                "phone",
                last,
            )
        };
        let (d, a) = open(None);
        assert_eq!(d.target, "sg");
        let (d, b) = open(None);
        assert_eq!(d.target, "hk");
        assert_eq!(open(b.as_ref()).0.target, "hk");
        drop(a);
        let (d, c) = open(None);
        assert_eq!(d.target, "sg");
        c.unwrap().failed();
        assert_eq!(open(None).0.target, "hk");
        b.as_ref().unwrap().failed();
        assert_eq!(open(None).0.target, "deny");
        let newer = view("least");
        assert_eq!(
            newer
                .dispatch(
                    newer.document.decide("trojan", "phone", "example.org"),
                    "trojan",
                    "phone",
                    b.as_ref()
                )
                .0
                .target,
            "sg"
        );
    }
}

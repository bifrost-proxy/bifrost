//! Account-specific match data. No credentials, arbitrary actions or resolver URLs.
use super::*;
use ipnet::IpNet;
use std::collections::BTreeMap;

pub const ROLES: [&str; 10] = [
    "local",
    "gateway",
    "reject",
    "cn",
    "global",
    "system",
    "fakeip",
    "ipv4",
    "tcp",
    "allow-quic",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_sync: Option<profile_sync::Settings>,
    #[serde(default)]
    pub rules: Vec<Override>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub protocol: String,
    pub user: String,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_sync: Option<profile_sync::Settings>,
    #[serde(default)]
    pub rules: Vec<Override>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub pattern: String,
    pub target: Option<String>,
    pub dns: Option<String>,
    pub ipv4_only: Option<bool>,
    pub no_quic: Option<bool>,
}

fn network(pattern: &str) -> Option<IpNet> {
    pattern
        .parse::<IpNet>()
        .ok()
        .or_else(|| pattern.parse::<std::net::IpAddr>().ok().map(IpNet::from))
}

impl Document {
    pub(super) fn validate_accounts(&self) -> Result<(), String> {
        let mut plans = HashSet::new();
        let mut assigned = HashSet::new();
        for plan in &self.plans {
            if !valid(&plan.id) || !plans.insert(&plan.id) {
                return Err("Invalid or duplicate plan".into());
            }
        }
        for a in &self.assignments {
            if !matches!(
                a.protocol.as_str(),
                "tuic" | "trojan" | "ss" | "wireguard" | "hysteria2"
            ) || !valid(&a.user)
                || !assigned.insert((&a.protocol, &a.user))
                || a.plan.as_ref().is_some_and(|p| !plans.contains(p))
            {
                return Err("Invalid account, duplicate assignment or unknown plan".into());
            }
        }
        for rules in self
            .plans
            .iter()
            .map(|p| &p.rules)
            .chain(self.assignments.iter().map(|a| &a.rules))
        {
            if rules.len() > 256 {
                return Err("Maximum 256 rules per plan or account".into());
            }
            let mut patterns = HashSet::new();
            for r in rules {
                let ip = network(&r.pattern);
                let key = ip.map_or_else(|| r.pattern.to_ascii_lowercase(), |n| n.to_string());
                if !patterns.insert(key)
                    || match ip {
                        Some(n) => {
                            n.prefix_len() == 0
                                || n.trunc() != n
                                || r.dns.is_some()
                                || r.ipv4_only.is_some()
                        }
                        None => {
                            !host_valid(&r.pattern)
                                || !r.pattern.contains('.')
                                || r.pattern.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                        }
                    }
                {
                    return Err(format!("Invalid or duplicate pattern: {}", r.pattern));
                }
                if r.target.is_none()
                    && r.dns.is_none()
                    && r.ipv4_only.is_none()
                    && r.no_quic.is_none()
                    || r.target.as_deref().is_some_and(|t| {
                        !matches!(t, "local" | "gateway" | "reject" | "direct")
                            && !self.nodes.iter().any(|n| n.id == t)
                    })
                    || r.dns
                        .as_deref()
                        .is_some_and(|d| !matches!(d, "cn" | "global" | "system" | "fakeip"))
                    || (r.target.as_deref() == Some("local") && r.dns.as_deref() == Some("fakeip"))
                {
                    return Err(format!("Invalid actions for {}", r.pattern));
                }
            }
        }
        Ok(())
    }
    fn overrides(&self, protocol: &str, user: &str) -> impl Iterator<Item = &Override> {
        let account = self
            .assignments
            .iter()
            .find(|a| a.protocol == protocol && a.user == user);
        let plan = account
            .and_then(|a| a.plan.as_ref())
            .and_then(|id| self.plans.iter().find(|p| p.id == *id));
        account
            .into_iter()
            .flat_map(|a| &a.rules)
            .chain(plan.into_iter().flat_map(|p| &p.rules))
    }

    pub fn decide_account<'a>(
        &'a self,
        protocol: &str,
        user: &str,
        target: &'a str,
        host: &str,
    ) -> Decision<'a> {
        if target == "auto" {
            for r in self.overrides(protocol, user) {
                if let Some(t) = &r.target {
                    if matches_host(&r.pattern, host.trim_end_matches('.')) {
                        let exit = match t.as_str() {
                            "reject" => "deny",
                            "local" | "gateway" => break,
                            t => t,
                        };
                        let mut d = self.decide_target(exit, host);
                        d.matched = Some(&r.pattern);
                        return d;
                    }
                }
            }
        }
        self.decide_target(target, host)
    }

    pub(super) fn project(&self, protocol: &str, user: &str, role: &str) -> Option<Vec<u8>> {
        if !ROLES.contains(&role) {
            return None;
        }
        let mut rules = Vec::new();
        let mut prior = Vec::new();
        for r in self.overrides(protocol, user) {
            let Some(selected) = r.select(role) else {
                continue;
            };
            let current = Matcher::new(&r.pattern);
            if selected {
                let mut terms = vec![current.json(false)];
                for other in &prior {
                    if current.overlaps(other) {
                        terms.push(other.json(true))
                    }
                }
                rules.push(if terms.len() == 1 {
                    terms.remove(0)
                } else {
                    json!({"type":"logical","mode":"and","rules":terms})
                });
            }
            prior.push(current);
        }
        Some(json!({"version":3,"rules":rules}).to_string().into_bytes())
    }
}

impl Override {
    fn select(&self, role: &str) -> Option<bool> {
        match role {
            "local" | "reject" | "gateway" => self.target.as_deref().map(|t| match t {
                "local" | "reject" => t == role,
                _ => role == "gateway",
            }),
            "tcp" | "allow-quic" => self.no_quic.map(|off| off == (role == "tcp")),
            "ipv4" => self.ipv4_only,
            _ => self.dns.as_deref().map(|d| d == role),
        }
    }
}

enum Matcher<'a> {
    Ip(IpNet),
    Domain(&'a str),
}
impl<'a> Matcher<'a> {
    fn new(s: &'a str) -> Self {
        network(s).map(Self::Ip).unwrap_or(Self::Domain(s))
    }
    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ip(a), Self::Ip(b)) => a.contains(&b.addr()) || b.contains(&a.addr()),
            (Self::Domain(a), Self::Domain(b)) => matches_host(a, b) || matches_host(b, a),
            _ => false,
        }
    }
    fn json(&self, invert: bool) -> Value {
        let mut item = match self {
            Self::Ip(ip) => json!({"ip_cidr":[ip.to_string()]}),
            Self::Domain(s) => json!({"domain_suffix":[s.to_ascii_lowercase()]}),
        };
        if invert {
            item["invert"] = true.into()
        }
        item
    }
}

#[derive(Serialize)]
pub(super) struct Fetch {
    revision: u64,
    time: u64,
}
pub(super) type Ledger = BTreeMap<String, BTreeMap<String, Fetch>>;
impl Center {
    pub(super) fn record_fetch(&self, protocol: &str, user: &str, role: &str, revision: u64) {
        let mut ledger = self.fetches.lock();
        let id = format!("{protocol}/{user}");
        if ledger.len() >= 4096 && !ledger.contains_key(&id) {
            ledger.clear()
        }
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        ledger
            .entry(id)
            .or_default()
            .insert(role.into(), Fetch { revision, time });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> Document {
        let mut d = super::super::tests::fixture();
        d.plans = serde_json::from_value(json!([{"id":"family","rules":[
            {"pattern":"example.org","target":"sg","dns":"global","no_quic":true,"ipv4_only":true},
            {"pattern":"192.0.2.0/24","target":"reject"},
            {"pattern":"2001:db8::1","target":"direct"},
            {"pattern":"other.test","target":"gateway"}
        ]}]))
        .unwrap();
        d.assignments=serde_json::from_value(json!([{"protocol":"trojan","user":"phone","plan":"family","rules":[
        {"pattern":"local.example.org","target":"local","dns":"system","ipv4_only":false,"no_quic":false},
        {"pattern":"192.0.2.1","target":"direct"},
        {"pattern":"cn.test","dns":"cn"},{"pattern":"fake.test","dns":"fakeip"}
    ]}])).unwrap();
        d
    }
    #[test]
    fn independent_fields_and_earlier_exception_masks() {
        let d = policy();
        d.validate().unwrap();
        let project = |role| {
            serde_json::from_slice::<Value>(&d.project("trojan", "phone", role).unwrap()).unwrap()
                ["rules"]
                .clone()
        };
        for role in ROLES {
            assert!(!project(role).as_array().unwrap().is_empty(), "{role}");
            assert_eq!(
                d.project("ss", "phone", role),
                Document::default().project("ss", "phone", role)
            );
        }
        for role in ["ipv4", "global", "tcp", "reject"] {
            let r = project(role);
            assert_eq!(r[0]["mode"], "and");
            assert_eq!(r[0]["rules"][1]["invert"], true);
        }
        assert!(d.project("ss", "phone", "unknown").is_none());
        assert_eq!(
            project("local")[0]["domain_suffix"],
            json!(["local.example.org"])
        );
        assert_eq!(project("gateway")[0]["ip_cidr"], json!(["192.0.2.1/32"]));
        for (host, exit) in [
            ("192.0.2.1", "direct"),
            ("192.0.2.2", "deny"),
            ("2001:db8::1", "direct"),
            ("example.org", "sg"),
            ("other.test", "inherit"),
        ] {
            assert_eq!(d.decide("trojan", "phone", host).target, exit);
        }
        assert_eq!(d.decide("ss", "phone", "192.0.2.2").target, "direct");
        assert_eq!(
            d.decide_account("trojan", "phone", "deny", "example.org")
                .target,
            "deny"
        );
    }
    #[test]
    fn invalid_accounts_and_actions() {
        let mut d = policy();
        d.plans.push(d.plans[0].clone());
        assert!(d.validate().is_err());
        let mut d = policy();
        d.plans.clear();
        assert!(d.validate().is_err());
        let mut d = policy();
        d.assignments.push(d.assignments[0].clone());
        assert!(d.validate().is_err());
        let mut d = policy();
        d.plans[0].rules = vec![d.plans[0].rules[0].clone(); 257];
        assert!(d.validate().is_err());
        for input in [
            json!({"pattern":"0.0.0.0/0","target":"local"}),
            json!({"pattern":"::/0","target":"reject"}),
            json!({"pattern":"192.0.2.2/24","target":"reject"}),
            json!({"pattern":"x.test"}),
            json!({"pattern":"a.test","target":"missing"}),
            json!({"pattern":"a.test","dns":"unknown"}),
            json!({"pattern":"a.test","target":"local","dns":"fakeip"}),
            json!({"pattern":"::1","dns":"cn"}),
            json!({"pattern":"EXAMPLE.ORG","target":"reject"}),
            json!({"pattern":"*.test","dns":"cn"}),
        ] {
            let mut d = policy();
            d.plans[0]
                .rules
                .push(serde_json::from_value(input.clone()).unwrap());
            assert!(d.validate().is_err(), "{input}");
        }
    }
}

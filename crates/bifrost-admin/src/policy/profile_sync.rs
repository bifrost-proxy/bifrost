//! Wire format shared by the authenticated proxy and private WireGuard transports.
use super::*;
use sha2::{Digest, Sha256};
pub const LIMIT: usize = 1024 * 1024;
pub const HOST: &str = "rules.bifrost.invalid";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    RulesOnly,
    Full,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub mode: Mode,
    #[serde(default = "period")]
    pub interval_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<Template>,
}

fn period() -> u32 {
    900
}

/// Only portable settings. Authentication, trust, interface ownership and local
/// service permissions are not representable in a published template.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Template {
    pub gateway_port: Option<u16>,
    pub wireguard_port: Option<u16>,
    pub keepalive: Option<u16>,
    pub final_outbound: Option<String>,
    pub final_dns: Option<String>,
    pub route_rules: Option<Vec<Value>>,
    pub dns_rules: Option<Vec<Value>>,
    pub route_exclude_address: Option<Vec<String>>,
}

impl Document {
    pub(super) fn validate_sync(&self) -> Result<(), String> {
        for s in self
            .profile_sync
            .iter()
            .chain(self.plans.iter().filter_map(|p| p.profile_sync.as_ref()))
            .chain(
                self.assignments
                    .iter()
                    .filter_map(|a| a.profile_sync.as_ref()),
            )
        {
            if !(60..=86400).contains(&s.interval_seconds) {
                return Err("Profile sync interval must be 60–86400 seconds".into());
            }
            if let Some(t) = &s.template {
                if s.mode != Mode::Full
                    || t.gateway_port == Some(0)
                    || t.wireguard_port == Some(0)
                    || t.final_outbound
                        .as_deref()
                        .is_some_and(|v| !matches!(v, "gateway" | "DIRECT"))
                    || t.final_dns.as_deref().is_some_and(|v| {
                        !matches!(v, "System-DNS" | "Global-DNS" | "CN-DNS" | "Domain-IP")
                    })
                    || [t.route_rules.as_ref(), t.dns_rules.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|rs| rs.len() > 256 || rs.iter().any(|r| !portable_rule(r)))
                {
                    return Err("Invalid full VPN profile template".into());
                }
            }
        }
        Ok(())
    }
    pub(super) fn sync_for(&self, protocol: &str, user: &str) -> Option<&Settings> {
        let a = self
            .assignments
            .iter()
            .find(|a| a.protocol == protocol && a.user == user);
        a.and_then(|a| a.profile_sync.as_ref())
            .or_else(|| {
                let plan = a?.plan.as_ref()?;
                self.plans
                    .iter()
                    .find(|p| &p.id == plan)?
                    .profile_sync
                    .as_ref()
            })
            .or(self.profile_sync.as_ref())
    }
}
fn portable_rule(r: &Value) -> bool {
    r.as_object().is_some_and(|o| {
        !o.is_empty()
            && o.iter().all(|(k, v)| match k.as_str() {
                "rules" => v.as_array().is_some_and(|rs| rs.iter().all(portable_rule)),
                "type" | "mode" | "invert" | "domain" | "domain_suffix" | "ip_cidr"
                | "rule_set" | "port" | "network" | "query_type" | "ip_is_private" | "action"
                | "outbound" | "server" | "rcode" | "disable_cache" => {
                    !v.is_object()
                        && v.as_array()
                            .is_none_or(|a| a.iter().all(|x| x.is_string() || x.is_u64()))
                }
                _ => false,
            })
    })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub instance: String,
    pub generation: u64,
    pub mode: Mode,
    pub interval_seconds: u32,
    pub digest: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub profile: Value,
    pub gateway_port: Option<u16>,
    pub wireguard_port: Option<u16>,
    pub keepalive: Option<u16>,
    pub peer: Option<String>,
    pub sources: Value,
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Applied,
    Rejected,
    RolledBack,
    Failed,
    Unchanged,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub client: u64,
    pub sequence: u64,
    pub target: u64,
    pub active: u64,
    pub outcome: Outcome,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Manifest,
    Snapshot(u64),
    Receipt(Receipt),
}
impl Request {
    pub fn path(&self) -> &'static str {
        match self {
            Self::Manifest => "/v1/profile/manifest",
            Self::Snapshot(_) => "/v1/profile/snapshot",
            Self::Receipt(_) => "/v1/profile/receipt",
        }
    }
    pub(super) fn from_http<B>(req: &hyper::Request<B>) -> Option<Self> {
        if req.headers().get("host")? != HOST || req.uri().query().is_some() {
            return None;
        }
        let q = match (req.method(), req.uri().path()) {
            (&Method::GET, "/v1/profile/manifest") => Self::Manifest,
            (&Method::GET, "/v1/profile/snapshot") => Self::Snapshot(
                req.headers()
                    .get("bifrost-generation")?
                    .to_str()
                    .ok()?
                    .parse()
                    .ok()?,
            ),
            (&Method::POST, "/v1/profile/receipt") => Self::Receipt(
                serde_json::from_slice(req.headers().get("bifrost-receipt")?.as_bytes()).ok()?,
            ),
            _ => return None,
        };
        Some(q)
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

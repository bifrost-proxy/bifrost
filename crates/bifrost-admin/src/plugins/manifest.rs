use super::*;
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    pub manifest: Manifest,
    #[serde(default)]
    pub script: String,
    #[serde(default)]
    pub react: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum PluginKind {
    #[default]
    App,
    SkillPack,
    Hybrid,
}

fn is_default_kind(kind: &PluginKind) -> bool {
    *kind == PluginKind::App
}

#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum SkillScope {
    #[default]
    Instance,
    Workspace,
    Global,
}

impl SkillScope {
    pub(super) fn breadth(self) -> u8 {
        match self {
            Self::Instance => 0,
            Self::Workspace => 1,
            Self::Global => 2,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub id: String,
    pub title: String,
    pub version: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "is_default_kind")]
    pub kind: PluginKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<SkillScope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<String>,
    #[serde(default = "Data::empty")]
    pub data: Data,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub collections: BTreeMap<String, records::Collection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrations: Vec<lifecycle::Migration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<approval::Rule>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub mounts: Vec<Vec<String>>,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub views: Vec<View>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<jobs::Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<ChannelPolicy>,
}

/// Declarative standalone business app invitation & member eligibility policy.
/// Host kernel reads this policy instead of hardcoding plugin or permission names.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct AppPolicy {
    /// Required permissions for a space member to issue/manage device invitations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_permissions: Vec<String>,
    /// Allowed mount permission sets for members eligible to be invited to standalone app login.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invitee_mounts: Vec<Vec<String>>,
}

impl AppPolicy {
    pub fn allows_host(&self, permissions: &[String]) -> bool {
        !self.host_permissions.is_empty()
            && self
                .host_permissions
                .iter()
                .all(|req| permissions.iter().any(|p| p == req))
    }

    pub fn allows_invitee(&self, permissions: &[String]) -> bool {
        self.invitee_mounts.iter().any(|grant| {
            grant.len() == permissions.len() && grant.iter().all(|p| permissions.contains(p))
        })
    }
}

/// Declarative IM channel command & approval routing policy.
/// Host kernel performs data-driven dispatch from installed manifests with zero business literals.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelPolicy {
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_instance_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<ChannelViewRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ChannelApprovalRule>,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelViewRule {
    pub keywords: Vec<String>,
    pub view: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelApprovalRule {
    pub action: String,
    pub pending_keywords: Vec<String>,
    pub draft_prefix: String,
    pub unit_separator: String,
    pub amount_field: String,
    pub amount_min: u64,
    pub amount_max: u64,
    pub note_field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_label: Option<String>,
    pub verbs: ChannelApprovalVerbs,
    #[serde(default, skip_serializing_if = "ChannelApprovalCopy::is_empty")]
    pub copy: ChannelApprovalCopy,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelApprovalVerbs {
    pub request: String,
    pub approve: String,
    pub reject: String,
    pub execute: String,
}

impl ChannelApprovalVerbs {
    pub fn contains(&self, verb: &str) -> bool {
        verb == self.request || verb == self.approve || verb == self.reject || verb == self.execute
    }
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelApprovalCopy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_approved: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_rejected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_executed: Option<String>,
}

impl ChannelApprovalCopy {
    fn is_empty(&self) -> bool {
        self.draft_hint.is_none()
            && self.waiting_review.is_none()
            && self.no_pending.is_none()
            && self.review_hint.is_none()
            && self.execute_hint.is_none()
            && self.status_pending.is_none()
            && self.status_approved.is_none()
            && self.status_rejected.is_none()
            && self.status_executed.is_none()
    }
}

fn valid_channel_token(s: &str, max_chars: usize, allow_space: bool) -> bool {
    let chars = s.chars().count();
    !s.is_empty()
        && chars <= max_chars
        && (allow_space || (!s.chars().any(char::is_whitespace) && s.trim() == s))
        && !s.chars().any(char::is_control)
}

pub(super) fn is_sensitive_data_field(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| {
            matches!(
                part,
                "secret"
                    | "password"
                    | "passwd"
                    | "token"
                    | "credential"
                    | "credentials"
                    | "private"
                    | "apikey"
                    | "cookie"
                    | "ssn"
            )
        })
        || matches!(
            lower.as_str(),
            "api_key" | "private_key" | "access_key" | "secret_key" | "auth_token"
        )
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Data {
    pub version: u32,
    pub fields: Schema,
    pub initial: Value,
}

impl Data {
    pub(super) fn empty() -> Self {
        Self {
            version: 1,
            fields: BTreeMap::new(),
            initial: json!({}),
        }
    }
}

pub(super) type Schema = BTreeMap<String, Kind>;
#[derive(Debug, Deserialize, Serialize, PartialEq, Clone)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    String,
    Number,
    Integer,
    Boolean,
    Array,
    Object,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Action {
    pub id: String,
    pub description: String,
    pub permission: String,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_policy: Option<WritePolicy>,
    pub input: Schema,
    pub output: Schema,
    pub example: Value,
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Read,
    Write,
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum WritePolicy {
    Auto,
    Confirm,
    Approval,
}

impl WritePolicy {
    pub(super) fn strictness(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Confirm => 1,
            Self::Approval => 2,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct View {
    pub id: String,
    pub title: String,
    pub kind: ViewKind,
    #[serde(
        default,
        rename = "pairedTree",
        deserialize_with = "pairing::reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub paired_tree: Option<String>,
    pub query: String,
    pub actions: Vec<String>,
    #[serde(default)]
    pub components: Vec<Component>,
}
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum ViewKind {
    Declarative,
    Tree,
    React,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Component {
    Form {
        label: String,
        action: String,
    },
    Statistic {
        label: String,
        field: String,
    },
    Table {
        label: String,
        field: String,
        columns: Vec<String>,
    },
    List {
        label: String,
        field: String,
    },
    Chart {
        label: String,
        field: String,
    },
}
pub(super) fn id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        && !matches!(s, "__proto__" | "constructor" | "prototype" | "." | "..")
}
pub(super) fn unique<'a>(names: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = HashSet::new();
    names.into_iter().all(|n| id(n) && seen.insert(n)) && seen.len() <= 64
}
pub(super) fn check(schema: &Schema, value: &Value) -> Result<()> {
    ensure(
        value.as_object().is_some_and(|v| v.len() == schema.len())
            && schema.len() <= 64
            && schema.iter().all(|(k, t)| {
                let v = &value[k];
                id(k)
                    && match t {
                        Kind::String => v.is_string(),
                        Kind::Number => v.is_number(),
                        Kind::Integer => v
                            .as_i64()
                            .is_some_and(|i| i.unsigned_abs() <= 9_007_199_254_740_991),
                        Kind::Boolean => v.is_boolean(),
                        Kind::Array => v.is_array(),
                        Kind::Object => v.is_object(),
                    }
            }),
        "schema mismatch",
    )
}
impl Manifest {
    pub fn effective_scope(&self) -> SkillScope {
        self.scope.unwrap_or(if self.kind == PluginKind::SkillPack {
            SkillScope::Global
        } else {
            SkillScope::Instance
        })
    }
    pub fn action(&self, name: &str) -> Result<&Action> {
        self.actions
            .iter()
            .find(|a| a.id == name)
            .ok_or(Error::Invalid("unknown action"))
    }
    pub fn has_approval_rule(&self, action_id: &str) -> bool {
        self.approvals.iter().any(|r| r.action == action_id)
    }
    pub fn is_compensation_action(&self, action_id: &str) -> bool {
        self.approvals
            .iter()
            .any(|r| r.compensate.as_deref() == Some(action_id))
    }
    pub fn effective_write_policy(&self, action: &Action) -> Option<WritePolicy> {
        if action.mode == Mode::Read {
            return None;
        }
        if self.has_approval_rule(&action.id) || self.is_compensation_action(&action.id) {
            return Some(WritePolicy::Approval);
        }
        Some(action.write_policy.unwrap_or(WritePolicy::Confirm))
    }
    pub fn version(&self) -> Result<Version> {
        Version::parse(&self.version).map_err(|_| Error::Invalid("invalid version"))
    }
    pub fn can_mount(&self, permissions: &[String]) -> bool {
        self.mounts.iter().any(|grant| {
            grant.len() == permissions.len() && grant.iter().all(|p| permissions.contains(p))
        })
    }
    pub fn compatible(&self) -> Result<()> {
        ensure(
            Version::parse(env!("CARGO_PKG_VERSION"))
                .is_ok_and(|v| VersionReq::parse(&self.host).is_ok_and(|r| r.matches(&v))),
            "incompatible host",
        )
    }
}
impl Package {
    pub fn validate(&self) -> Result<()> {
        let m = &self.manifest;
        lifecycle::validate(m)?;
        m.version()?;
        m.compatible()?;
        records::validate(m)?;
        approval::validate(m)?;
        let effective_scope = m.effective_scope();
        let is_skill_pack = m.kind == PluginKind::SkillPack;
        ensure(
            id(&m.id)
                && !m.title.trim().is_empty()
                && m.title.len() <= 160
                && m.mounts.len() <= 32
                && m.mounts.iter().all(|grant| {
                    !grant.is_empty()
                        && unique(grant.iter().map(String::as_str))
                        && grant.iter().all(|s| m.permissions.contains(s))
                })
                && m.spaces.len() <= 32
                && unique(m.spaces.iter().map(String::as_str))
                && (m.spaces.is_empty() || effective_scope == SkillScope::Workspace)
                && m.data.version > 0
                && unique(m.permissions.iter().map(String::as_str))
                && unique(m.actions.iter().map(|a| a.id.as_str()))
                && unique(m.views.iter().map(|v| v.id.as_str()))
                && self.react.len() <= 512 * 1024
                && encode(m)?.len() <= 64 * 1024,
            "invalid manifest or package size",
        )?;
        if is_skill_pack {
            ensure(
                effective_scope != SkillScope::Instance
                    && !self.skills.is_empty()
                    && self.script.trim().is_empty()
                    && self.react.trim().is_empty()
                    && m.actions.is_empty()
                    && m.views.is_empty()
                    && m.collections.is_empty()
                    && m.approvals.is_empty()
                    && m.capabilities.is_empty()
                    && m.app.is_none()
                    && m.channel.is_none(),
                "invalid skill_pack manifest or package",
            )?;
        } else {
            ensure(
                !m.actions.is_empty()
                    && !self.script.trim().is_empty()
                    && (m.kind != PluginKind::Hybrid || !self.skills.is_empty()),
                "invalid app or hybrid manifest",
            )?;
        }
        check(&m.data.fields, &m.data.initial)?;
        ensure(
            m.data.fields.keys().all(|k| !is_sensitive_data_field(k)),
            "sensitive fields must use a policy-protected collection, not shared data",
        )?;
        validate_app_policy(m)?;
        validate_channel_policy(m)?;
        jobs::validate(m)?;
        skills::validate(self)?;
        if !self.react.is_empty() {
            bifrost_script::validate_plugin_view(&self.react)
                .map_err(|_| Error::Invalid("invalid view.js"))?;
        }
        if !is_skill_pack {
            let exported = bifrost_script::run_plugin(&self.script, &json!({}))
                .map_err(|_| Error::Invalid("invalid main.js"))?;
            for a in &m.actions {
                let approval_ruled = m.has_approval_rule(&a.id);
                let compensation_ruled = m.is_compensation_action(&a.id);
                let valid_write_policy = match (a.mode, a.write_policy) {
                    (Mode::Read, None) => true,
                    (Mode::Read, Some(_)) => false,
                    (Mode::Write, Some(WritePolicy::Approval)) => approval_ruled,
                    (Mode::Write, Some(WritePolicy::Auto | WritePolicy::Confirm)) => {
                        !approval_ruled && !compensation_ruled
                    }
                    (Mode::Write, None) => true,
                };
                ensure(
                    m.permissions.contains(&a.permission)
                        && !a.description.trim().is_empty()
                        && a.output.len() <= 64
                        && a.output.keys().all(|k| id(k))
                        && valid_write_policy
                        && exported
                            .as_array()
                            .is_some_and(|xs| xs.iter().any(|v| v == &a.id)),
                    "invalid action export, permission or write_policy",
                )?;
                check(&a.input, &a.example)?;
            }
        }
        pairing::validate(m)?;
        for v in &m.views {
            let q = m.action(&v.query)?;
            ensure(
                q.mode == Mode::Read
                    && q.input.is_empty()
                    && v.actions.iter().all(|a| m.action(a).is_ok())
                    && !v.title.trim().is_empty()
                    && match v.kind {
                        ViewKind::Tree => {
                            q.output.get("tree") == Some(&Kind::Object)
                                && v.components.len() <= 32
                                && v.components
                                    .iter()
                                    .all(|c| matches!(c, Component::Form { .. }))
                        }
                        ViewKind::React => !self.react.trim().is_empty() && v.components.is_empty(),
                        ViewKind::Declarative => {
                            !v.components.is_empty() && v.components.len() <= 32
                        }
                    },
                "invalid view",
            )?;
            for c in &v.components {
                let ok = match c {
                    Component::Form { action, .. } => v.actions.contains(action),
                    Component::Statistic { field, .. } => matches!(
                        q.output.get(field),
                        Some(Kind::Integer | Kind::Number | Kind::String)
                    ),
                    Component::Table { columns, field, .. } => {
                        !columns.is_empty()
                            && unique(columns.iter().map(String::as_str))
                            && q.output.get(field) == Some(&Kind::Array)
                    }
                    Component::Chart { field, .. } | Component::List { field, .. } => {
                        q.output.get(field) == Some(&Kind::Array)
                    }
                };
                ensure(ok, "invalid component binding")?;
            }
        }
        Ok(())
    }
}

fn validate_app_policy(m: &Manifest) -> Result<()> {
    let Some(app) = &m.app else {
        return Ok(());
    };
    ensure(
        !app.host_permissions.is_empty()
            && unique(app.host_permissions.iter().map(String::as_str))
            && app
                .host_permissions
                .iter()
                .all(|p| m.permissions.contains(p))
            && !app.invitee_mounts.is_empty()
            && app.invitee_mounts.len() <= 32
            && app.invitee_mounts.iter().all(|grant| {
                !grant.is_empty()
                    && unique(grant.iter().map(String::as_str))
                    && m.can_mount(grant)
                    && !app.allows_host(grant)
            }),
        "invalid app invitation policy",
    )
}

fn validate_channel_policy(m: &Manifest) -> Result<()> {
    let Some(ch) = &m.channel else {
        return Ok(());
    };
    ensure(
        valid_channel_token(&ch.prefix, 32, false)
            && ch
                .help
                .as_deref()
                .is_none_or(|s| valid_channel_token(s, 384, true))
            && ch
                .multi_instance_hint
                .as_deref()
                .is_none_or(|s| valid_channel_token(s, 160, true))
            && ch.views.len() <= 16
            && (!ch.views.is_empty() || ch.approval.is_some()),
        "invalid channel policy",
    )?;
    let mut seen_keywords = HashSet::new();
    for rule in &ch.views {
        ensure(
            !rule.keywords.is_empty()
                && rule.keywords.len() <= 16
                && rule
                    .keywords
                    .iter()
                    .all(|k| valid_channel_token(k, 32, false) && seen_keywords.insert(k.as_str()))
                && m.views.iter().any(|v| {
                    v.id == rule.view && (v.kind == ViewKind::Tree || v.paired_tree.is_some())
                }),
            "invalid channel view rule",
        )?;
    }
    if let Some(ap) = &ch.approval {
        let action = m.action(&ap.action)?;
        let verbs = [
            ap.verbs.request.as_str(),
            ap.verbs.approve.as_str(),
            ap.verbs.reject.as_str(),
            ap.verbs.execute.as_str(),
        ];
        let mut distinct_verbs = HashSet::new();
        ensure(
            m.approvals.iter().any(|r| r.action == ap.action)
                && action.input.get(&ap.amount_field) == Some(&Kind::Integer)
                && action.input.get(&ap.note_field) == Some(&Kind::String)
                && ap.amount_min >= 1
                && ap.amount_min <= ap.amount_max
                && !ap.pending_keywords.is_empty()
                && ap.pending_keywords.len() <= 16
                && ap
                    .pending_keywords
                    .iter()
                    .all(|k| valid_channel_token(k, 32, false) && seen_keywords.insert(k.as_str()))
                && valid_channel_token(&ap.draft_prefix, 32, false)
                && !ap.unit_separator.is_empty()
                && ap.unit_separator.chars().count() <= 16
                && !ap.unit_separator.chars().any(char::is_control)
                && ap
                    .unit_label
                    .as_deref()
                    .is_none_or(|s| valid_channel_token(s, 16, false))
                && verbs
                    .iter()
                    .all(|v| valid_channel_token(v, 32, false) && distinct_verbs.insert(*v)),
            "invalid channel approval rule",
        )?;
    }
    Ok(())
}

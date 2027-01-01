use super::*;
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    pub manifest: Manifest,
    pub script: String,
    #[serde(default)]
    pub react: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub id: String,
    pub title: String,
    pub version: String,
    pub host: String,
    pub data: Data,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub collections: BTreeMap<String, records::Collection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrations: Vec<lifecycle::Migration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<approval::Rule>,
    pub permissions: Vec<String>,
    pub mounts: Vec<Vec<String>>,
    pub actions: Vec<Action>,
    pub views: Vec<View>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<jobs::Capability>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Data {
    pub version: u32,
    pub fields: Schema,
    pub initial: Value,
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
    pub input: Schema,
    pub output: Schema,
    pub example: Value,
}
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Read,
    Write,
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
    pub fn action(&self, name: &str) -> Result<&Action> {
        self.actions
            .iter()
            .find(|a| a.id == name)
            .ok_or(Error::Invalid("unknown action"))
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
                && m.data.version > 0
                && !m.actions.is_empty()
                && unique(m.permissions.iter().map(String::as_str))
                && unique(m.actions.iter().map(|a| a.id.as_str()))
                && unique(m.views.iter().map(|v| v.id.as_str()))
                && self.react.len() <= 512 * 1024
                && encode(m)?.len() <= 64 * 1024,
            "invalid manifest or package size",
        )?;
        check(&m.data.fields, &m.data.initial)?;
        jobs::validate(m)?;
        skills::validate(self)?;
        if !self.react.is_empty() {
            bifrost_script::validate_plugin_view(&self.react)
                .map_err(|_| Error::Invalid("invalid view.js"))?;
        }
        let exported = bifrost_script::run_plugin(&self.script, &json!({}))
            .map_err(|_| Error::Invalid("invalid main.js"))?;
        for a in &m.actions {
            ensure(
                m.permissions.contains(&a.permission)
                    && !a.description.trim().is_empty()
                    && a.output.len() <= 64
                    && a.output.keys().all(|k| id(k))
                    && exported
                        .as_array()
                        .is_some_and(|xs| xs.iter().any(|v| v == &a.id)),
                "invalid action export or permission",
            )?;
            check(&a.input, &a.example)?;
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

//! Only the host constructs grants. Neither action arguments nor JavaScript
//! define the current subject, the effective permissions, or the row scope.
//!
//! Row scopes form a strict lattice: `Own` ⊆ `Role` (team/role scope via `scope_field`) ⊆ `All`.
//! Sensitive fields must be declared in policy-protected `collections`, never in shared legacy `data`.
use super::*;
use database::RowFilter;
use std::collections::BTreeSet;

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    owner: String,
    /// Optional indexed string field holding the team/role/org scope value for
    /// `scope: "role"` rules. Required whenever any rule uses `scope: "role"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope_field: Option<String>,
    rules: Vec<Rule>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Own,
    /// Team / role scope: rows whose `scope_field` matches the caller's Space role.
    Role,
    All,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Rule {
    permission: String,
    scope: Scope,
    #[serde(default)]
    read: Vec<String>,
    #[serde(default)]
    write: Vec<String>,
    #[serde(default)]
    remove: bool,
}

impl Policy {
    pub(super) fn valid(&self, def: &Collection, m: &Manifest) -> bool {
        let valid_scope_field = self.scope_field.as_ref().is_none_or(|field| {
            field != &self.owner
                && matches!(def.fields.get(field), Some(Kind::String))
                && def.indexes.contains(field)
        });
        let uses_role_scope = self.rules.iter().any(|r| r.scope == Scope::Role);
        matches!(def.fields.get(&self.owner), Some(Kind::String))
            && valid_scope_field
            && (!uses_role_scope || self.scope_field.is_some())
            && self.rules.len() <= 64
            && self.rules.iter().all(|rule| {
                m.permissions.contains(&rule.permission)
                    && (!rule.read.is_empty() || !rule.write.is_empty() || rule.remove)
                    && [&rule.read, &rule.write].iter().all(|fields| {
                        manifest::unique(fields.iter().map(String::as_str))
                            && fields.iter().all(|field| def.fields.contains_key(field))
                    })
            })
    }

    // Compare the union per permission and scope, independent of rule order.
    fn expands(&self, old: &Self) -> bool {
        self.owner != old.owner
            || self.scope_field != old.scope_field
            || self.rules.iter().any(|rule| {
                let previous = old.rights(std::slice::from_ref(&rule.permission), rule.scope);
                !rule.read.iter().all(|key| previous.read.contains(key))
                    || !rule.write.iter().all(|key| previous.write.contains(key))
                    || (rule.remove && !previous.remove)
            })
    }

    fn rights(&self, permissions: &[String], scope: Scope) -> Rights {
        let mut rights = Rights::default();
        for rule in &self.rules {
            let applies = match scope {
                Scope::Own => true,
                Scope::Role => matches!(rule.scope, Scope::Role | Scope::All),
                Scope::All => rule.scope == Scope::All,
            };
            if permissions.contains(&rule.permission) && applies {
                rights.read.extend(rule.read.iter().cloned());
                rights.write.extend(rule.write.iter().cloned());
                rights.remove |= rule.remove;
            }
        }
        rights
    }
}

impl Collection {
    pub(in crate::plugins) fn expands(&self, previous: &Self) -> bool {
        match (&previous.policy, &self.policy) {
            (Some(_), None) => true,
            (Some(old), Some(new)) => new.expands(old),
            _ => false,
        }
    }

    pub(in crate::plugins) fn compatible(&self, previous: &Self) -> bool {
        self.fields == previous.fields && self.indexes == previous.indexes
    }

    // Existing shared rows have no host-verified attribution.
    pub(in crate::plugins) fn changes_owner(&self, previous: &Self) -> bool {
        self.policy.as_ref().is_some_and(|next| {
            previous
                .policy
                .as_ref()
                .is_none_or(|old| old.owner != next.owner || old.scope_field != next.scope_field)
        })
    }

    pub(in crate::plugins) fn protected(&self) -> bool {
        self.policy.is_some()
    }
}

#[derive(Default, Serialize)]
struct Rights {
    read: BTreeSet<String>,
    write: BTreeSet<String>,
    remove: bool,
}

#[derive(Serialize)]
pub(super) struct Access {
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    member: String,
    #[serde(skip)]
    scope_field: Option<String>,
    #[serde(skip)]
    role: Option<String>,
    own: Rights,
    #[serde(rename = "role", skip_serializing_if = "Option::is_none")]
    role_rights: Option<Rights>,
    all: Rights,
}

impl Access {
    pub(super) fn bind(
        db: &Store,
        instance: &str,
        actor: &Actor,
        defs: &Collections,
        allow_write: bool,
    ) -> Result<BTreeMap<String, Self>> {
        let mut result = BTreeMap::new();
        if !defs.values().any(Collection::protected) {
            return Ok(result);
        }
        let member = access::context(db, actor, instance)?["member"]
            .as_str()
            .ok_or(Error::Denied)?
            .to_owned();
        let role = actor.space_role(db, instance)?;
        let permissions = if actor.role == "owner" {
            vec![]
        } else {
            actor.allowed(db, instance)?
        };
        for (name, def) in defs {
            let Some(policy) = &def.policy else { continue };
            let rights = |scope| {
                if actor.role == "owner" {
                    Rights {
                        read: def.fields.keys().cloned().collect(),
                        write: def.fields.keys().cloned().collect(),
                        remove: true,
                    }
                } else {
                    let mut rights = policy.rights(&permissions, scope);
                    if !allow_write {
                        rights.write.clear();
                        rights.remove = false;
                    }
                    rights
                }
            };
            let role_rights = policy.scope_field.as_ref().map(|_| rights(Scope::Role));
            result.insert(
                name.clone(),
                Self {
                    owner: policy.owner.clone(),
                    member: member.clone(),
                    scope_field: policy.scope_field.clone(),
                    role: role.clone(),
                    own: rights(Scope::Own),
                    role_rights,
                    all: rights(Scope::All),
                },
            );
        }
        Ok(result)
    }

    fn matches_role_scope(&self, row: &Value) -> bool {
        matches!(
            (&self.scope_field, &self.role),
            (Some(field), Some(role)) if row.get(field).and_then(Value::as_str) == Some(role.as_str())
        )
    }

    fn rights(&self, row: &Value) -> &Rights {
        if row[&self.owner] == self.member {
            &self.own
        } else if self.matches_role_scope(row) {
            self.role_rights.as_ref().unwrap_or(&self.all)
        } else {
            &self.all
        }
    }

    pub(super) fn project(&self, mut row: Value) -> Value {
        let rights = self.rights(&row);
        if rights.read.is_empty() {
            return Value::Null;
        }
        if let Some(fields) = row.as_object_mut() {
            fields.retain(|field, _| rights.read.contains(field));
        }
        row
    }

    // Apply the narrowest scope required by every filter AND the aggregate
    // operand before ordering, limiting or counting either side of the UNION.
    pub(super) fn row_filter<'a>(
        &'a self,
        fields: impl Iterator<Item = &'a String>,
    ) -> Result<RowFilter<'a>> {
        if self.own.read.is_empty() {
            return Err(Error::Denied);
        }
        let mut all_covers = !self.all.read.is_empty();
        let mut role_covers = self
            .role_rights
            .as_ref()
            .is_some_and(|r| !r.read.is_empty())
            && self.scope_field.is_some()
            && self.role.is_some();

        for field in fields {
            if !self.own.read.contains(field) {
                return Err(Error::Denied);
            }
            all_covers &= self.all.read.contains(field);
            if role_covers {
                role_covers &= self
                    .role_rights
                    .as_ref()
                    .is_some_and(|r| r.read.contains(field));
            }
        }
        if all_covers {
            Ok(RowFilter::None)
        } else if role_covers {
            Ok(RowFilter::OwnOrScope {
                owner_field: &self.owner,
                member: &self.member,
                scope_field: self.scope_field.as_deref().expect("checked above"),
                scope_value: self.role.as_deref().expect("checked above"),
            })
        } else {
            Ok(RowFilter::OwnOnly {
                owner_field: &self.owner,
                member: &self.member,
            })
        }
    }

    pub(super) fn mutate(&self, old: Option<&str>, data: Option<Value>) -> Result<Option<Value>> {
        let Some(mut data) = data else {
            let row = serde_json::from_str(old.ok_or(Error::Denied)?)?;
            return if self.rights(&row).remove {
                Ok(None)
            } else {
                Err(Error::Denied)
            };
        };
        let fields = data.as_object_mut().ok_or(Error::Denied)?;
        if let Some(old) = old {
            // Resolve permissions against the stored (possibly staged) owner and team scope.
            // Merge only authorized patch keys, never return or replace hidden fields.
            let mut row: Value = serde_json::from_str(old)?;
            let rights = self.rights(&row);
            let changes_scope = self.scope_field.as_ref().is_some_and(|sf| {
                fields
                    .get(sf)
                    .is_some_and(|next| next != &row[sf] && !self.all.write.contains(sf))
            });
            if fields.is_empty()
                || fields.keys().any(|field| !rights.write.contains(field))
                || fields
                    .get(&self.owner)
                    .is_some_and(|v| v != &row[&self.owner])
                || changes_scope
            {
                return Err(Error::Denied);
            }
            row.as_object_mut().ok_or(Error::Denied)?.append(fields);
            Ok(Some(row))
        } else {
            let target = fields
                .entry(self.owner.clone())
                .or_insert_with(|| json!(self.member));
            let own = *target == self.member;
            if !own
                && !target.as_str().is_some_and(|id| {
                    id.len() == 64
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            {
                return Err(Error::Denied);
            }
            let cross_team_insert = self.scope_field.as_ref().is_some_and(|sf| {
                !self.all.write.contains(sf)
                    && fields
                        .get(sf)
                        .is_some_and(|val| self.role.as_deref() != val.as_str())
            });
            if cross_team_insert {
                return Err(Error::Denied);
            }
            let in_role_scope = !own
                && matches!(
                    (&self.scope_field, &self.role),
                    (Some(sf), Some(role))
                        if fields.get(sf).and_then(Value::as_str) == Some(role.as_str())
                );
            let rights = if own {
                &self.own
            } else if in_role_scope {
                self.role_rights.as_ref().unwrap_or(&self.all)
            } else {
                &self.all
            };
            if rights.write.is_empty()
                || fields
                    .keys()
                    .any(|field| !(own && field == &self.owner || rights.write.contains(field)))
            {
                return Err(Error::Denied);
            }
            Ok(Some(data))
        }
    }
}

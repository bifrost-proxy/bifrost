//! Only the host constructs grants. Neither action arguments nor JavaScript
//! define the current subject, the effective permissions, or the row scope.
use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    owner: String,
    rules: Vec<Rule>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Own,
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
        matches!(def.fields.get(&self.owner), Some(Kind::String))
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
            if permissions.contains(&rule.permission)
                && (scope == Scope::Own || rule.scope == Scope::All)
            {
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
                .is_none_or(|old| old.owner != next.owner)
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
    own: Rights,
    all: Rights,
}

impl Access {
    pub(super) fn bind(
        db: &Connection,
        instance: &str,
        actor: &Actor,
        defs: &Collections,
    ) -> Result<BTreeMap<String, Self>> {
        let mut result = BTreeMap::new();
        if !defs.values().any(Collection::protected) {
            return Ok(result);
        }
        let member = access::context(db, actor, instance)?["member"]
            .as_str()
            .ok_or(Error::Denied)?
            .to_owned();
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
                    if actor.role == "worker" {
                        rights.write.clear();
                        rights.remove = false;
                    }
                    rights
                }
            };
            result.insert(
                name.clone(),
                Self {
                    owner: policy.owner.clone(),
                    member: member.clone(),
                    own: rights(Scope::Own),
                    all: rights(Scope::All),
                },
            );
        }
        Ok(result)
    }

    fn rights(&self, row: &Value) -> &Rights {
        if row[&self.owner] == self.member {
            &self.own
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
    pub(super) fn predicate<'a>(
        &self,
        fields: impl Iterator<Item = &'a String>,
        args: &mut Vec<Sql>,
    ) -> Result<String> {
        let mut own_only = self.all.read.is_empty();
        if self.own.read.is_empty() {
            return Err(Error::Denied);
        }
        for field in fields {
            if !self.own.read.contains(field) {
                return Err(Error::Denied);
            }
            own_only |= !self.all.read.contains(field);
        }
        if !own_only {
            return Ok(String::new());
        }
        let i = args.len() + 1;
        args.push(format!("$.\"{}\"", self.owner).into());
        args.push(self.member.clone().into());
        Ok(format!(" AND json_extract(doc,?{i})=?{}", i + 1))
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
            // Resolve permissions against the stored (possibly staged) owner.
            // Merge only authorized patch keys, never return or replace hidden fields.
            let mut row: Value = serde_json::from_str(old)?;
            let rights = self.rights(&row);
            if fields.is_empty()
                || fields.keys().any(|field| !rights.write.contains(field))
                || fields
                    .get(&self.owner)
                    .is_some_and(|v| v != &row[&self.owner])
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
            let rights = if own { &self.own } else { &self.all };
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

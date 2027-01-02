//! Instance-bound collections. Scripts never receive a SQL string or connection.
//! The action snapshot is read-only; staged rows live only in a private workspace.
mod policy;
use super::*;
use database::{Filter, Window};
use manifest::{Kind, Schema};
use policy::{Access, Policy};
use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug, Serialize, PartialEq, Clone)]
pub(super) struct Collection {
    fields: Schema,
    indexes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy: Option<Policy>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    shared: bool,
}

// Every manifest, including a stored definition or backup, has one scope.
impl<'de> Deserialize<'de> for Collection {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Declaration {
            fields: Schema,
            #[serde(default)]
            indexes: Vec<String>,
            #[serde(default, deserialize_with = "required_policy")]
            policy: Option<Policy>,
            #[serde(default, deserialize_with = "shared_only")]
            shared: bool,
        }
        let Declaration {
            fields,
            indexes,
            policy,
            shared,
        } = Declaration::deserialize(d)?;
        if shared == policy.is_some() {
            return Err(serde::de::Error::custom(
                "each collection requires exactly one of policy or shared:true",
            ));
        }
        Ok(Self {
            fields,
            indexes,
            policy,
            shared,
        })
    }
}

fn shared_only<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    if !bool::deserialize(d)? {
        return Err(serde::de::Error::custom("shared must be true"));
    }
    Ok(true)
}

// Explicit null is invalid.
fn required_policy<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Policy>, D::Error> {
    Policy::deserialize(d).map(Some)
}

struct Bound {
    def: Collection,
    access: Option<Access>,
}
type Definitions = BTreeMap<String, Bound>;

impl Bound {
    fn project(&self, text: &str) -> Result<Value> {
        let row = serde_json::from_str(text)?;
        Ok(match &self.access {
            Some(access) => access.project(row),
            None => row,
        })
    }
}
type Collections = BTreeMap<String, Collection>;

/// Describe only effective fields, never the complete policy or the member ID.
pub(super) fn describe(db: &Store, actor: &Actor, instance: &str, m: &Manifest) -> Result<Value> {
    let allow_write = if actor.role == "owner" || !actor.is_agent_lease() {
        true
    } else {
        let permissions = actor.allowed(db, instance)?;
        m.actions
            .iter()
            .any(|a| a.mode == Mode::Write && actor.allows(&permissions, m, a))
    };
    Ok(json!(Access::bind(
        db,
        instance,
        actor,
        &m.collections,
        allow_write
    )?))
}

pub(super) fn validate(m: &Manifest) -> Result<()> {
    ensure(
        m.collections.len() <= 16
            && m.collections.iter().all(|(name, c)| {
                id(name)
                    && !c.fields.is_empty()
                    && c.policy.as_ref().is_none_or(|policy| policy.valid(c, m))
                    && manifest::unique(c.fields.keys().map(String::as_str))
                    && c.indexes.len() <= 8
                    && manifest::unique(c.indexes.iter().map(String::as_str))
                    && c.indexes.iter().all(|key| {
                        matches!(
                            c.fields.get(key),
                            Some(Kind::String | Kind::Boolean | Kind::Integer)
                        )
                    })
            }),
        "invalid collection schema, indexes or policy",
    )
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Get {
        collection: String,
        id: String,
    },
    Query {
        collection: String,
        options: Page,
    },
    Aggregate {
        collection: String,
        options: Aggregate,
    },
    Batch {
        collection: String,
        entries: Vec<Mutation>,
    },
    Insert {
        collection: String,
        id: String,
        data: Value,
    },
    Update {
        collection: String,
        id: String,
        data: Value,
    },
    Remove {
        collection: String,
        id: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mutation {
    op: Change,
    collection: String,
    id: String,
    data: Option<Value>,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Change {
    Insert,
    Update,
    Remove,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default, rename = "where")]
    conditions: BTreeMap<String, Value>,
    after: Option<i64>,
    #[serde(default)]
    descending: bool,
    limit: Option<u32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Aggregate {
    #[serde(default, rename = "where")]
    conditions: BTreeMap<String, Value>,
    op: Option<String>,
    field: Option<String>,
}

pub(super) struct Session {
    pub db: Store,
    deadline: Arc<Mutex<Option<Instant>>>,
    instance: String,
    failed: Cell<bool>,
    remaining: Cell<usize>,
    bytes: Cell<usize>,
}
impl Session {
    pub fn new(db: &Store, instance: &str) -> Result<Rc<Self>> {
        let deadline = Arc::new(Mutex::new(None));
        let db = db.snapshot(Arc::clone(&deadline))?;
        Ok(Rc::new(Self {
            db,
            deadline,
            instance: instance.to_owned(),
            failed: Cell::new(false),
            remaining: Cell::new(128),
            bytes: Cell::new(512 * 1024),
        }))
    }
    pub fn bind(
        self: &Rc<Self>,
        collections: &Collections,
        write: bool,
        actor: &Actor,
    ) -> Result<impl Fn(String) -> String + 'static> {
        let session = Rc::clone(self);
        let mut grants = Access::bind(&self.db, &self.instance, actor, collections, write)?;
        let mut definitions = Definitions::new();
        for (name, def) in collections {
            let access = if def.protected() {
                Some(grants.remove(name).ok_or(Error::Denied)?)
            } else {
                None
            };
            definitions.insert(
                name.clone(),
                Bound {
                    def: def.clone(),
                    access,
                },
            );
        }
        *self
            .deadline
            .lock()
            .map_err(|_| Error::Invalid("record timer failed"))? =
            Some(Instant::now() + Duration::from_millis(250));
        Ok(move |text: String| {
            if !session.failed.get() {
                if let Ok(value) = session.request(&definitions, write, &text) {
                    return value;
                }
                session.failed.set(true);
            }
            String::new()
        })
    }
    pub fn finish(&self) -> Result<()> {
        *self
            .deadline
            .lock()
            .map_err(|_| Error::Invalid("record timer failed"))? = None;
        ensure(!self.failed.get(), "record operation rejected")
    }
    fn charge(&self, n: usize) -> Result<()> {
        self.bytes.set(
            self.bytes
                .get()
                .checked_sub(n)
                .ok_or(Error::Invalid("record byte budget exceeded"))?,
        );
        Ok(())
    }
    fn request(&self, defs: &Definitions, write: bool, text: &str) -> Result<String> {
        ensure(text.len() <= 256 * 1024, "record request too large")?;
        self.charge(text.len())?;
        let req: Request = serde_json::from_str(text)?;
        let cost = if let Request::Batch { entries, .. } = &req {
            entries.len()
        } else {
            1
        };
        ensure(
            cost > 0 && cost <= self.remaining.get(),
            "record operation limit",
        )?;
        self.remaining.set(self.remaining.get() - cost);
        let out = match req {
            Request::Get {
                collection,
                id: key,
            } => {
                ensure(id(&key), "invalid record key")?;
                let bound = defs
                    .get(&collection)
                    .ok_or(Error::Invalid("unknown collection"))?;
                match self.get(&collection, &key)? {
                    Some((_, text)) if bound.access.is_some() => encode(&bound.project(&text)?)?,
                    Some((_, text)) => text,
                    None => "null".to_owned(),
                }
            }
            Request::Query {
                collection,
                options,
            } => self.query(defs, collection, options)?,
            Request::Aggregate {
                collection,
                options,
            } => self.aggregate(defs, collection, options)?,
            req => {
                ensure(write, "read cannot mutate records")?;
                let changes = match req {
                    Request::Batch {
                        collection,
                        entries,
                    } => {
                        ensure(collection.is_empty(), "invalid batch")?;
                        entries
                    }
                    Request::Insert {
                        collection,
                        id,
                        data,
                    } => vec![Mutation {
                        op: Change::Insert,
                        collection,
                        id,
                        data: Some(data),
                    }],
                    Request::Update {
                        collection,
                        id,
                        data,
                    } => vec![Mutation {
                        op: Change::Update,
                        collection,
                        id,
                        data: Some(data),
                    }],
                    Request::Remove { collection, id } => vec![Mutation {
                        op: Change::Remove,
                        collection,
                        id,
                        data: None,
                    }],
                    _ => unreachable!(),
                };
                for delta in changes {
                    self.change(defs, delta)?;
                }
                "true".to_owned()
            }
        };
        self.charge(out.len())?;
        Ok(out)
    }

    fn get(&self, name: &str, key: &str) -> Result<Option<(i64, String)>> {
        self.db.ledger()?.get(&self.instance, name, key)
    }
    fn change(&self, defs: &Definitions, delta: Mutation) -> Result<()> {
        let Mutation {
            op,
            collection: name,
            id: key,
            data,
        } = delta;
        ensure(id(&key), "invalid record key")?;
        let bound = defs
            .get(&name)
            .ok_or(Error::Invalid("unknown collection"))?;
        let old = self.get(&name, &key)?;
        ensure(
            old.is_none() == (op == Change::Insert) && data.is_none() == (op == Change::Remove),
            "record conflict",
        )?;
        let def = &bound.def;
        let data = match &bound.access {
            Some(access) => access.mutate(old.as_ref().map(|(_, text)| text.as_str()), data)?,
            None => data,
        };

        let mut indexes = Vec::new();
        let doc = if let Some(data) = data {
            check(&def.fields, &data)?;
            let text = encode(&data)?;
            ensure(text.len() <= 8192, "record too large")?;
            for field in &def.indexes {
                let value = encode(&data[field])?;
                ensure(value.len() <= 512, "index too large")?;
                indexes.push((field.clone(), value));
            }
            Some(text)
        } else {
            None
        };
        self.db.ledger()?.stage(
            &self.instance,
            &name,
            &key,
            doc.as_deref(),
            old.map(|pair| pair.0),
            &indexes,
        )
    }
    fn visible<'a>(
        &'a self,
        bound: &'a Bound,
        collection: &'a str,
        conditions: &'a BTreeMap<String, Value>,
        operand: Option<&'a String>,
    ) -> Result<Filter<'a>> {
        ensure(
            conditions
                .keys()
                .all(|field| bound.def.indexes.contains(field)),
            "condition needs a declared index",
        )?;
        let scope = match &bound.access {
            Some(access) => access.row_filter(conditions.keys().chain(operand))?,
            None => database::RowFilter::None,
        };
        Ok(Filter {
            instance: &self.instance,
            collection,
            scope,
            conditions,
        })
    }
    fn query(&self, defs: &Definitions, name: String, page: Page) -> Result<String> {
        let bound = defs
            .get(&name)
            .ok_or(Error::Invalid("unknown collection"))?;
        let limit = page.limit.unwrap_or(20);
        let protected = bound.access.is_some();
        let after = page.after.unwrap_or(if !protected && page.descending {
            i64::MAX
        } else {
            0
        });
        ensure(
            (1..=100).contains(&limit) && after >= 0,
            "invalid record page",
        )?;

        let filter = self.visible(bound, &name, &page.conditions, None)?;
        let list = self.db.ledger()?.page(
            filter,
            Window {
                after,
                limit,
                descending: page.descending,
                protected,
            },
        )?;
        let mut page = Vec::new();
        let mut cursor = None;
        let mut seq = 0i64;
        let mut bytes = 0;

        for (position, id, text) in list {
            let data = bound.project(&text)?;
            if data.is_null() {
                return Err(Error::Denied);
            }
            bytes += if protected {
                encode(&data)?.len()
            } else {
                text.len()
            } + 128;
            if page.len() == limit as usize || bytes > 56 * 1024 {
                cursor = Some(if protected {
                    after + page.len() as i64
                } else {
                    seq
                });
                break;
            }
            seq = position;
            page.push(json!({"id":id,"data":data}));
        }
        encode(&json!({"rows":page,"next":cursor}))
    }
    fn aggregate(&self, defs: &Definitions, name: String, options: Aggregate) -> Result<String> {
        let bound = defs
            .get(&name)
            .ok_or(Error::Invalid("unknown collection"))?;

        let filter = self.visible(bound, &name, &options.conditions, options.field.as_ref())?;
        use database::Aggregate as Op;
        let agg = match (
            options.op.as_deref().unwrap_or("count"),
            options.field.as_deref(),
        ) {
            ("count", None) => Op::Count,
            (op, Some(field))
                if matches!(
                    bound.def.fields.get(field),
                    Some(Kind::Integer | Kind::Number)
                ) =>
            {
                match op {
                    "sum" => Op::Sum(field),
                    "avg" => Op::Avg(field),
                    "min" => Op::Min(field),
                    "max" => Op::Max(field),
                    _ => return Err(Error::Invalid("invalid aggregate")),
                }
            }
            _ => return Err(Error::Invalid("invalid aggregate")),
        };
        self.db.ledger()?.aggregate(filter, agg)
    }
    pub fn apply(&self, tx: &Store) -> Result<()> {
        tx.ledger()?
            .apply(&self.instance, self.db.ledger()?.changes()?)
    }
}

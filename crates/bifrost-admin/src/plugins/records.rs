//! Instance-bound collections. Scripts never receive a SQL string or connection.
//! The action snapshot is read-only; staged rows live only in SQLite TEMP.
mod policy;
use super::*;
use manifest::{Kind, Schema};
use policy::{Access, Policy};
use rusqlite::{params_from_iter, types::Value as Sql, OpenFlags};
use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Collection {
    fields: Schema,
    #[serde(default)]
    indexes: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_policy"
    )]
    policy: Option<Policy>,
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        deserialize_with = "shared_only"
    )]
    shared: bool,
}

fn shared_only<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    if !bool::deserialize(d)? {
        return Err(serde::de::Error::custom("shared must be true"));
    }
    Ok(true)
}

// Old definitions and trusted local snapshots can still be decoded. This
// distinction comes from the host operation, never a package version flag.
pub(super) fn require_scopes(m: &Manifest) -> Result<()> {
    ensure(
        m.collections
            .values()
            .all(|c| c.shared != c.policy.is_some()),
        "each collection needs either a policy with explicit scopes or shared:true",
    )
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
pub(super) fn describe(
    db: &Connection,
    actor: &Actor,
    instance: &str,
    m: &Manifest,
) -> Result<Value> {
    Ok(json!(Access::bind(db, instance, actor, &m.collections)?))
}

pub(super) fn validate(m: &Manifest) -> Result<()> {
    ensure(
        m.collections.len() <= 16
            && m.collections.iter().all(|(name, c)| {
                id(name)
                    && !c.fields.is_empty()
                    && !(c.shared && c.policy.is_some())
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

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS record_rows(
          instance TEXT NOT NULL, collection TEXT NOT NULL, id TEXT NOT NULL, doc TEXT NOT NULL,
          seq INTEGER PRIMARY KEY AUTOINCREMENT, page_seq INTEGER, UNIQUE(instance,collection,id));
        CREATE TABLE IF NOT EXISTS record_clocks(instance TEXT PRIMARY KEY, high INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS record_index(
          instance TEXT NOT NULL, collection TEXT NOT NULL, field TEXT NOT NULL,
          value TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(instance,collection,field,value,id));
        CREATE INDEX IF NOT EXISTS record_lookup ON record_index(instance,collection,id);
    ",
    )?;
    // Old rows and restored snapshots keep their original physical order. A
    // concurrent opener may finish the migration while we wait for the lock.
    let migrated = || {
        db.prepare("SELECT 1 FROM pragma_table_info('record_rows') WHERE name='page_seq'")?
            .exists([])
    };
    if !migrated()? {
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        if !migrated()? {
            tx.execute_batch("ALTER TABLE record_rows ADD COLUMN page_seq INTEGER")?;
        }
        tx.commit()?;
    }
    db.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS record_page_order
         ON record_rows(instance,collection,COALESCE(page_seq,seq))",
    )?;
    Ok(())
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
    pub db: Connection,
    deadline: Arc<Mutex<Option<Instant>>>,
    instance: String,
    failed: Cell<bool>,
    remaining: Cell<usize>,
    bytes: Cell<usize>,
}
impl Session {
    pub fn new(db: &Connection, instance: &str) -> Result<Rc<Self>> {
        let path = db.path().ok_or(Error::Invalid("missing plugin database"))?;
        let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.execute_batch("
            PRAGMA temp_store=MEMORY;
            CREATE TEMP TABLE changes(collection TEXT,id TEXT,doc TEXT,seq INTEGER,PRIMARY KEY(collection,id));
            CREATE TEMP TABLE entries(collection TEXT,field TEXT,value TEXT,id TEXT);
        ")?;
        // rusqlite requires an exclusive connection to register a hook. Install
        // once, before sharing the session, and arm it only for the JS callback.
        let deadline = Arc::new(Mutex::new(None));
        let timer = Arc::clone(&deadline);
        db.progress_handler(
            1000,
            Some(move || {
                timer
                    .lock()
                    .map_or(true, |end| end.is_some_and(|t| Instant::now() >= t))
            }),
        )?;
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
        let mut grants = Access::bind(&self.db, &self.instance, actor, collections)?;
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
        let staged: Option<(i64, Option<String>)> = self
            .db
            .query_row(
                "SELECT seq,doc FROM changes WHERE collection=? AND id=?",
                params![name, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((seq, doc)) = staged {
            return Ok(doc.map(|d| (seq, d)));
        }
        Ok(self
            .db
            .query_row(
                "SELECT COALESCE(page_seq,seq),doc FROM record_rows WHERE instance=? AND collection=? AND id=?",
                params![self.instance, name, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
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
        self.db.execute(
            "DELETE FROM entries WHERE collection=? AND id=?",
            params![name, key],
        )?;
        let doc = if let Some(data) = data {
            check(&def.fields, &data)?;
            let text = encode(&data)?;
            ensure(text.len() <= 8192, "record too large")?;
            for field in &def.indexes {
                let value = encode(&data[field])?;
                ensure(value.len() <= 512, "index too large")?;
                self.db.execute(
                    "INSERT INTO entries VALUES(?,?,?,?)",
                    params![name, field, value, key],
                )?;
            }
            Some(text)
        } else {
            None
        };
        // Freeze the cursor before JS can return it. The SQLite rowid may
        // advance independently (another instance commits), or lag behind
        // (a staged insert is removed). Never reuse either high-water mark.
        // Replacing a tombstone must keep the position that the final upsert
        // will retain, even if remove and insert occur in different batches.
        self.db.execute(
            "INSERT INTO changes VALUES(?,?,?,COALESCE(?,
                MAX(COALESCE((SELECT seq FROM sqlite_sequence WHERE name='record_rows'),0),
                    COALESCE((SELECT high FROM record_clocks WHERE instance=?5),0),
                    (SELECT COALESCE(MAX(seq),0) FROM changes))+1))
             ON CONFLICT(collection,id) DO UPDATE SET doc=excluded.doc",
            params![name, key, doc, old.map(|pair| pair.0), self.instance],
        )?;
        Ok(())
    }

    // Never interpolate plugin data into SQL. All variable conditions use the
    // same index lookup with separately bound field names and JSON scalars.
    fn visible(
        &self,
        bound: &Bound,
        name: String,
        conditions: BTreeMap<String, Value>,
        operand: Option<&String>,
    ) -> Result<(String, Vec<Sql>)> {
        let mut args = vec![self.instance.clone().into(), name.into()];
        let mut main = String::from(
            "SELECT COALESCE(page_seq,seq) AS seq,id,doc FROM record_rows r WHERE instance=?1 AND collection=?2
            AND NOT EXISTS(SELECT 1 FROM changes c WHERE c.collection=?2 AND c.id=r.id)",
        );
        let mut temp =
            String::from("SELECT seq,id,doc FROM changes WHERE collection=?2 AND doc IS NOT NULL");
        if let Some(access) = &bound.access {
            let predicate = access.predicate(conditions.keys().chain(operand), &mut args)?;
            main.push_str(&predicate);
            temp.push_str(&predicate);
        }
        for (field, val) in conditions {
            ensure(
                bound.def.indexes.contains(&field),
                "condition needs a declared index",
            )?;
            let a = args.len() + 1;
            let b = a + 1;
            args.push(field.into());
            args.push(encode(&val)?.into());
            main.push_str(&format!(" AND id IN (SELECT id FROM record_index WHERE instance=?1 AND collection=?2 AND field=?{a} AND value=?{b})"));
            temp.push_str(&format!(" AND id IN (SELECT id FROM entries WHERE collection=?2 AND field=?{a} AND value=?{b})"));
        }
        Ok((format!("({main} UNION ALL {temp})"), args))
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
        let (from, mut args) = self.visible(bound, name, page.conditions, None)?;
        // A global SQLite sequence leaks the number of unrelated records. For
        // protected collections the cursor counts only visible, matching rows.
        let order = if page.descending { "DESC" } else { "ASC" };
        let clause = if protected {
            args.push(i64::from(limit + 1).into());
            args.push(after.into());
            format!("ORDER BY seq {order} LIMIT ? OFFSET ?")
        } else {
            args.push(after.into());
            args.push(i64::from(limit + 1).into());
            let cmp = if page.descending { "<" } else { ">" };
            format!("WHERE seq{cmp}? ORDER BY seq {order} LIMIT ?")
        };
        let mut stmt = self
            .db
            .prepare(&format!("SELECT seq,id,doc FROM {from} {clause}"))?;
        let mut list = stmt.query(params_from_iter(args))?;
        let mut page = Vec::new();
        let mut cursor = None;
        let mut seq = 0i64;
        let mut bytes = 0;
        while let Some(row) = list.next()? {
            let text: String = row.get(2)?;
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
            seq = row.get(0)?;
            page.push(json!({"id":row.get::<_,String>(1)?,"data":data}));
        }
        encode(&json!({"rows":page,"next":cursor}))
    }
    fn aggregate(&self, defs: &Definitions, name: String, options: Aggregate) -> Result<String> {
        let bound = defs
            .get(&name)
            .ok_or(Error::Invalid("unknown collection"))?;
        let (from, mut args) =
            self.visible(bound, name, options.conditions, options.field.as_ref())?;
        let op = options.op.as_deref().unwrap_or("count");
        let expression = match (op, options.field) {
            ("count", None) => "count(*)".to_owned(),
            ("sum" | "min" | "max" | "avg", Some(field))
                if matches!(
                    bound.def.fields.get(&field),
                    Some(Kind::Integer | Kind::Number)
                ) =>
            {
                args.push(format!("$.\"{field}\"").into());
                format!("{op}(json_extract(doc,?{}))", args.len())
            }
            _ => return Err(Error::Invalid("invalid aggregate")),
        };
        Ok(self.db.query_row(
            &format!("SELECT json_quote({expression}) FROM {from}"),
            params_from_iter(args),
            |r| r.get(0),
        )?)
    }
    pub fn apply(&self, tx: &Connection) -> Result<()> {
        let mut stmt = self
            .db
            .prepare("SELECT collection,id,doc,seq FROM changes ORDER BY seq")?;
        let mut list = stmt.query([])?;
        let mut high = None;
        while let Some(row) = list.next()? {
            let seq: i64 = row.get(3)?;
            high = Some(seq);
            let name: String = row.get(0)?;
            let key: String = row.get(1)?;
            let doc: Option<String> = row.get(2)?;
            tx.execute(
                "DELETE FROM record_index WHERE instance=? AND collection=? AND id=?",
                params![self.instance, name, key],
            )?;
            if let Some(text) = doc {
                tx.execute(
                    "INSERT INTO record_rows(instance,collection,id,doc,page_seq) VALUES(?,?,?,?,?)
                    ON CONFLICT(instance,collection,id) DO UPDATE SET doc=excluded.doc",
                    params![self.instance, name, key, text, seq],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM record_rows WHERE instance=? AND collection=? AND id=?",
                    params![self.instance, name, key],
                )?;
            }
        }
        if let Some(high) = high {
            tx.execute(
                "INSERT INTO record_clocks(instance,high) VALUES(?,?)
                 ON CONFLICT(instance) DO UPDATE SET high=MAX(high,excluded.high)",
                params![self.instance, high],
            )?;
        }
        let mut stmt = self
            .db
            .prepare("SELECT collection,field,value,id FROM entries")?;
        let mut indexes = stmt.query([])?;
        while let Some(row) = indexes.next()? {
            tx.execute(
                "INSERT INTO record_index(instance,collection,field,value,id) VALUES(?,?,?,?,?)",
                params![
                    self.instance,
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?
                ],
            )?;
        }
        Ok(())
    }
}

#[test]
fn progress_interrupt_is_confined_to_the_active_session() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("deadline.sqlite3")).unwrap();
    let session = Session::new(&db, "one").unwrap();
    let other = Session::new(&db, "two").unwrap();
    let sum = |db: &Connection| {
        db.query_row(
            "WITH RECURSIVE numbers(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<1000
            ) SELECT sum(n) FROM numbers",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    *session.deadline.lock().unwrap() = Some(Instant::now());
    assert_eq!(
        sum(&session.db).unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::OperationInterrupted)
    );
    assert_eq!(sum(&other.db).unwrap(), 500500);
    session.finish().unwrap();
    assert_eq!(sum(&session.db).unwrap(), 500500);
}

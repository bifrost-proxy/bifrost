use super::*;
use rusqlite::{params_from_iter, types::Value as Sql, OpenFlags};
use std::time::{Duration, Instant};
pub(super) fn snapshot(db: &Connection, deadline: Deadline) -> Result<Store> {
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

    let timer = Arc::clone(&deadline);
    db.progress_handler(
        1000,
        Some(move || {
            timer
                .lock()
                .map_or(true, |end| end.is_some_and(|t| Instant::now() >= t))
        }),
    )?;

    Ok(Store(Box::new(Sqlite { db })))
}
impl Sqlite {
    fn visible(&self, filter: Filter<'_>) -> Result<(String, Vec<Sql>)> {
        let Filter {
            instance,
            collection,
            scope,
            conditions,
        } = filter;
        let mut args = vec![
            Sql::from(instance.to_owned()),
            Sql::from(collection.to_owned()),
        ];
        let mut main = String::from(
            "SELECT seq,id,doc FROM record_rows r WHERE instance=?1 AND collection=?2
            AND NOT EXISTS(SELECT 1 FROM changes c WHERE c.collection=?2 AND c.id=r.id)",
        );
        let mut temp =
            String::from("SELECT seq,id,doc FROM changes WHERE collection=?2 AND doc IS NOT NULL");

        match scope {
            RowFilter::None => {}
            RowFilter::OwnOnly {
                owner_field,
                member,
            } => {
                args.push(format!(r#"$."{owner_field}""#).into());
                args.push(member.to_owned().into());
                let predicate = " AND json_extract(doc,?3)=?4";
                main.push_str(predicate);
                temp.push_str(predicate);
            }
            RowFilter::OwnOrScope {
                owner_field,
                member,
                scope_field,
                scope_value,
            } => {
                args.push(format!(r#"$."{owner_field}""#).into());
                args.push(member.to_owned().into());
                args.push(format!(r#"$."{scope_field}""#).into());
                args.push(scope_value.to_owned().into());
                let predicate = " AND (json_extract(doc,?3)=?4 OR json_extract(doc,?5)=?6)";
                main.push_str(predicate);
                temp.push_str(predicate);
            }
        }
        for (field, val) in conditions {
            let a = args.len() + 1;
            let b = a + 1;
            args.push(field.clone().into());
            args.push(encode(val)?.into());
            main.push_str(&format!(" AND id IN (SELECT id FROM record_index WHERE instance=?1 AND collection=?2 AND field=?{a} AND value=?{b})"));
            temp.push_str(&format!(" AND id IN (SELECT id FROM entries WHERE collection=?2 AND field=?{a} AND value=?{b})"));
        }
        Ok((format!("({main} UNION ALL {temp})"), args))
    }
}
impl Ledger for Sqlite {
    fn get(&self, instance: &str, name: &str, key: &str) -> Result<Option<(i64, String)>> {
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
                "SELECT seq,doc FROM record_rows WHERE instance=? AND collection=? AND id=?",
                params![instance, name, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    fn stage(
        &self,
        instance: &str,
        name: &str,
        key: &str,
        doc: Option<&str>,
        sequence: Option<i64>,
        indexes: &[(String, String)],
    ) -> Result<()> {
        self.db.execute(
            "DELETE FROM entries WHERE collection=? AND id=?",
            params![name, key],
        )?;
        for (field, value) in indexes {
            self.db.execute(
                "INSERT INTO entries VALUES(?,?,?,?)",
                params![name, field, value, key],
            )?;
        }
        // Reserve instance-local cursors before JS sees them. A removed
        // staged insert must not cause a cursor to be reused.
        // Replacing a tombstone must keep the position that the final upsert
        // will retain, even if remove and insert occur in different batches.
        self.db.execute(
            "INSERT INTO changes VALUES(?,?,?,COALESCE(?,
                MAX(COALESCE((SELECT high FROM record_clocks WHERE instance=?5),0),
                    (SELECT COALESCE(MAX(seq),0) FROM changes))+1))
             ON CONFLICT(collection,id) DO UPDATE SET doc=excluded.doc",
            params![name, key, doc, sequence, instance],
        )?;
        Ok(())
    }

    fn page(&self, filter: Filter<'_>, window: Window) -> Result<Vec<(i64, String, String)>> {
        let Window {
            after,
            limit,
            descending,
            protected,
        } = window;
        let (from, mut args) = self.visible(filter)?;
        // A global SQLite sequence leaks the number of unrelated records. For
        // protected collections the cursor counts only visible, matching rows.
        let order = if descending { "DESC" } else { "ASC" };
        let clause = if protected {
            args.push(i64::from(limit + 1).into());
            args.push(after.into());
            format!("ORDER BY seq {order} LIMIT ? OFFSET ?")
        } else {
            args.push(after.into());
            args.push(i64::from(limit + 1).into());
            let cmp = if descending { "<" } else { ">" };
            format!("WHERE seq{cmp}? ORDER BY seq {order} LIMIT ?")
        };
        let mut stmt = self
            .db
            .prepare(&format!("SELECT seq,id,doc FROM {from} {clause}"))?;

        let rows = stmt
            .query_map(params_from_iter(args), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
    fn aggregate(&self, filter: Filter<'_>, operation: Aggregate<'_>) -> Result<String> {
        let (from, mut args) = self.visible(filter)?;
        let aggregate = match operation {
            Aggregate::Count => None,
            Aggregate::Sum(f) => Some(("sum", f)),
            Aggregate::Avg(f) => Some(("avg", f)),
            Aggregate::Max(f) => Some(("max", f)),
            Aggregate::Min(f) => Some(("min", f)),
        };
        let expression = if let Some((op, field)) = aggregate {
            args.push(format!(r#"$."{field}""#).into());
            format!("{op}(json_extract(doc,?{}))", args.len())
        } else {
            "count(*)".to_owned()
        };
        Ok(self.db.query_row(
            &format!("SELECT json_quote({expression}) FROM {from}"),
            params_from_iter(args),
            |r| r.get(0),
        )?)
    }
    fn changes(&self) -> Result<ChangeSet> {
        let documents = self
            .db
            .prepare("SELECT collection,id,doc,seq FROM changes ORDER BY seq")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let indexes = self
            .db
            .prepare("SELECT collection,field,value,id FROM entries")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ChangeSet { documents, indexes })
    }
    fn apply(&self, instance: &str, changes: ChangeSet) -> Result<()> {
        let tx = &self.db;
        let mut high = None;
        for (name, key, doc, seq) in changes.documents {
            high = Some(seq);
            tx.execute(
                "DELETE FROM record_index WHERE instance=? AND collection=? AND id=?",
                params![instance, name, key],
            )?;
            if let Some(text) = doc {
                tx.execute(
                    "INSERT INTO record_rows(instance,collection,id,doc,seq) VALUES(?,?,?,?,?)
                    ON CONFLICT(instance,collection,id) DO UPDATE SET doc=excluded.doc",
                    params![instance, name, key, text, seq],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM record_rows WHERE instance=? AND collection=? AND id=?",
                    params![instance, name, key],
                )?;
            }
        }
        if let Some(high) = high {
            tx.execute(
                "INSERT INTO record_clocks(instance,high) VALUES(?,?)
                 ON CONFLICT(instance) DO UPDATE SET high=MAX(high,excluded.high)",
                params![instance, high],
            )?;
        }

        for (collection, field, value, id) in changes.indexes {
            tx.execute(
                "INSERT INTO record_index(instance,collection,field,value,id) VALUES(?,?,?,?,?)",
                params![instance, collection, field, value, id],
            )?;
        }
        Ok(())
    }
}

#[test]
fn progress_interrupt_is_confined_to_the_active_session() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path()).unwrap();
    let timer = Arc::new(Mutex::new(None));
    let session = db.snapshot(Arc::clone(&timer)).unwrap();
    let other = db.snapshot(Arc::new(Mutex::new(None))).unwrap();
    let sum = |db: &Store| {
        db.fixture().query_row(
            "WITH RECURSIVE numbers(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<1000
            ) SELECT sum(n) FROM numbers",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    *timer.lock().unwrap() = Some(Instant::now());
    assert_eq!(
        sum(&session).unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::OperationInterrupted)
    );
    assert_eq!(sum(&other).unwrap(), 500500);
    *timer.lock().unwrap() = None;
    assert_eq!(sum(&session).unwrap(), 500500);
}

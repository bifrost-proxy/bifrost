//! All SQL and connection-local semantics live on this side of the adapter.
use super::*;
use rusqlite::{params, Connection, OptionalExtension};
mod accounts;
mod approvals;
mod catalog;
mod core;
mod jobs;
mod ledger;
mod proposals;
mod schema;
use accounts::GRANTS;
pub(super) struct Local<'a>(pub &'a Path);
struct Sqlite {
    db: Connection,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Failure::Unavailable.into()
    }
}
impl Factory for Local<'_> {
    type Session = Store;
    fn exists(&self) -> bool {
        self.0.join("plugins.sqlite3").is_file()
    }
    fn connect(&self) -> std::result::Result<Store, Failure> {
        let mut db =
            Connection::open(self.0.join("plugins.sqlite3")).map_err(|_| Failure::Unavailable)?;
        db.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| Failure::Unavailable)?;
        schema::ensure_schema(&mut db).map_err(|error| match error {
            Error::Store(cause) => cause,
            _ => Failure::Unavailable,
        })?;
        Ok(Store(Box::new(Sqlite { db })))
    }
}
impl Backend for Sqlite {
    fn accounts(&self) -> Result<&dyn Accounts> {
        Ok(self)
    }
    fn catalog(&self) -> Result<&dyn Catalog> {
        Ok(self)
    }
    fn approvals(&self) -> Result<&dyn Approvals> {
        Ok(self)
    }
    fn proposals(&self) -> Result<&dyn Proposals> {
        Ok(self)
    }
    fn jobs(&self) -> Result<&dyn Jobs> {
        Ok(self)
    }
    fn ledger(&self) -> Result<&dyn Ledger> {
        Ok(self)
    }
    fn snapshot(&self, deadline: Deadline) -> Result<Store> {
        ledger::snapshot(&self.db, deadline)
    }
    fn begin(&self, write: bool) -> Result<()> {
        self.db.execute_batch(if write {
            "BEGIN IMMEDIATE"
        } else {
            "BEGIN DEFERRED"
        })?;
        Ok(())
    }
    fn commit(&self) -> Result<()> {
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }
    fn rollback(&self) -> Result<()> {
        self.db.execute_batch("ROLLBACK")?;
        Ok(())
    }
}
#[cfg(test)]
impl Store {
    pub(in crate::plugins) fn queue_is_empty(&self) -> bool {
        !self
            .fixture()
            .prepare("SELECT id FROM async_jobs")
            .unwrap()
            .exists([])
            .unwrap()
    }
    pub(in crate::plugins) fn fixture_mut(&mut self) -> &mut Connection {
        &mut (self.0.as_mut() as &mut dyn Any)
            .downcast_mut::<Sqlite>()
            .expect("local fixture")
            .db
    }
    pub(in crate::plugins) fn fixture(&self) -> &Connection {
        &(self.0.as_ref() as &dyn Any)
            .downcast_ref::<Sqlite>()
            .expect("local fixture")
            .db
    }
}

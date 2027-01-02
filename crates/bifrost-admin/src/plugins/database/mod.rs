//! A Store is one unit-of-work session, never a global connection. A second
//! session for script execution must come from the same backend and ledger.
use super::*;
use crate::database::Factory;
pub(super) use crate::database::Failure;
use std::{
    any::Any,
    ops::Deref,
    sync::{Arc, Mutex},
    time::Instant,
};
mod contracts;
pub(super) use contracts::*;
mod registry;
mod sqlite;
use registry::factory;

pub(super) fn open(dir: &Path) -> Result<Store> {
    connect(factory(dir)?.as_ref())
}
fn connect(source: &dyn Factory<Session = Store>) -> Result<Store> {
    Ok(source.connect()?)
}
pub(super) fn present(dir: &Path) -> Result<bool> {
    Ok(factory(dir)?.exists())
}

pub(super) type Deadline = Arc<Mutex<Option<Instant>>>;
pub(super) struct Store(Box<dyn Backend>);
impl Deref for Store {
    type Target = dyn Backend;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}
pub(super) trait Backend: Core + Any + Send {
    fn accounts(&self) -> Result<&dyn Accounts>;
    fn jobs(&self) -> Result<&dyn Jobs>;
    fn catalog(&self) -> Result<&dyn Catalog>;
    fn approvals(&self) -> Result<&dyn Approvals>;
    fn proposals(&self) -> Result<&dyn Proposals>;
    fn ledger(&self) -> Result<&dyn Ledger>;
    fn snapshot(&self, deadline: Deadline) -> Result<Store>;
    fn begin(&self, write: bool) -> Result<()>;
    fn commit(&self) -> Result<()>;
    fn rollback(&self) -> Result<()>;
}
impl Store {
    pub(super) fn read(&self) -> Result<UnitOfWork<'_>> {
        self.begin(false)?;
        Ok(UnitOfWork(Some(self)))
    }
    pub(super) fn write(&mut self) -> Result<UnitOfWork<'_>> {
        self.begin(true)?;
        Ok(UnitOfWork(Some(self)))
    }
}
pub(super) struct UnitOfWork<'a>(Option<&'a Store>);
impl Deref for UnitOfWork<'_> {
    type Target = Store;
    fn deref(&self) -> &Store {
        self.0.expect("active transaction")
    }
}
impl UnitOfWork<'_> {
    pub(super) fn commit(mut self) -> Result<()> {
        self.deref().commit()?;
        self.0.take();
        Ok(())
    }
    pub(super) fn rollback(mut self) -> Result<()> {
        self.deref().rollback()?;
        self.0.take();
        Ok(())
    }
}
impl Drop for UnitOfWork<'_> {
    fn drop(&mut self) {
        if let Some(store) = self.0.take() {
            let _ = store.rollback();
        }
    }
}

pub(super) enum RowFilter<'a> {
    None,
    OwnOnly {
        owner_field: &'a str,
        member: &'a str,
    },
    OwnOrScope {
        owner_field: &'a str,
        member: &'a str,
        scope_field: &'a str,
        scope_value: &'a str,
    },
}

pub(super) struct Filter<'a> {
    pub instance: &'a str,
    pub collection: &'a str,
    pub scope: RowFilter<'a>,
    pub conditions: &'a std::collections::BTreeMap<String, Value>,
}
pub(super) struct Window {
    pub after: i64,
    pub limit: u32,
    pub descending: bool,
    pub protected: bool,
}
pub(super) enum Aggregate<'a> {
    Count,
    Sum(&'a str),
    Avg(&'a str),
    Min(&'a str),
    Max(&'a str),
}
pub(super) struct ChangeSet {
    pub documents: Vec<(String, String, Option<String>, i64)>,
    pub indexes: Vec<(String, String, String, String)>,
}
pub(super) trait Ledger {
    fn get(&self, instance: &str, collection: &str, id: &str) -> Result<Option<(i64, String)>>;
    fn stage(
        &self,
        instance: &str,
        collection: &str,
        id: &str,
        doc: Option<&str>,
        sequence: Option<i64>,
        indexes: &[(String, String)],
    ) -> Result<()>;
    fn page(&self, filter: Filter<'_>, window: Window) -> Result<Vec<(i64, String, String)>>;
    fn aggregate(&self, filter: Filter<'_>, operation: Aggregate<'_>) -> Result<String>;
    fn changes(&self) -> Result<ChangeSet>;
    fn apply(&self, instance: &str, changes: ChangeSet) -> Result<()>;
}

#[cfg(test)]
mod tests;

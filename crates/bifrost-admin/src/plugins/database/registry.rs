//! Only host registration knows which adapter to instantiate.
use super::*;
pub(super) fn factory(dir: &Path) -> Result<Box<dyn Factory<Session = Store> + '_>> {
    match crate::database::configured_driver(dir)?.as_deref() {
        None | Some("sqlite") => Ok(Box::new(sqlite::Local(dir))),
        _ => Err(Failure::Unsupported.into()),
    }
}

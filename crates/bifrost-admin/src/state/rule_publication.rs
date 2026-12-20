//! The file save and the proxy's rule snapshot have different lifetimes.
//! Take waiters *before* reading files. A save racing that read belongs to
//! the next batch, even if a previous publication is just about to finish.
use super::AdminState;
use tokio::sync::oneshot;

pub(super) type Waiters = std::sync::OnceLock<parking_lot::Mutex<Vec<oneshot::Sender<()>>>>;

impl AdminState {
    /// Opt in only for listeners that run a dynamic rules watcher.
    pub fn register_rule_publisher(&self) {
        self.rule_waiters.get_or_init(Default::default);
    }

    pub(crate) fn await_rule_publication(&self) -> Option<oneshot::Receiver<()>> {
        let mut pending = self.rule_waiters.get()?.lock();
        pending.retain(|tx| !tx.is_closed());
        let (tx, rx) = oneshot::channel();
        pending.push(tx);
        Some(rx)
    }

    /// Call the returned completion only after the resolver has been replaced.
    pub fn begin_rule_publication(&self) -> impl FnOnce() + Send + 'static {
        let batch = self
            .rule_waiters
            .get()
            .map(|pending| std::mem::take(&mut *pending.lock()));
        move || {
            for tx in batch.into_iter().flatten() {
                let _ = tx.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn saves_during_reload_wait_for_the_next_snapshot() {
        let state = AdminState::new(0);
        assert!(state.await_rule_publication().is_none());
        state.register_rule_publisher();
        drop(state.await_rule_publication());
        let first = state.await_rule_publication().unwrap();
        let together = state.await_rule_publication().unwrap();
        let complete = state.begin_rule_publication();
        let mut later = state.await_rule_publication().unwrap();
        complete();
        first.await.unwrap();
        together.await.unwrap();
        assert_eq!(later.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        state.begin_rule_publication()();
        later.await.unwrap();
    }
}

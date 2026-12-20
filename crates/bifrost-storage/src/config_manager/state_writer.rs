//! Keep one live state and serialize snapshots of state.json across all writers.
use super::{Arc, Result, StateManager};
use std::sync::Mutex;
use tokio::sync::Mutex as AsyncMutex;

struct Live {
    state: StateManager,
    queued: bool,
    retry: bool,
}

pub(super) struct StateWriter {
    live: Mutex<Live>,
    disk: AsyncMutex<()>,
}

impl StateWriter {
    pub(super) fn new(state: StateManager) -> Self {
        Self {
            live: Mutex::new(Live {
                state,
                queued: false,
                retry: false,
            }),
            disk: AsyncMutex::new(()),
        }
    }

    pub(super) fn read<T>(&self, f: impl FnOnce(&StateManager) -> T) -> T {
        f(&self.live.lock().unwrap().state)
    }

    // Explicit settings changes still wait for persistence. Acquire the disk
    // lock before taking a snapshot so older snapshots cannot undo removals.
    pub(super) async fn update(&self, change: impl FnOnce(&mut StateManager)) -> Result<()> {
        let _disk = self.disk.lock().await;
        let snapshot = {
            let mut live = self.live.lock().unwrap();
            change(&mut live.state);
            live.state.clone()
        };
        snapshot.save()
    }

    /// Returns whether the visible second changed, independently of disk retries.
    pub(super) async fn record(self: &Arc<Self>, user: &str, timestamp: u64) -> Result<bool> {
        let changed = {
            let mut live = self.live.lock().unwrap();
            let changed = live
                .state
                .userpass_last_connected_at()
                .get(user)
                .is_none_or(|&last| timestamp > last);
            if changed {
                live.state.set_userpass_last_connected_at(user, timestamp);
            }
            if live.queued || (!changed && !live.retry) {
                return Ok(changed);
            }
            live.queued = true;
            changed
        };

        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let writer = self.clone();
            runtime.spawn_blocking(move || {
                let _disk = writer.disk.blocking_lock();
                if let Err(error) = writer.flush() {
                    tracing::warn!(%error, "Could not save proxy connection timestamps");
                }
            });
        } else {
            // ConfigManager also supports standalone CLI callers using block_on.
            let _disk = self.disk.lock().await;
            self.flush()?;
        }
        Ok(changed)
    }

    // Caller owns the disk lock. At most one follow-up write can be queued
    // while this snapshot is being serialized. Never hold live across I/O.
    fn flush(&self) -> Result<()> {
        let snapshot = {
            let mut live = self.live.lock().unwrap();
            live.queued = false;
            live.retry = false;
            live.state.clone()
        };
        let result = snapshot.save();
        if result.is_err() {
            self.live.lock().unwrap().retry = true;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn setup() -> (tempfile::TempDir, Arc<StateWriter>) {
        let dir = tempfile::tempdir().unwrap();
        let state = StateManager::with_file(dir.path().join("state.json")).unwrap();
        (dir, Arc::new(StateWriter::new(state)))
    }

    async fn drain(writer: &StateWriter) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let disk = writer.disk.lock().await;
                if !writer.live.lock().unwrap().queued {
                    return;
                }
                drop(disk);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn blocked_disk_does_not_block_updates_or_resurrect_removed_users() {
        let (dir, writer) = setup();
        let path = dir.path().join("state.json");
        let disk = writer.disk.lock().await;
        tokio::time::timeout(Duration::from_secs(2), async {
            assert!(writer.record("alice", 1).await.unwrap());
            assert!(!writer.record("alice", 1).await.unwrap());
            assert!(writer.record("alice", 2).await.unwrap());
            assert!(writer.record("bob", 3).await.unwrap());
            assert_eq!(writer.read(|s| s.userpass_last_connected_at()["alice"]), 2);
            assert!(writer.live.lock().unwrap().queued);
            assert!(!path.exists());
        })
        .await
        .unwrap();
        drop(disk);
        writer
            .update(|s| s.remove_userpass_last_connected_at("alice"))
            .await
            .unwrap();
        writer.update(|s| s.enable_group("enabled")).await.unwrap();
        drain(&writer).await;
        let state = StateManager::with_file(path).unwrap();
        assert!(state.is_group_enabled("enabled"));
        assert_eq!(
            state.userpass_last_connected_at(),
            &[("bob".into(), 3)].into()
        );
    }

    #[tokio::test]
    async fn same_second_retries_a_failed_background_write_without_renotifying() {
        let (dir, writer) = setup();
        let path = dir.path().join("state.json");
        std::fs::create_dir(&path).unwrap();
        assert!(writer.record("alice", 37).await.unwrap());
        drain(&writer).await;
        assert!(writer.live.lock().unwrap().retry);
        assert_eq!(writer.read(|s| s.userpass_last_connected_at()["alice"]), 37);
        std::fs::remove_dir(&path).unwrap();
        assert!(!writer.record("alice", 37).await.unwrap());
        drain(&writer).await;
        assert!(!writer.live.lock().unwrap().retry);
        assert_eq!(
            StateManager::with_file(path)
                .unwrap()
                .userpass_last_connected_at()["alice"],
            37
        );
    }

    #[test]
    fn standalone_executor_saves_before_return_and_skips_duplicate_writes() {
        let (dir, writer) = setup();
        let path = dir.path().join("state.json");
        futures::executor::block_on(async {
            assert!(writer.record("alice", 42).await.unwrap());
            assert_eq!(
                StateManager::with_file(path.clone())
                    .unwrap()
                    .userpass_last_connected_at()["alice"],
                42
            );
            std::fs::remove_file(&path).unwrap();
            assert!(!writer.record("alice", 42).await.unwrap());
            assert!(!path.exists());
        });
    }
}

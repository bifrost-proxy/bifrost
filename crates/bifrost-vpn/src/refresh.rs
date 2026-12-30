//! Session-scoped, single writer. Never hold the state lock across I/O.
use super::*;
use std::sync::Mutex;
use tokio::sync::Notify;

#[derive(Serialize)]
struct State {
    generation: u64,
    applied: u64,
    loading: bool,
    pending: bool,
    failed: bool,
    reason: &'static str,
    last_success: u64,
}
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub struct Updates {
    state: Mutex<State>,
    wake: Notify,
}
impl Default for Updates {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                generation: 0,
                applied: 0,
                loading: false,
                pending: false,
                failed: false,
                reason: "startup",
                last_success: 0,
            }),
            wake: Notify::new(),
        }
    }
}
impl Updates {
    pub fn initialized(&self) {
        let mut s = self.state.lock().unwrap();
        s.applied = 1;
        s.last_success = now();
    }
    pub fn status(&self) -> serde_json::Value {
        serde_json::json!(&*self.state.lock().unwrap())
    }
    pub fn request(&self, reason: &'static str) {
        let mut s = self.state.lock().unwrap();
        if reason == "manual" && (s.pending || s.loading) {
            return;
        }
        s.generation += 1;
        s.pending = true;
        s.reason = reason;
        self.wake.notify_one();
    }
    pub async fn next(&self) -> u64 {
        loop {
            {
                let mut s = self.state.lock().unwrap();
                if s.pending {
                    s.pending = false;
                    s.loading = true;
                    return s.generation;
                }
            }
            if tokio::time::timeout(Duration::from_secs(900), self.wake.notified())
                .await
                .is_err()
            {
                self.request("timer")
            }
        }
    }
    pub fn finish<T>(&self, ticket: u64, result: io::Result<T>, publish: impl FnOnce(T)) {
        let mut s = self.state.lock().unwrap();
        s.loading = false;
        if s.generation != ticket {
            return;
        }
        match result {
            Ok(next) => {
                publish(next);
                s.applied += 1;
                s.failed = false;
                s.last_success = now()
            }
            Err(_) => {
                s.failed = true;
                eprintln!("VPN policy update failed. Retaining the last complete snapshot.")
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn manual_refresh_restarts_the_automatic_interval() {
        let updates = Updates::default();
        updates.initialized();
        let before = tokio::time::Instant::now();
        let submit = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            updates.request("manual");
        };
        let (_, ticket) = tokio::join!(submit, updates.next());
        assert_eq!(updates.status()["reason"], "manual");
        assert!(before.elapsed() < Duration::from_secs(900));
        updates.finish(ticket, Ok(()), |_| {});
        let after = tokio::time::Instant::now();
        let next = updates.next().await;
        assert_eq!(next, ticket + 1);
        assert_eq!(updates.status()["reason"], "timer");
        assert!((900..902).contains(&after.elapsed().as_secs()));
    }

    #[tokio::test]
    async fn superseded_downloads_never_publish() {
        let q = Updates::default();
        q.initialized();
        q.request("manual");
        let first = q.next().await;
        q.request("manual");
        assert_eq!(q.status()["generation"], first);
        q.request("disable");
        q.request("enable");
        q.finish(first, Ok(2), |_| panic!());
        let second = q.next().await;
        assert_eq!(second, first + 2);
        q.finish(
            second,
            Err::<(), _>(io::ErrorKind::TimedOut.into()),
            |_| panic!(),
        );
        assert_eq!(q.status()["failed"], true);
        assert_eq!(q.status()["applied"], 1);
        q.request("manual");
        q.finish(q.next().await, Ok(4), |n| assert_eq!(n, 4));
        assert_eq!(q.status()["applied"], 2);
        assert_eq!(q.status()["failed"], false);
    }
}

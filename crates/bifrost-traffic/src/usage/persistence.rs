//! Only aggregate keys and counters cross this boundary. In particular neither
//! the request ledger nor the speed window is part of the on-disk format.
use super::{Counter, Group, State, Totals, Usage, KEYS};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

const FILE: &str = "usage-v1.json";
const INTERVAL: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    requests: u64,
    flows: u64,
    upload_bytes: u64,
    download_bytes: u64,
}

impl From<Totals> for Counts {
    fn from(t: Totals) -> Self {
        Self {
            requests: t.requests,
            flows: t.flows,
            upload_bytes: t.upload_bytes,
            download_bytes: t.download_bytes,
        }
    }
}

impl Counts {
    fn restore(self, counter: &Counter) {
        counter.lock().totals = Totals {
            requests: self.requests,
            flows: self.flows,
            upload_bytes: self.upload_bytes,
            download_bytes: self.download_bytes,
            ..Totals::default()
        };
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Breakdown {
    keys: std::collections::HashMap<String, Counts>,
    unknown: Counts,
    overflow: Counts,
}

impl Breakdown {
    fn capture(group: &Group) -> Self {
        Self {
            keys: group
                .keys
                .iter()
                .map(|(k, c)| (k.clone(), c.lock().totals.into()))
                .collect(),
            unknown: group.unknown.lock().totals.into(),
            overflow: group.overflow.lock().totals.into(),
        }
    }

    fn restore(self, group: &mut Group) -> io::Result<()> {
        if self.keys.len() > KEYS || self.keys.keys().any(|k| k.is_empty() || k.len() > 512) {
            return Err(io::Error::other("invalid usage dimension"));
        }
        for (key, value) in self.keys {
            value.restore(&group.get(Some(&key)));
        }
        self.unknown.restore(&group.unknown);
        self.overflow.restore(&group.overflow);
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint {
    total: Counts,
    accounts: Breakdown,
    devices: Breakdown,
    hosts: Breakdown,
    client_ips: Breakdown,
}

pub(super) struct Store {
    path: PathBuf,
    _lock: File,
    saved: Counts,
}

impl Store {
    fn open(dir: &Path) -> io::Result<(Self, State)> {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("usage.lock"))?;
        lock.try_lock_exclusive()?;
        let path = dir.join(FILE);
        let saved: Checkpoint = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Checkpoint::default(),
            Err(e) => return Err(e),
        };
        let mut state = State::default();
        saved.total.restore(&state.total);
        saved.accounts.restore(&mut state.accounts)?;
        saved.devices.restore(&mut state.devices)?;
        saved.hosts.restore(&mut state.hosts)?;
        saved.client_ips.restore(&mut state.ips)?;
        Ok((
            Self {
                path,
                _lock: lock,
                saved: saved.total,
            },
            state,
        ))
    }

    fn write(&mut self, data: Checkpoint) -> io::Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        {
            let mut writer = BufWriter::new(tmp.as_file_mut());
            serde_json::to_writer(&mut writer, &data)?;
            writer.flush()?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path).map_err(|e| e.error)?;
        self.saved = data.total;
        Ok(())
    }

    pub(super) fn reset(&mut self) -> io::Result<()> {
        self.write(Checkpoint::default())
    }
}

impl Usage {
    fn checkpoint(&self) -> io::Result<()> {
        // Serialize writers (including clear-all), never hold forwarding locks during I/O.
        let mut slot = self.store.lock();
        let Some(store) = slot.as_mut() else {
            return Ok(());
        };
        let data = {
            let s = self.state.lock();
            let total = s.total.lock();
            let counts = Counts::from(total.totals);
            if store.saved == counts {
                return Ok(());
            }
            Checkpoint {
                total: counts,
                accounts: Breakdown::capture(&s.accounts),
                devices: Breakdown::capture(&s.devices),
                hosts: Breakdown::capture(&s.hosts),
                client_ips: Breakdown::capture(&s.ips),
            }
        };
        store.write(data)
    }

    /// The caller owns this guard for the listener lifetime, including daemon
    /// cancellation. Do not depend on the last cloned AdminState being dropped.
    #[must_use]
    pub fn start_persistence(self: &Arc<Self>, dir: &Path) -> Option<UsageWriter> {
        self.start_writer(dir, INTERVAL)
            .map_err(|error| {
                tracing::error!(%error, "Cannot restore usage statistics, using memory only");
            })
            .ok()
    }

    fn start_writer(self: &Arc<Self>, dir: &Path, interval: Duration) -> io::Result<UsageWriter> {
        let (store, state) = Store::open(dir)?;
        let (stop, rx) = mpsc::channel();
        let usage = self.clone();
        let mut slot = self.store.lock();
        let worker = thread::Builder::new()
            .name("usage-checkpoint".into())
            .spawn(move || loop {
                let stopping = !matches!(
                    rx.recv_timeout(interval),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
                if let Err(error) = usage.checkpoint() {
                    tracing::error!(%error, "Failed to persist usage statistics");
                }
                if stopping {
                    usage.store.lock().take();
                    break;
                }
            })?;
        *self.state.lock() = state;
        *slot = Some(store);
        Ok(UsageWriter {
            stop,
            worker: Some(worker),
        })
    }
}

pub struct UsageWriter {
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for UsageWriter {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if self.worker.take().unwrap().join().is_err() {
            tracing::error!("Usage writer panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{metrics::MetricsCollector, usage::Identity};

    fn identity() -> Identity<'static> {
        Identity {
            account: Some("test/user"),
            device: Some("test-phone"),
            client_ip: "192.0.2.1",
            host: "example.org",
        }
    }

    #[test]
    fn restart_restores_only_aggregates_and_clear_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let usage = Arc::new(Usage::default());
        let writer = usage.start_persistence(dir.path()).unwrap();
        let metrics = MetricsCollector::default().with_usage(usage.clone());
        metrics.add_bytes_sent(120);
        assert_eq!(metrics.get_current().bytes_sent, 0);
        usage.register("private-id", identity());
        usage.progress("private-id", 12, 24);
        let long = "x".repeat(513);
        usage
            .flow(Identity {
                device: None,
                host: &long,
                ..identity()
            })
            .add(6, 90);
        let sample = metrics.take_snapshot();
        assert_eq!(
            (
                sample.total_requests,
                sample.total_flows,
                sample.total_traffic_bytes
            ),
            (1, 1, 132)
        );
        assert_eq!(
            (sample.bytes_sent_rate, sample.bytes_received_rate),
            (6., 38.)
        );
        assert_eq!(metrics.get_history(None)[0].bytes_received, 114);
        drop(writer);
        let json = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(!json.contains("private-id") && !json.contains("bps"));
        let writer = usage.start_persistence(dir.path()).unwrap();
        usage.progress("private-id", 1000, 2000);
        let snap = usage.snapshot();
        assert_eq!(snap.total.upload_bytes, 18);
        assert_eq!(snap.total.download_bytes, 114);
        assert_eq!(snap.total.download_bps, 0);
        assert_eq!(snap.devices.len(), 2);
        assert!(snap.hosts[0].overflow);
        assert_eq!(snap.client_ips[0].totals, snap.total);
        assert_eq!(metrics.get_current().bytes_sent, 18);
        usage.checkpoint().unwrap();
        let live = usage.flow(identity());
        usage.clear().unwrap();
        assert_eq!(metrics.get_current().total_traffic_bytes, 0);
        // Lock errors have platform-specific OS codes.
        assert!(Store::open(dir.path()).is_err());
        live.add(4, 8);
        drop(writer);
        let writer = usage.start_persistence(dir.path()).unwrap();
        assert_eq!(
            usage.totals(),
            Totals {
                upload_bytes: 4,
                download_bytes: 8,
                ..Default::default()
            }
        );
        usage.clear().unwrap();
        drop(writer);
        let _writer = usage.start_persistence(dir.path()).unwrap();
        assert_eq!(usage.totals(), Totals::default());
    }

    #[test]
    fn concurrent_transfers_match_each_saved_dimension() {
        let dir = tempfile::tempdir().unwrap();
        let usage = Arc::new(Usage::default());
        let _writer = usage.start_persistence(dir.path()).unwrap();
        thread::scope(|scope| {
            for _ in 0..4 {
                let meter = usage.flow(identity());
                scope.spawn(move || {
                    for _ in 0..5000 {
                        meter.add(1, 2);
                    }
                });
            }
            for _ in 0..10 {
                usage.checkpoint().unwrap();
                let data: Checkpoint =
                    serde_json::from_slice(&std::fs::read(dir.path().join(FILE)).unwrap()).unwrap();
                for group in [data.accounts, data.devices, data.hosts, data.client_ips] {
                    assert_eq!(group.keys.len(), 1);
                    assert!(group.keys.values().next().unwrap() == &data.total);
                }
            }
        });
        assert_eq!(usage.totals().download_bytes, 40000);
    }

    #[test]
    fn periodic_save_retries_and_bad_data_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let usage = Arc::new(Usage::default());
        let writer = usage
            .start_writer(dir.path(), Duration::from_millis(10))
            .unwrap();
        std::fs::create_dir(&path).unwrap();
        usage.flow(identity()).add(8, 16);
        assert!(usage.checkpoint().is_err());
        assert!(usage.clear().is_err());
        assert_eq!(usage.totals().upload_bytes, 8);
        std::fs::remove_dir(&path).unwrap();
        for _ in 0..200 {
            if path.is_file() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(path.is_file());
        drop(writer);
        std::fs::write(&path, b"broken").unwrap();
        assert!(usage.start_persistence(dir.path()).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        let mut bad = Checkpoint::default();
        bad.devices.keys.insert(String::new(), Counts::default());
        std::fs::write(path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(usage.start_persistence(dir.path()).is_none());
    }
}

//! One admission ledger and one lazy sampler for all worker pools of this host.
//! Lock order: ledger -> watch. Never hold either across OS process inspection,
//! pipe I/O or a wait for a child.
use super::{State, Watch};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Weak};
use std::time::Duration;
use sysinfo::{MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const MIB: u64 = 1024 * 1024;
const RESERVE: u64 = 32 * MIB;
const RECYCLE: u64 = 48 * MIB;
const MAX_RSS: u64 = 512 * MIB;
const INTERVAL: Duration = Duration::from_secs(1);
pub(super) const LARGE_FRAME: usize = 4 * MIB as usize;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Pressure {
    #[default]
    Normal,
    Low,
    Critical,
}

impl Pressure {
    // Hysteresis avoids repeated spawn/evict cycles near a threshold.
    fn update(self, available: u64, total: u64) -> Self {
        if total == 0 {
            return Self::Normal;
        }
        let pct = available.saturating_mul(100) / total;
        match pct {
            0..=5 => Self::Critical,
            6..=8 if self == Self::Critical => Self::Critical,
            6..=10 => Self::Low,
            11..=14 if self != Self::Normal => Self::Low,
            _ => Self::Normal,
        }
    }

    fn capacity(self, limit: u64) -> u64 {
        let divisor = match self {
            Self::Normal => 1,
            Self::Low => 2,
            Self::Critical => 4,
        };
        (limit / divisor).max(RESERVE)
    }
}

struct Entry {
    watch: Weak<Mutex<Watch>>,
    pid: Option<Pid>,
    rss: u64,
}

#[derive(Default)]
struct Ledger {
    entries: HashMap<u64, Entry>,
    next: u64,
    pressure: Pressure,
    monitoring: bool,
}

impl Ledger {
    fn charged(&self) -> u64 {
        self.entries.values().map(|e| e.rss.max(RESERVE)).sum()
    }

    // Active requests and pinned sessions can only be interrupted by a hard
    // RSS violation. Soft limits first trim idle workers and restrict admission.
    fn trim(&self, limit: u64, demand: u64) {
        let mut actual: u64 = self.entries.values().map(|e| e.rss).sum();
        let mut charged = self.charged() + demand;
        let capacity = self.pressure.capacity(limit);
        // At low pressure retain at most the smallest idle process.
        let spare = (self.pressure == Pressure::Low)
            .then(|| {
                self.entries
                    .values()
                    .filter(|e| {
                        e.watch
                            .upgrade()
                            .is_some_and(|w| matches!(w.lock().state, State::Idle(_)))
                    })
                    .min_by_key(|e| e.rss)
                    .map(|e| &e.watch)
            })
            .flatten();
        let mut active = Vec::new();
        let mut entries: Vec<_> = self.entries.values().collect();
        entries.sort_unstable_by_key(|e| std::cmp::Reverse(e.rss));
        for e in entries {
            let owner = e.watch.upgrade();
            let mut watch = owner.as_ref().map(|o| o.lock());
            let reason = match watch.as_deref().map(|w| w.state) {
                None | Some(State::Dead(_)) => None,
                _ if e.rss > MAX_RSS => Some("memory limit"),
                Some(State::Idle(_)) if e.rss >= RECYCLE => Some("large worker"),
                Some(State::Idle(_))
                    if charged > capacity
                        || (self.pressure != Pressure::Normal
                            && !spare.is_some_and(|w| w.ptr_eq(&e.watch))) =>
                {
                    Some("memory pressure")
                }
                Some(State::Idle(_)) => {
                    continue;
                }
                _ => {
                    if let Some(w) = watch.as_mut() {
                        w.recycle |= e.rss >= RECYCLE;
                    }
                    active.push(e);
                    continue;
                }
            };
            if let (Some(reason), Some(w)) = (reason, watch.as_mut()) {
                w.state = State::Dead(reason);
            }
            actual -= e.rss;
            charged -= e.rss.max(RESERVE);
        }
        // Only measured RSS, never reservations, can trigger this last resort.
        for e in active {
            if actual <= limit {
                break;
            }
            if let Some(owner) = e.watch.upgrade() {
                owner.lock().state = State::Dead("aggregate memory limit");
            }
            actual -= e.rss;
        }
    }
}

pub(super) struct Budget {
    limit: u64,
    ledger: Mutex<Ledger>,
}

impl Budget {
    pub(super) fn from_env() -> io::Result<Arc<Self>> {
        let mib = match std::env::var("BIFROST_SANDBOX_MEMORY_MB") {
            Ok(s) => s.parse::<u64>().unwrap_or(0),
            Err(std::env::VarError::NotPresent) => 512,
            Err(_) => 0,
        };
        if !(32..=16384).contains(&mib) {
            return Err(io::Error::other(
                "BIFROST_SANDBOX_MEMORY_MB must be 32..16384",
            ));
        }
        Ok(Self::new(mib * MIB))
    }

    fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            ledger: Mutex::default(),
        })
    }

    pub(super) fn reserve(
        self: &Arc<Self>,
        watch: &Arc<Mutex<Watch>>,
        reclaim_idle: bool,
    ) -> io::Result<Reservation> {
        let mut ledger = self.ledger.lock();
        if ledger.charged() + RESERVE > ledger.pressure.capacity(self.limit) {
            if reclaim_idle {
                ledger.trim(self.limit, RESERVE);
            }
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "sandbox memory budget exhausted",
            ));
        }
        if !ledger.monitoring {
            // Do not admit a worker unless its memory monitor can start.
            let sys = System::new().map_err(io::Error::other)?;
            let budget = self.clone();
            std::thread::Builder::new()
                .name("sandbox-memory".into())
                .spawn(move || budget.monitor(sys))?;
            ledger.monitoring = true;
        }
        ledger.next += 1;
        let id = ledger.next;
        ledger.entries.insert(
            id,
            Entry {
                watch: Arc::downgrade(watch),
                pid: None,
                rss: 0,
            },
        );
        Ok(Reservation {
            owner: self.clone(),
            id,
        })
    }

    fn monitor(&self, mut sys: System) {
        loop {
            let pids: Vec<_> = {
                let mut ledger = self.ledger.lock();
                if ledger.entries.is_empty() {
                    ledger.monitoring = false;
                    ledger.pressure = Pressure::Normal;
                    return;
                }
                ledger.entries.values().filter_map(|e| e.pid).collect()
            };
            sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
            let mut total = sys.total_memory();
            // On macOS available_memory includes active pages. Keep the
            // budget based on headroom after used (including compressed) RAM.
            #[cfg(target_os = "macos")]
            let mut free = total.saturating_sub(sys.used_memory());
            #[cfg(not(target_os = "macos"))]
            let mut free = sys.available_memory();
            // sysinfo requires a successful memory refresh for cgroup_limits.
            if let Some(cg) = (total != 0)
                .then(|| sys.cgroup_limits())
                .flatten()
                .filter(|cg| cg.total_memory > 0 && cg.total_memory < total)
            {
                total = cg.total_memory;
                free = free.min(cg.free_memory);
            }
            if !pids.is_empty() {
                sys.refresh_processes_specifics(
                    ProcessesToUpdate::Some(&pids),
                    true,
                    ProcessRefreshKind::nothing().with_memory(),
                );
            }
            let mut ledger = self.ledger.lock();
            ledger.pressure = ledger.pressure.update(free, total);
            for entry in ledger.entries.values_mut() {
                if let Some(process) = entry.pid.and_then(|pid| sys.process(pid)) {
                    entry.rss = process.memory();
                }
            }
            ledger.trim(self.limit, 0);
            drop(ledger);
            std::thread::sleep(INTERVAL);
        }
    }
}

/// Owned by Supervised until after kill/wait, including startup failures.
pub(super) struct Reservation {
    owner: Arc<Budget>,
    id: u64,
}

impl Reservation {
    pub(super) fn bind(&self, pid: u32) {
        self.owner
            .ledger
            .lock()
            .entries
            .get_mut(&self.id)
            .unwrap()
            .pid = Some(Pid::from_u32(pid));
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.owner.ledger.lock().entries.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn watch(state: State) -> Arc<Mutex<Watch>> {
        Arc::new(Mutex::new(Watch {
            state,
            cancel: None,
            recycle: false,
        }))
    }

    fn add(ledger: &mut Ledger, state: State, mib: u64) -> Arc<Mutex<Watch>> {
        let w = watch(state);
        ledger.next += 1;
        ledger.entries.insert(
            ledger.next,
            Entry {
                watch: Arc::downgrade(&w),
                pid: None,
                rss: mib * MIB,
            },
        );
        w
    }

    #[test]
    fn pressure_hysteresis_and_capacity_recovery() {
        use Pressure::*;
        let mut p = Normal;
        for (available, expected, slots) in [
            (11, Normal, 16),
            (10, Low, 8),
            (14, Low, 8),
            (5, Critical, 4),
            (8, Critical, 4),
            (9, Low, 8),
            (15, Normal, 16),
        ] {
            p = p.update(available, 100);
            assert_eq!(p, expected);
            assert_eq!(p.capacity(512 * MIB), slots * RESERVE);
        }
        assert_eq!(Critical.update(0, 0), Normal);
        assert_eq!(Critical.capacity(RESERVE), RESERVE);
    }

    #[test]
    fn trim_idle_before_live_sessions_and_never_kill_on_estimate() {
        let mut l = Ledger::default();
        let pinned = add(&mut l, State::Pinned, 12);
        let busy = add(&mut l, State::Busy(Instant::now(), INTERVAL), 16);
        let idle = State::Idle(Instant::now());
        let a = add(&mut l, idle, 17);
        let b = add(&mut l, idle, 14);
        l.trim(512 * MIB, 0);
        assert!(matches!(a.lock().state, State::Idle(_)));
        l.pressure = Pressure::Low;
        l.trim(512 * MIB, 0);
        assert_eq!(
            [&a, &b]
                .iter()
                .filter(|w| matches!(w.lock().state, State::Idle(_)))
                .count(),
            1
        );
        assert!(matches!(b.lock().state, State::Idle(_)));
        l.pressure = Pressure::Critical;
        l.trim(64 * MIB, 0);
        assert!(matches!(a.lock().state, State::Dead(_)));
        assert!(matches!(b.lock().state, State::Dead(_)));
        assert!(matches!(pinned.lock().state, State::Pinned));
        assert!(matches!(busy.lock().state, State::Busy(..)));
    }

    #[test]
    fn only_measured_overage_terminates_active_and_accounts_for_retiring_workers() {
        let mut l = Ledger::default();
        let idle = add(&mut l, State::Idle(Instant::now()), 20);
        let large = add(&mut l, State::Busy(Instant::now(), INTERVAL), 60);
        let small = add(&mut l, State::Pinned, 32);
        assert_eq!(l.charged(), 124 * MIB);
        l.trim(100 * MIB, 0);
        assert!(matches!(idle.lock().state, State::Dead("memory pressure")));
        assert!(large.lock().recycle);
        assert!(matches!(large.lock().state, State::Busy(..)));
        l.trim(80 * MIB, 0);
        assert!(matches!(
            large.lock().state,
            State::Dead("aggregate memory limit")
        ));
        assert!(matches!(small.lock().state, State::Pinned));
        let heavy = add(&mut l, State::Idle(Instant::now()), 48);
        let huge = add(&mut l, State::Pinned, 513);
        l.trim(1024 * MIB, 0);
        assert!(matches!(heavy.lock().state, State::Dead("large worker")));
        assert!(matches!(huge.lock().state, State::Dead("memory limit")));
    }

    #[test]
    fn reservations_cover_startup_reap_and_reuse() {
        let b = Budget::new(RESERVE);
        let w = watch(State::Pinned);
        let permit = b.reserve(&w, false).unwrap();
        assert_eq!(b.ledger.lock().charged(), RESERVE);
        let next = watch(State::Pinned);
        assert_eq!(
            b.reserve(&next, false).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        w.lock().state = State::Idle(Instant::now());
        assert!(b.reserve(&next, true).is_err());
        assert!(matches!(w.lock().state, State::Dead(_)));
        drop(permit);
        let replacement = b.reserve(&next, true).unwrap();
        drop(replacement);
        assert_eq!(b.ledger.lock().charged(), 0);
    }

    #[test]
    fn concurrent_admission_does_not_oversubscribe() {
        let b = Budget::new(RESERVE);
        let barrier = std::sync::Barrier::new(12);
        let wins = std::thread::scope(|s| {
            let handles: Vec<_> = (0..12)
                .map(|_| {
                    s.spawn(|| {
                        let w = watch(State::Pinned);
                        let permit = b.reserve(&w, false);
                        barrier.wait();
                        permit.is_ok() as usize
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|t| t.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(wins, 1);
        assert_eq!(b.ledger.lock().charged(), 0);
    }
}

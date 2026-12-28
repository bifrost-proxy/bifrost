//! Per-session and per-target-app isolation for retained AX snapshots and native handles.
//! Prevents concurrent workers from overwriting each other's `element_index` mappings.
use std::cell::RefCell;

use serde_json::Value;

use super::{opt_str, opt_u64};

const MAX_SCOPED_AX_ENTRIES: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AxScopeContext {
    pub(crate) session_id: Option<String>,
    pub(crate) target_app: Option<String>,
    pub(crate) bundle_id: Option<String>,
    pub(crate) pid: Option<u32>,
}

fn normalize_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
}

impl AxScopeContext {
    pub(crate) fn from_args(args: &Value) -> Self {
        let session_id =
            normalize_opt(opt_str(args, "_session_id").or_else(|| opt_str(args, "session_id")));
        let target_app = normalize_opt(opt_str(args, "app"));
        let bundle_id = normalize_opt(opt_str(args, "bundle_id"));
        let pid = opt_u64(args, "pid").and_then(|v| u32::try_from(v).ok());
        Self {
            session_id,
            target_app,
            bundle_id,
            pid,
        }
    }

    pub(crate) fn has_explicit_target(&self) -> bool {
        self.target_app.is_some() || self.bundle_id.is_some() || self.pid.is_some()
    }

    pub(crate) fn is_unscoped(&self) -> bool {
        self.session_id.is_none() && !self.has_explicit_target()
    }

    pub(crate) fn request_aliases(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |key: String| {
            if !out.contains(&key) {
                out.push(key);
            }
        };
        if let Some(p) = self.pid {
            push(format!("pid:{p}"));
        }
        if let Some(b) = &self.bundle_id {
            push(format!("app:{b}"));
        }
        if let Some(a) = &self.target_app {
            push(format!("app:{a}"));
        }
        out
    }

    fn all_aliases(&self, resolved_app: Option<&str>, resolved_pid: Option<u32>) -> Vec<String> {
        let mut out = self.request_aliases();
        let mut push = |key: String| {
            if !out.contains(&key) {
                out.push(key);
            }
        };
        if let Some(p) = resolved_pid {
            push(format!("pid:{p}"));
        }
        if let Some(a) = normalize_opt(resolved_app) {
            push(format!("app:{a}"));
        }
        out
    }
}

thread_local! {
    static AX_SCOPE: RefCell<AxScopeContext> = RefCell::new(AxScopeContext::default());
}

pub(crate) fn current_ax_scope() -> AxScopeContext {
    AX_SCOPE.with(|cell| cell.borrow().clone())
}

pub(crate) struct AxScopeGuard(AxScopeContext);

impl AxScopeGuard {
    pub(crate) fn enter(scope: AxScopeContext) -> Self {
        let prev = AX_SCOPE.with(|cell| cell.replace(scope));
        Self(prev)
    }
}

impl Drop for AxScopeGuard {
    fn drop(&mut self) {
        AX_SCOPE.with(|cell| {
            *cell.borrow_mut() = std::mem::take(&mut self.0);
        });
    }
}

pub(crate) fn with_ax_scope<T>(scope: AxScopeContext, execute: impl FnOnce() -> T) -> T {
    let _guard = AxScopeGuard::enter(scope);
    execute()
}

struct ScopedEntry<T> {
    session_id: Option<String>,
    aliases: Vec<String>,
    seq: u64,
    value: T,
}

/// Bounded map of AX snapshots or handles partitioned by `(session_id, target app/pid)`.
pub(crate) struct ScopedAxStore<T> {
    entries: Vec<ScopedEntry<T>>,
    next_seq: u64,
    capacity: usize,
}

impl<T> Default for ScopedAxStore<T> {
    fn default() -> Self {
        Self::with_capacity(MAX_SCOPED_AX_ENTRIES)
    }
}

impl<T> ScopedAxStore<T> {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::new(),
            next_seq: 1,
            capacity: capacity.max(1),
        }
    }

    pub(crate) fn insert(
        &mut self,
        scope: &AxScopeContext,
        resolved_app: Option<&str>,
        resolved_pid: Option<u32>,
        value: T,
    ) {
        let aliases = scope.all_aliases(resolved_app, resolved_pid);
        self.entries.retain(|entry| {
            if entry.session_id != scope.session_id {
                return true;
            }
            if aliases.is_empty() && entry.aliases.is_empty() {
                return false;
            }
            !entry.aliases.iter().any(|a| aliases.contains(a))
        });

        while self.entries.len() >= self.capacity {
            if let Some((oldest_idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.seq)
            {
                self.entries.remove(oldest_idx);
            } else {
                break;
            }
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.entries.push(ScopedEntry {
            session_id: scope.session_id.clone(),
            aliases,
            seq,
            value,
        });
    }

    pub(crate) fn get(&self, scope: &AxScopeContext) -> Option<&T> {
        let req_aliases = scope.request_aliases();
        self.entries
            .iter()
            .filter(|entry| entry.session_id == scope.session_id)
            .filter(|entry| {
                req_aliases.is_empty() || entry.aliases.iter().any(|a| req_aliases.contains(a))
            })
            .max_by_key(|entry| entry.seq)
            .map(|entry| &entry.value)
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn clear_scope(&mut self, scope: &AxScopeContext) {
        let req_aliases = scope.request_aliases();
        self.entries.retain(|entry| {
            if entry.session_id != scope.session_id {
                return true;
            }
            if req_aliases.is_empty() {
                return false;
            }
            !entry.aliases.iter().any(|a| req_aliases.contains(a))
        });
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn isolates_workers_by_session_id_and_target_app() {
        let mut store = ScopedAxStore::default();
        let worker_a_calc = AxScopeContext::from_args(&json!({
            "_session_id": "worker-a",
            "app": "Calculator"
        }));
        let worker_b_notes = AxScopeContext::from_args(&json!({
            "_session_id": "worker-b",
            "app": "Notes"
        }));

        store.insert(&worker_a_calc, Some("Calculator"), Some(101), "calc-a");
        store.insert(&worker_b_notes, Some("Notes"), Some(202), "notes-b");

        // Worker A retains Calculator even after Worker B scans Notes.
        assert_eq!(store.get(&worker_a_calc), Some(&"calc-a"));
        assert_eq!(
            store.get(&AxScopeContext::from_args(
                &json!({"_session_id": "worker-a"})
            )),
            Some(&"calc-a")
        );
        assert_eq!(store.get(&worker_b_notes), Some(&"notes-b"));

        // Cross-app lookup inside Worker A must not return Calculator when targeting Notes.
        let worker_a_wrong_app = AxScopeContext::from_args(&json!({
            "_session_id": "worker-a",
            "app": "Notes"
        }));
        assert_eq!(store.get(&worker_a_wrong_app), None);

        // Unscoped lookup must not leak named-session entries.
        assert_eq!(store.get(&AxScopeContext::default()), None);

        // Clearing Worker B must leave Worker A intact.
        store.clear_scope(&worker_b_notes);
        assert_eq!(store.get(&worker_b_notes), None);
        assert_eq!(store.get(&worker_a_calc), Some(&"calc-a"));
    }

    #[test]
    fn isolates_unscoped_apps_by_app_name_and_pid_without_breaking_legacy_flow() {
        let mut store = ScopedAxStore::default();
        let calc = AxScopeContext::from_args(&json!({"app": "Calculator"}));
        let notes = AxScopeContext::from_args(&json!({"app": "Notes"}));

        store.insert(&calc, Some("Calculator"), Some(100), "calc");
        store.insert(&notes, Some("Notes"), Some(200), "notes");

        assert_eq!(store.get(&calc), Some(&"calc"));
        assert_eq!(
            store.get(&AxScopeContext::from_args(&json!({"pid": 100}))),
            Some(&"calc")
        );
        assert_eq!(store.get(&notes), Some(&"notes"));
        assert_eq!(
            store.get(&AxScopeContext::from_args(&json!({"app": "Safari"}))),
            None
        );
        // Legacy unscoped caller gets latest unscoped snapshot.
        assert_eq!(store.get(&AxScopeContext::default()), Some(&"notes"));

        // Clearing Notes leaves Calculator untouched.
        store.clear_scope(&notes);
        assert_eq!(store.get(&notes), None);
        assert_eq!(store.get(&calc), Some(&"calc"));
    }

    #[test]
    fn enforces_capacity_and_thread_local_scope_restoration() {
        let mut store = ScopedAxStore::with_capacity(2);
        let s1 = AxScopeContext::from_args(&json!({"session_id": "s1", "app": "A"}));
        let s2 = AxScopeContext::from_args(&json!({"session_id": "s2", "app": "B"}));
        let s3 = AxScopeContext::from_args(&json!({"session_id": "s3", "app": "C"}));
        store.insert(&s1, Some("A"), None, 1);
        store.insert(&s2, Some("B"), None, 2);
        store.insert(&s3, Some("C"), None, 3);
        assert_eq!(store.len(), 2);
        assert_eq!(store.get(&s1), None);
        assert_eq!(store.get(&s2), Some(&2));
        assert_eq!(store.get(&s3), Some(&3));

        // Thread-local scope nests and restores cleanly.
        assert!(current_ax_scope().is_unscoped());
        with_ax_scope(s1.clone(), || {
            assert_eq!(current_ax_scope(), s1);
            with_ax_scope(s2.clone(), || {
                assert_eq!(current_ax_scope(), s2);
            });
            assert_eq!(current_ax_scope(), s1);
        });
        assert!(current_ax_scope().is_unscoped());

        // Bundle ID alias and unscoped clear_scope branches.
        let b_scope = AxScopeContext::from_args(&json!({"bundle_id": "com.example.App"}));
        store.insert(&b_scope, None, None, 9);
        assert_eq!(store.get(&b_scope), Some(&9));
        store.insert(&AxScopeContext::default(), None, None, 10);
        store.insert(&AxScopeContext::default(), None, None, 11);
        store.clear_scope(&AxScopeContext::default());
        assert_eq!(store.get(&AxScopeContext::default()), None);
    }
}

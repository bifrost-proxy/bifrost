//! Local authorization of one concrete Provider inbox. A pairing request
//! conveys no authority until confirmed in the trusted console.
use super::*;
use bifrost_command::operation::{authorize, Caller, Operation};
use std::process::Stdio;

const REPLAY_WINDOW_MS: u64 = 120_000;
const MAX_LIVE_IDS: usize = 2048;

struct Peer {
    session: String,
    chat: String,
    since: u64,
}

#[derive(Default)]
pub(super) struct Pairing {
    request: Option<(String, Peer, u64)>,
    active: Option<Peer>,
    seen: HashMap<blake3::Hash, u64>,
}

impl Pairing {
    pub(super) fn verified(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn pending(&self, now: u64) -> Option<Value> {
        let (id, _, end) = self.request.as_ref()?;
        (*end > now).then(|| json!({"id":id,"expiresAt":end}))
    }

    pub(super) fn bind(&mut self, id: &str, now: u64) -> Result<()> {
        let (expected, _, until) = self.request.as_ref().ok_or(STALE)?;
        if id != expected || now >= *until || self.verified() {
            return Err(STALE);
        }
        let (_, mut peer, _) = self.request.take().ok_or(STALE)?;
        peer.since = now;
        self.active = Some(peer);
        Ok(())
    }

    // Called under the provider and policy locks after checking full sender,
    // provider, connection epochs, private origin and grant lifetime.
    pub(super) fn claim(
        &mut self,
        e: &ImEvent,
        session: &str,
        since: u64,
        now: u64,
        pair: bool,
        store: Option<(&ImManagerStore, &str)>,
    ) -> Result<()> {
        let msg = e.message.as_ref().ok_or(DENY)?;
        let chat = e.source.chat_id.as_deref().ok_or(DENY)?;
        let message = e
            .source
            .message_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or(DENY)?;
        let created = msg.create_time.ok_or(DENY)?;
        if created <= since
            || created > now
            || now - created > REPLAY_WINDOW_MS
            || msg.update_time.is_some_and(|t| t > created)
        {
            return Err(DENY);
        }
        if pair {
            if self.verified() {
                return Err(DENY);
            }
        } else {
            let peer = self.active.as_ref().ok_or(DENY)?;
            if peer.chat != chat || peer.session != session || created <= peer.since {
                return Err(DENY);
            }
        }
        let message_hash = blake3::hash(message.as_bytes());
        // Persist anti-replay entries in im_manager.db with 120s TTL eviction so
        // restarts never drop live replay protection and sessions never self-lock.
        if let Some((store, provider_id)) = store {
            let claimed = store
                .claim_security_replay(
                    provider_id,
                    message_hash.to_hex().as_str(),
                    now,
                    REPLAY_WINDOW_MS,
                    MAX_LIVE_IDS,
                )
                .map_err(|_| DENY)?;
            if !claimed {
                return Err(DENY);
            }
        }
        // The message ID is stable even if a provider retries with a new event ID.
        // Never evict a live ID. Keep IDs for a full acceptance window
        // after first receipt, even for a delivery close to its time limit.
        if self.seen.len() >= MAX_LIVE_IDS {
            self.seen
                .retain(|_, first| now.saturating_sub(*first) <= REPLAY_WINDOW_MS);
            if self.seen.len() >= MAX_LIVE_IDS {
                return Err(DENY);
            }
        }
        let std::collections::hash_map::Entry::Vacant(slot) = self.seen.entry(message_hash) else {
            return Err(DENY);
        };
        slot.insert(now);
        if pair {
            self.request = Some((
                fresh(),
                Peer {
                    session: session.into(),
                    chat: chat.into(),
                    since: now,
                },
                now + 120_000,
            ));
        }
        Ok(())
    }
}

pub(super) struct Launch {
    pub op: Operation,
    pub child: tokio::process::Child,
}

pub(super) fn parse(text: &str, port: Option<u16>) -> Result<(Operation, Vec<String>)> {
    let body = text
        .strip_prefix("执行管理 ")
        .filter(|s| s.len() <= 8192)
        .ok_or(DENY)?;
    let mut args = vec![
        "-p".into(),
        port.filter(|p| *p > 0).ok_or(DENY)?.to_string(),
    ];
    let supplied = serde_json::from_str::<Vec<String>>(body).map_err(|_| DENY)?;
    if !(supplied.len() == 1 && matches!(supplied[0].as_str(), "--version" | "--help"))
        && supplied
            .first()
            .is_none_or(|s| s.is_empty() || s.starts_with('-'))
    {
        return Err(DENY);
    }
    args.extend(supplied);
    let op = crate::owner_command::classify(&args).ok_or(DENY)?;
    authorize(Caller::Owner, op).map_err(|_| DENY)?;
    Ok((op, args))
}

// No shell or model. The same complete argv was classified by the embedding
// executable. Preserve only the host data root, never a worker's credentials.
pub(super) fn launch(op: Operation, args: Vec<String>, dir: &std::path::Path) -> Result<Launch> {
    #[cfg(test)]
    let exe = std::env::var_os("BIFROST_TEST_ISOLATED_CLI")
        .map(PathBuf::from)
        .ok_or(DENY)?;
    #[cfg(not(test))]
    let exe = std::env::current_exe().map_err(|_| DENY)?;
    if exe.file_stem().is_none_or(|s| s != "bifrost") {
        return Err(DENY);
    }
    let mut cmd = tokio::process::Command::new(exe);
    cmd.env_clear()
        .env("BIFROST_DATA_DIR", dir)
        .current_dir(dir)
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "HOME",
        "SystemRoot",
        "USERPROFILE",
        "PATH",
        "TMPDIR",
        "TEMP",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let child = cmd.spawn().map_err(|_| DENY)?;
    Ok(Launch { op, child })
}

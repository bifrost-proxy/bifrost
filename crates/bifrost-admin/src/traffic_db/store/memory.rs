//! Native records share the persistent store's sequence, statistics and broadcaster.
//! No serialized detail blobs, disk writer, body handles or frame payloads.
use super::*;
use crate::traffic_db::TextMatchMode;
use std::collections::HashSet;

const STRING_BUDGET: usize = 32 * 1024 * 1024;

pub(super) struct Window {
    pub(super) rows: LruCache<String, TrafficRecord>,
    bytes: usize,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            rows: LruCache::unbounded(),
            bytes: 0,
        }
    }
}

fn strip_payload(r: &mut TrafficRecord) {
    r.request_body_ref = None;
    r.response_body_ref = None;
    r.raw_request_body_ref = None;
    r.raw_response_body_ref = None;
    r.derived_response_body_ref = None;
    r.body_metadata = None;
    r.req_script_results = None;
    r.res_script_results = None;
    r.decode_req_script_results = None;
    r.decode_res_script_results = None;
    r.last_frame_id = 0;
}

fn cost(r: &TrafficRecord) -> usize {
    let headers = [
        &r.request_headers,
        &r.original_request_headers,
        &r.response_headers,
        &r.original_response_headers,
    ]
    .into_iter()
    .flatten()
    .flatten()
    .map(|(k, v)| k.capacity() + v.capacity() + std::mem::size_of::<(String, String)>())
    .sum::<usize>();
    let rules = r
        .matched_rules
        .iter()
        .flatten()
        .map(|rule| {
            rule.pattern.len()
                + rule.protocol.len()
                + rule.value.len()
                + rule.raw.as_ref().map_or(0, String::len)
                + rule.rule_name.as_ref().map_or(0, String::len)
        })
        .sum::<usize>();
    std::mem::size_of::<TrafficRecord>()
        + headers
        + rules
        + r.account_name.as_ref().map_or(0, String::len)
        + r.vpn
            .as_ref()
            .and_then(|v| v.device_name.as_ref())
            .map_or(0, String::len)
        + r.host.len()
        + r.url.len()
        + r.path.len()
        + r.error_message.as_ref().map_or(0, String::len)
}

impl Window {
    pub(super) fn remove(&mut self, id: &str) -> Option<TrafficRecord> {
        let r = self.rows.pop(id)?;
        self.bytes -= cost(&r);
        Some(r)
    }

    pub(super) fn retain_active(
        &mut self,
        active: &HashSet<&str>,
        statistics: &mut TrafficStatistics,
    ) {
        let remove: Vec<_> = self
            .rows
            .iter()
            .filter(|(id, _)| !active.contains(id.as_str()))
            .map(|(id, _)| id.clone())
            .collect();
        for id in remove {
            self.remove(&id);
        }
        for (_, r) in self.rows.iter() {
            statistics.insert(&TrafficStatisticsDimensions::from_record(r));
        }
    }

    fn trim(&mut self, limit: usize, statistics: &mut TrafficStatistics) -> Vec<String> {
        let mut removed = Vec::new();
        while self.rows.len() > limit || self.bytes > STRING_BUDGET {
            let Some((id, r)) = self.rows.pop_lru() else {
                break;
            };
            self.bytes -= cost(&r);
            statistics.remove(&TrafficStatisticsDimensions::from_record(&r));
            removed.push(id);
        }
        removed
    }
}

impl TrafficDbStore {
    pub(crate) fn has_metadata(&self, id: &str) -> bool {
        self.memory.read().rows.contains(id)
    }

    pub(crate) fn record_metadata(&self, mut record: TrafficRecord) {
        strip_payload(&mut record);
        let mut memory = self.memory.write();
        let mut stats = self.traffic_statistics.write();
        let previous = memory.rows.peek(&record.id);
        let update = previous.is_some();
        if let Some(old) = previous {
            record.sequence = old.sequence;
            stats.remove(&TrafficStatisticsDimensions::from_record(old));
            memory.bytes -= cost(old);
        } else {
            record.sequence = self.current_sequence.fetch_add(1, Ordering::SeqCst);
        }
        stats.insert(&TrafficStatisticsDimensions::from_record(&record));
        memory.bytes += cost(&record);
        let id = record.id.clone();
        if let Some(slot) = memory.rows.peek_mut(&id) {
            *slot = record;
        } else {
            memory.rows.put(id.clone(), record);
        }
        self.publish_metadata(memory, stats, &id, update);
    }

    pub(crate) fn update_metadata(
        &self,
        id: &str,
        updater: impl FnOnce(&mut TrafficRecord),
    ) -> bool {
        if self.memory.read().rows.is_empty() {
            return false;
        }
        let mut memory = self.memory.write();
        let Some(record) = memory.rows.peek_mut(id) else {
            return false;
        };
        let before = TrafficStatisticsDimensions::from_record(record);
        let bytes = cost(record);
        updater(record);
        strip_payload(record);
        let after = TrafficStatisticsDimensions::from_record(record);
        let new_cost = cost(record);
        memory.bytes = memory.bytes - bytes + new_cost;
        let mut stats = self.traffic_statistics.write();
        if before != after {
            stats.replace(&before, &after);
        }
        self.publish_metadata(memory, stats, id, true);
        true
    }

    fn publish_metadata(
        &self,
        mut memory: parking_lot::RwLockWriteGuard<'_, Window>,
        mut stats: parking_lot::RwLockWriteGuard<'_, TrafficStatistics>,
        id: &str,
        update: bool,
    ) {
        let removed = memory.trim(self.max_records.load(Ordering::Relaxed), &mut stats);
        drop(stats);
        if self.has_traffic_event_subscribers() {
            if let Some(r) = memory.rows.peek(id) {
                let _ = self.tx.send(if update {
                    TrafficStoreEvent::Updated(r.clone())
                } else {
                    TrafficStoreEvent::Inserted(r.clone())
                });
            }
        }
        drop(memory);
        self.notify_cleanup(&removed);
    }

    pub(super) fn expire_memory(&self, cutoff: u64) -> usize {
        let mut memory = self.memory.write();
        let expired: Vec<_> = memory
            .rows
            .iter()
            .filter(|(_, r)| r.timestamp < cutoff)
            .map(|(id, _)| id.clone())
            .collect();
        let mut stats = self.traffic_statistics.write();
        for id in &expired {
            if let Some(r) = memory.remove(id) {
                stats.remove(&TrafficStatisticsDimensions::from_record(&r));
            }
        }
        drop(stats);
        drop(memory);
        self.notify_cleanup(&expired);
        expired.len()
    }

    pub(super) fn trim_memory(&self, limit: usize) {
        let removed = self
            .memory
            .write()
            .trim(limit, &mut self.traffic_statistics.write());
        self.notify_cleanup(&removed);
    }

    // Copy only the requested page. Never hold the memory lock while running SQL.
    pub(super) fn memory_page(
        &self,
        p: &QueryParams,
        conn: &Connection,
        limit: usize,
        exact: bool,
    ) -> (Vec<TrafficSummaryCompact>, usize, Option<u64>) {
        let window = self.memory.read();
        if window.rows.is_empty() {
            return (vec![], 0, None);
        }
        let by_time = p.cursor.filter(|_| p.order_by_time);
        let mem_time = by_time.and_then(|seq| {
            window
                .rows
                .iter()
                .find(|(_, r)| r.sequence == seq)
                .map(|(_, r)| r.timestamp)
        });
        let timestamp = mem_time.or_else(|| {
            by_time.and_then(|seq| {
                conn.query_row(
                    "SELECT timestamp FROM traffic_records WHERE sequence=?",
                    [seq],
                    |r| r.get(0),
                )
                .ok()
            })
        });
        let mut found = Vec::new();
        let mut count = 0;
        let forward = p.direction == Direction::Forward;
        let ids = p
            .record_ids
            .as_ref()
            .filter(|v| !v.is_empty())
            .map(|v| v.iter().collect::<HashSet<_>>());
        let mut rows = window.rows.iter();
        while let Some((id, r)) = if forward {
            rows.next_back()
        } else {
            rows.next()
        } {
            if let Some(seq) = p.cursor {
                let cmp = if p.order_by_time {
                    let Some(ts) = timestamp else { break };
                    (r.timestamp, r.sequence).cmp(&(ts, seq))
                } else {
                    r.sequence.cmp(&seq)
                };
                if !(if forward { cmp.is_gt() } else { cmp.is_lt() }) {
                    continue;
                }
            }
            if ids.as_ref().is_some_and(|set| !set.contains(id)) || !matches_record(p, r) {
                continue;
            }
            count += 1;
            if p.order_by_time || found.len() < limit {
                found.push(r);
            }
            if !p.order_by_time && !exact && found.len() >= limit {
                break;
            }
        }
        if p.order_by_time {
            found.sort_unstable_by_key(|r| (r.timestamp, r.sequence));
            if !forward {
                found.reverse();
            }
            found.truncate(limit);
        }
        (
            found
                .into_iter()
                .map(TrafficSummaryCompact::from_record)
                .collect(),
            count,
            mem_time,
        )
    }
}

fn contains(
    value: Option<&str>,
    needle: &Option<String>,
    mode: TextMatchMode,
    empty: Option<bool>,
) -> bool {
    if let Some(empty) = empty {
        return value.unwrap_or_default().is_empty() == empty;
    }
    needle.as_ref().is_none_or(|n| {
        value.is_some_and(|v| match mode {
            TextMatchMode::Equals => v == n,
            TextMatchMode::Contains => {
                n.is_empty()
                    || v.as_bytes()
                        .windows(n.len())
                        .any(|w| w.eq_ignore_ascii_case(n.as_bytes()))
            }
        })
    })
}

fn matches_record(p: &QueryParams, r: &TrafficRecord) -> bool {
    let like = TextMatchMode::Contains;
    p.method
        .as_ref()
        .is_none_or(|m| r.method.eq_ignore_ascii_case(m))
        && p.status.is_none_or(|s| r.status == s)
        && p.status_min.is_none_or(|s| r.status >= s)
        && p.status_max.is_none_or(|s| r.status <= s)
        && p.protocol
            .as_ref()
            .is_none_or(|v| r.protocol.eq_ignore_ascii_case(v))
        && p.has_rule_hit.is_none_or(|v| v == r.has_rule_hit)
        && p.is_websocket.is_none_or(|v| v == r.is_websocket)
        && p.is_sse.is_none_or(|v| v == r.is_sse)
        && p.is_h3.is_none_or(|v| v == r.is_h3)
        && p.is_tunnel.is_none_or(|v| v == r.is_tunnel)
        && p.upload_bytes_min.is_none_or(|min| r.upload_bytes >= min)
        && p.upload_bytes_max.is_none_or(|max| r.upload_bytes <= max)
        && p.download_bytes_min
            .is_none_or(|min| r.download_bytes >= min)
        && p.download_bytes_max
            .is_none_or(|max| r.download_bytes <= max)
        && contains(
            r.vpn.as_ref().and_then(|v| v.device_name.as_deref()),
            &p.device_name,
            p.device_name_match,
            p.device_name_empty,
        )
        && p.listener_port.is_none_or(|v| r.listener_port == v)
        && p.since_ms.is_none_or(|v| r.timestamp as i64 >= v)
        && p.until_ms.is_none_or(|v| r.timestamp as i64 <= v)
        && contains(Some(&r.host), &p.host_contains, like, None)
        && contains(Some(&r.url), &p.url_contains, like, None)
        && contains(Some(&r.path), &p.path_contains, like, None)
        && contains(r.content_type.as_deref(), &p.content_type, like, None)
        && contains(
            r.client_app.as_deref(),
            &p.client_app,
            p.client_app_match,
            p.client_app_empty,
        )
        && contains(
            r.account_name.as_deref(),
            &p.account_name,
            p.account_name_match,
            p.account_name_empty,
        )
        && contains(
            Some(&r.client_ip),
            &p.client_ip,
            p.client_ip_match,
            p.client_ip_empty,
        )
}

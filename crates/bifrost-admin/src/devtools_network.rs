use super::{now_ms, NetworkEvent, NetworkEventInput};

pub(super) fn network_event_from_input(event: NetworkEventInput) -> Option<NetworkEvent> {
    if event.url.trim().is_empty() {
        return None;
    }
    let client_req_id = event
        .client_req_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let local_req_id = event
        .local_req_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let error_text = event
        .error_text
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    Some(NetworkEvent {
        url: strip_internal_devtools_client_req_id(&event.url),
        method: event.method.unwrap_or_else(|| "GET".to_string()),
        status: event.status,
        resource_type: event.resource_type.unwrap_or_else(|| "Other".to_string()),
        at_ms: event.at_ms.unwrap_or_else(now_ms),
        query_params: event.query_params,
        request_headers: event.request_headers,
        response_headers: event.response_headers,
        from_cache: event.from_cache,
        client_req_id,
        local_req_id,
        duration_ms: event.duration_ms,
        size_bytes: event.size_bytes,
        error_text,
        traffic_id: None,
    })
}

pub(super) fn merge_network_events(target: &mut Vec<NetworkEvent>, events: Vec<NetworkEvent>) {
    for event in events {
        merge_network_event(target, event);
    }
}

pub(super) fn merge_network_event(target: &mut Vec<NetworkEvent>, event: NetworkEvent) {
    // 1. Exact match by strong proxy-correlated client_req_id.
    if let Some(client_req_id) = event.client_req_id.as_deref() {
        if let Some(existing) = target
            .iter_mut()
            .rev()
            .find(|item| item.client_req_id.as_deref() == Some(client_req_id))
        {
            merge_network_event_fields(existing, event);
            return;
        }
    }

    // 2. Exact match by per-invocation local_req_id (keeps distinct cross-origin calls separate).
    if let Some(local_req_id) = event.local_req_id.as_deref() {
        if let Some(existing) = target
            .iter_mut()
            .rev()
            .find(|item| item.local_req_id.as_deref() == Some(local_req_id))
        {
            merge_network_event_fields(existing, event);
            return;
        }
    }

    let fallback_key = network_event_fallback_key(&event);
    let has_identity = event.client_req_id.is_some() || event.local_req_id.is_some();

    // PerformanceResourceTiming entries (no client_req_id and no local_req_id) must not duplicate
    // a recent identified fetch/XHR/tag event for the same METHOD + URL.
    if !has_identity
        && target.iter().rev().take(80).any(|item| {
            (item.client_req_id.is_some() || item.local_req_id.is_some())
                && network_event_fallback_key(item) == fallback_key
        })
    {
        return;
    }

    if has_identity {
        // Prefer identified bridge event over an earlier unidentified PerformanceResourceTiming
        // fallback for the same METHOD + URL.
        target.retain(|item| {
            item.client_req_id.is_some()
                || item.local_req_id.is_some()
                || network_event_fallback_key(item) != fallback_key
        });
    } else if let Some(existing) = target.iter_mut().rev().find(|item| {
        item.client_req_id.is_none()
            && item.local_req_id.is_none()
            && network_event_fallback_key(item) == fallback_key
    }) {
        merge_network_event_fields(existing, event);
        return;
    }

    target.push(event);
}

fn merge_network_event_fields(existing: &mut NetworkEvent, event: NetworkEvent) {
    if event.status.is_some() {
        existing.status = event.status;
    }
    if !event.resource_type.trim().is_empty() && event.resource_type != "Other" {
        existing.resource_type = event.resource_type;
    }
    if !event.query_params.is_empty() {
        existing.query_params = event.query_params;
    }
    if !event.request_headers.is_empty() {
        existing.request_headers = event.request_headers;
    }
    if !event.response_headers.is_empty() {
        existing.response_headers = event.response_headers;
    }
    if event.from_cache.is_some() {
        existing.from_cache = event.from_cache;
    }
    if event.traffic_id.is_some() {
        existing.traffic_id = event.traffic_id;
    }
    if event.client_req_id.is_some() {
        existing.client_req_id = event.client_req_id;
    }
    if event.local_req_id.is_some() {
        existing.local_req_id = event.local_req_id;
    }
    if event.duration_ms.is_some() {
        existing.duration_ms = event.duration_ms;
    }
    if event.size_bytes.is_some() {
        existing.size_bytes = event.size_bytes;
    }
    if event.error_text.is_some() {
        existing.error_text = event.error_text;
    }
    existing.method = event.method;
    existing.url = strip_internal_devtools_client_req_id(&event.url);
    existing.at_ms = event.at_ms;
}

fn network_event_fallback_key(event: &NetworkEvent) -> String {
    let cleaned = strip_internal_devtools_client_req_id(&event.url);
    let without_fragment = cleaned.split('#').next().unwrap_or(&cleaned);
    format!("{} {}", event.method.to_ascii_uppercase(), without_fragment)
}

pub(super) fn strip_internal_devtools_client_req_id(raw_url: &str) -> String {
    let (without_fragment, fragment) = match raw_url.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (raw_url, None),
    };
    let Some((base, query)) = without_fragment.split_once('?') else {
        return raw_url.to_string();
    };
    let mut removed = false;
    let mut kept: Vec<&str> = Vec::new();
    for part in query.split('&') {
        let key = part.split_once('=').map(|(k, _)| k).unwrap_or(part);
        let decoded_key = urlencoding::decode(key)
            .map(|v| v.into_owned())
            .unwrap_or_else(|_| key.to_string());
        if decoded_key == "__bifrost_client_req_id" {
            removed = true;
            continue;
        }
        kept.push(part);
    }
    if !removed {
        return raw_url.to_string();
    }
    let mut out = if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hyper::{Method, Request, Response, StatusCode};

use crate::im_gateway::manager_workspace::{
    resolve_manager_workspace_path, validate_custom_manager_workspace,
};
use crate::im_gateway::peer_registry::{
    is_excluded_peer_session_key, is_session_trusted_owner_for_peer_access, list_workspace_peers,
    normalize_workspace_dir, read_peer_session_turns, LiveSessionPeerHint, PeerSessionReadResult,
    DEFAULT_PEER_MESSAGE_MAX_CHARS, DEFAULT_PEER_READ_TAIL, MAX_PEER_MESSAGE_MAX_CHARS,
    MAX_PEER_READ_TAIL,
};
use crate::im_gateway::session_state::load_latest_session_state;

use super::super::*;

const DEFAULT_PEER_LIST_LIMIT: usize = 20;
const MAX_PEER_LIST_LIMIT: usize = 50;

fn parse_decoded_query_params(query: &str) -> std::collections::HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

pub(super) async fn handle_manager_peer_sessions(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => handle_list_peer_sessions(&req, service),
            _ => method_not_allowed(),
        };
    }

    if let Some(encoded_key) = rest
        .strip_prefix('/')
        .and_then(|value| value.strip_suffix("/read"))
    {
        return match *req.method() {
            Method::GET => handle_read_peer_session(&req, service, encoded_key),
            _ => method_not_allowed(),
        };
    }

    error_response(StatusCode::NOT_FOUND, "Peer sessions endpoint not found")
}

fn collect_live_runtime_peer_info(
    service: &ImGatewayService,
) -> (HashSet<String>, Vec<LiveSessionPeerHint>) {
    let active_turn_keys: HashSet<String> = service
        .agent_session_manager
        .list_active_turn_statuses()
        .into_iter()
        .map(|s| s.session_key)
        .collect();
    let live_hints = service
        .agent_session_manager
        .list_sessions()
        .into_iter()
        .map(|info| {
            let is_running = active_turn_keys.contains(&info.session_key)
                || service
                    .agent_session_manager
                    .is_session_active(&info.session_key);
            LiveSessionPeerHint {
                session_key: info.session_key,
                work_dir: info.work_dir,
                title: info.title,
                last_user_message: None,
                last_response: None,
                updated_at: info.last_active_at,
                is_running,
            }
        })
        .collect();
    (active_turn_keys, live_hints)
}

fn resolve_requested_workspace(
    service: &ImGatewayService,
    workspace_param: Option<&str>,
    provider_param: Option<&str>,
    requester_session: Option<&str>,
) -> Result<PathBuf, Response<BoxBody>> {
    if let Some(raw_ws) = workspace_param.map(str::trim).filter(|s| !s.is_empty()) {
        return validate_custom_manager_workspace(raw_ws)
            .map_err(|err| error_response(StatusCode::BAD_REQUEST, &err));
    }
    if let Some(pid) = provider_param.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(provider) = service.provider_store.get(pid) else {
            return Err(error_response(
                StatusCode::NOT_FOUND,
                &format!("Provider '{pid}' not found"),
            ));
        };
        let (ws, _) = resolve_manager_workspace_path(&service.data_dir, &provider);
        return Ok(ws);
    }
    if let Some(req_key) = requester_session.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(ws) = resolve_session_workspace_dir(service, req_key) {
            return Ok(ws);
        }
        return Err(error_response(
            StatusCode::NOT_FOUND,
            &format!("Workspace for requester session '{req_key}' not found"),
        ));
    }
    Err(error_response(
        StatusCode::BAD_REQUEST,
        "workspace, provider, or requester_session query parameter is required",
    ))
}

pub(super) fn resolve_session_workspace_dir(
    service: &ImGatewayService,
    session_key: &str,
) -> Option<PathBuf> {
    if let Some(state) = load_latest_session_state(session_key, None, None) {
        if let Some(ws) = state
            .work_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(ws));
        }
    }
    for info in service.agent_session_manager.list_sessions() {
        if info.session_key == session_key {
            if let Some(ws) = info
                .work_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(ws));
            }
        }
    }
    if let Some(pid) = super::infer_provider_id_from_session_key(session_key) {
        if let Some(provider) = service.provider_store.get(&pid) {
            if provider.is_manager_mode() {
                return Some(resolve_manager_workspace_path(&service.data_dir, &provider).0);
            }
        }
    }
    None
}

fn authorize_requester_for_workspace(
    service: &ImGatewayService,
    requester_session: &str,
    expected_normalized_ws: &str,
) -> Result<(), Response<BoxBody>> {
    let req_key = requester_session.trim();
    if req_key.is_empty() {
        return Ok(());
    }
    let req_state = load_latest_session_state(req_key, None, None);
    if !is_session_trusted_owner_for_peer_access(
        req_key,
        req_state.as_ref(),
        &service.provider_store,
        &service.group_context_store,
    ) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "Requester session is not authorized to inspect Owner workspace peer sessions",
        ));
    }
    let Some(req_ws) = resolve_session_workspace_dir(service, req_key) else {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "Requester session has no associated workspace directory",
        ));
    };
    if normalize_workspace_dir(&req_ws) != expected_normalized_ws {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "Cross-workspace peer access is forbidden",
        ));
    }
    Ok(())
}

fn handle_list_peer_sessions(
    req: &Request<Incoming>,
    service: &SharedImGatewayService,
) -> Response<BoxBody> {
    let params = parse_decoded_query_params(req.uri().query().unwrap_or_default());
    let workspace_param = params.get("workspace").map(String::as_str);
    let provider_param = params.get("provider").map(String::as_str);
    let requester_session = params
        .get("requester_session")
        .or_else(|| params.get("requesterSession"))
        .map(String::as_str);
    let exclude_param = params
        .get("exclude")
        .map(String::as_str)
        .or(requester_session);
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PEER_LIST_LIMIT)
        .clamp(1, MAX_PEER_LIST_LIMIT);

    let workspace_path = match resolve_requested_workspace(
        service,
        workspace_param,
        provider_param,
        requester_session,
    ) {
        Ok(path) => path,
        Err(resp) => return resp,
    };
    let normalized_ws = normalize_workspace_dir(&workspace_path);
    if normalized_ws.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid workspace path");
    }

    if let Some(req_key) = requester_session {
        if let Err(resp) = authorize_requester_for_workspace(service, req_key, &normalized_ws) {
            return resp;
        }
    }

    let (active_turn_keys, live_hints) = collect_live_runtime_peer_info(service);
    let sessions = list_workspace_peers(
        Path::new(&normalized_ws),
        exclude_param,
        Some(&service.provider_store),
        &active_turn_keys,
        &live_hints,
        limit,
    );

    json_response(&serde_json::json!({
        "workspaceDir": normalized_ws,
        "sessions": sessions,
    }))
}

fn handle_read_peer_session(
    req: &Request<Incoming>,
    service: &SharedImGatewayService,
    encoded_session_key: &str,
) -> Response<BoxBody> {
    let decoded = match urlencoding::decode(encoded_session_key) {
        Ok(value) => value.into_owned(),
        Err(_) => {
            return error_response(StatusCode::BAD_REQUEST, "Invalid URL-encoded session key");
        }
    };
    let session_key = decoded.trim();
    if session_key.is_empty() || is_excluded_peer_session_key(session_key) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Invalid or unsupported peer session key",
        );
    }

    let params = parse_decoded_query_params(req.uri().query().unwrap_or_default());
    let tail = params
        .get("tail")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PEER_READ_TAIL)
        .clamp(1, MAX_PEER_READ_TAIL);
    let max_chars = params
        .get("max_chars")
        .or_else(|| params.get("maxChars"))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PEER_MESSAGE_MAX_CHARS)
        .clamp(64, MAX_PEER_MESSAGE_MAX_CHARS);
    let workspace_param = params.get("workspace").map(String::as_str);
    let provider_param = params.get("provider").map(String::as_str);
    let requester_session = params
        .get("requester_session")
        .or_else(|| params.get("requesterSession"))
        .map(String::as_str);

    let state = load_latest_session_state(session_key, None, None);
    let (active_turn_keys, live_hints) = collect_live_runtime_peer_info(service);

    let target_ws_path = state
        .as_ref()
        .and_then(|s| s.work_dir.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            live_hints
                .iter()
                .find(|h| h.session_key == session_key)
                .and_then(|h| h.work_dir.as_deref())
                .map(PathBuf::from)
        });

    let Some(target_ws_path) = target_ws_path else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("Peer session '{session_key}' not found"),
        );
    };
    let target_normalized_ws = normalize_workspace_dir(&target_ws_path);
    if target_normalized_ws.is_empty() {
        return error_response(StatusCode::NOT_FOUND, "Peer session has no workspace");
    }

    // If caller specifies workspace or provider, enforce exact same-workspace match.
    if workspace_param.is_some() || provider_param.is_some() {
        let expected_ws =
            match resolve_requested_workspace(service, workspace_param, provider_param, None) {
                Ok(path) => path,
                Err(resp) => return resp,
            };
        if normalize_workspace_dir(&expected_ws) != target_normalized_ws {
            return error_response(
                StatusCode::FORBIDDEN,
                "Target session does not belong to the requested workspace",
            );
        }
    }

    // If caller identifies its requester_session, enforce Owner trust + same workspace.
    if let Some(req_key) = requester_session {
        if let Err(resp) =
            authorize_requester_for_workspace(service, req_key, &target_normalized_ws)
        {
            return resp;
        }
    }

    let peers = list_workspace_peers(
        Path::new(&target_normalized_ws),
        None,
        Some(&service.provider_store),
        &active_turn_keys,
        &live_hints,
        MAX_PEER_LIST_LIMIT,
    );
    let Some(peer_meta) = peers.into_iter().find(|p| p.session_key == session_key) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("Peer session '{session_key}' not found in workspace"),
        );
    };

    let (total_turns, turns) =
        read_peer_session_turns(session_key, state.as_ref(), None, tail, max_chars);

    json_response(&PeerSessionReadResult {
        session: peer_meta,
        tail,
        total_turns,
        turns,
    })
}

#[cfg(test)]
#[path = "peer_sessions_tests.rs"]
mod tests;

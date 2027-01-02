use std::collections::{BTreeMap, HashMap};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use crate::commands::caller_stream_frame::{CallerStreamState, StreamDecision};
use base64::Engine;
use bifrost_admin::remote_invoke::types::{
    self as admin_types, build_call_frame_aad_v3, build_ssh_e2e_signature_payload,
    decrypt_call_payload_v3, derive_call_subkey_v3, encrypt_call_payload_v3,
    encrypt_open_call_command_v3, fingerprint_long_term_pubkey, pair_code_binding_context,
    persist_or_load_private_key_32, ssh_device_binding_context, validate_relay_url,
    verify_target_ephemeral_sig, write_private_file_atomic, CallSubkeyPurpose,
    EncryptedEnvelope as AdminEncryptedEnvelope, EncryptedPayload as AdminEncryptedPayload,
    FrameDeliveryMode, FrameDirection, SshAuthProof, StreamFrame, E2EE_PROTOCOL_VERSION,
};
use bifrost_command::{
    CanonicalQueryCommand, FilterCondition, SearchArgs, SearchFilters, SearchScope, TrafficGetArgs,
    TrafficListArgs, TrafficListDirection,
};
use bifrost_core::http_client::{
    is_unknown_ca_tls_error, remote_relay_client_builder_with_generation,
};
use bifrost_core::native_cert_cache::cached_native_certificate_generation;
use bifrost_core::{
    apply_remote_relay_headers, remote_relay_headers_from_env, BifrostError,
    REMOTE_RELAY_HEADERS_ENV,
};
use colored::Colorize;
use dialoguer::{theme::ColorfulTheme, Select};
use futures::StreamExt;
use reqwest::header::{HeaderMap, ACCEPT_ENCODING};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::agreement::{self, UnparsedPublicKey, X25519};
use ring::digest::{digest, Context as DigestContext, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, error, warn};

use super::search::SearchResultItem;
use super::{render_traffic_detail_body, render_traffic_list_body, OutputFormat};
use crate::cli::{
    RemoteCommandExecArgs, RemoteCommands, RemoteConnCommands, RemoteFileCommands,
    RemoteJobCommands, RemoteRunArgs, RemoteSearchArgs, RemoteTrafficCommands,
};

mod connection_store;
use connection_store::*;
mod pop;
mod transfer;

const PAIRING_WATCH_TIMEOUT_SECS: u64 = 600;
// PR #5a: interpreted as an IDLE deadline (resets on every chunk/event),
// not an overall wall-clock deadline. 300s matches executor-side
// DEFAULT_IDLE_TIMEOUT_MS so client and server agree on liveness.
const CALL_EVENT_TIMEOUT_SECS: u64 = 300;
const CANCEL_SETTLE_TIMEOUT_SECS: u64 = 10;
const CANCEL_SETTLE_TOTAL_TIMEOUT_SECS: u64 = 15;
const CALLER_USER_AGENT: &str = "bifrost-cli-remote";
const CONNECTIONS_FILE: &str = "remote-connections.json";
const CONNECTIONS_KEY_FILE: &str = "remote-connections.key";
const CALLER_IDENTITY_FILE: &str = "remote-caller-identity.json";
const REMOTE_JOBS_FILE: &str = "remote-jobs.json";
const START_PAIRING_OVERLOAD_RETRY_DELAYS_MS: [u64; 3] = [300, 700, 1500];
const CANCEL_SETTLE_RETRY_DELAYS_MS: [u64; 4] = [200, 500, 1000, 2000];
const SSH_CONNECT_TIMEOUT_SECS: u64 = 30;
const DEFAULT_REMOTE_SSH_KEY_ENV_VAR: &str = "BIFROST_REMOTE_SSH_KEY";
const DEFAULT_REMOTE_CLIENT_ID_ENV_VAR: &str = "BIFROST_REMOTE_CLIENT_ID";
const DEFAULT_REMOTE_SSH_KEY_ENV_SPEC: &str = "env:BIFROST_REMOTE_SSH_KEY";
const BIFROST_KEY_BEGIN: &str = "-----BEGIN BIFROST KEY-----";
const BIFROST_KEY_END: &str = "-----END BIFROST KEY-----";
const PKCS8_KEY_BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const PKCS8_KEY_END: &str = "-----END PRIVATE KEY-----";
const TRANSPORT_CONTEXT_VERSION: u32 = E2EE_PROTOCOL_VERSION;
const LOCAL_SECRET_FORMAT_VERSION: u32 = 1;
const GRANT_SESSION_REFRESH_SKEW_SECS: i64 = 60;

#[cfg(test)]
static REMOTE_TEST_DATA_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
static REMOTE_TEST_DATA_DIR_ASYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn is_false(value: &bool) -> bool {
    !*value
}

fn should_print_remote_progress_banner(stdout_is_terminal: bool) -> bool {
    stdout_is_terminal
}

fn remote_client_short_id(client_id: &str) -> &str {
    &client_id[..client_id.len().min(12)]
}

fn saved_connection_selector_matches(conn: &LocalConnection, selector: &str) -> bool {
    conn.client_instance_id.starts_with(selector)
        || (!conn.device_name.is_empty() && conn.device_name.starts_with(selector))
}

fn saved_connection_choices(connections: &[LocalConnection]) -> String {
    connections
        .iter()
        .map(|conn| {
            let short_id = remote_client_short_id(&conn.client_instance_id);
            let label = if conn.device_name.is_empty() {
                "(unnamed)"
            } else {
                conn.device_name.as_str()
            };
            format!("  --client-id {short_id}    {label}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn multiple_connections_error(connections: &[LocalConnection]) -> String {
    format!(
        "multiple saved connections, please specify a target after `remote`, before the subcommand:\n{}\n→ Example: bifrost remote --client-id <id-or-label-prefix> conn status\n→ Or set {DEFAULT_REMOTE_CLIENT_ID_ENV_VAR}=<id-or-label-prefix>",
        saved_connection_choices(connections)
    )
}

fn should_cancel_remote_call_on_subscribe_error(kind: CommandKind) -> bool {
    matches!(kind, CommandKind::BrowserUse | CommandKind::ComputerUse)
}

fn remote_call_idle_timeout_message(timeout_secs: u64) -> String {
    format!(
        "remote call received no events for {timeout_secs}s (idle timeout, not total process timeout)\n→ Quiet or long-running commands should use `bifrost remote exec --detach ...` and then `bifrost remote job watch <call_id> --output-file <log>`"
    )
}

#[derive(Debug, Clone)]
pub struct RemoteOptions {
    pub relay_url: String,
    pub client_id: Option<String>,
    pub allow_insecure_http: bool,
    pub action: RemoteCommands,
}

#[derive(Debug, Clone)]
struct BuiltRemoteCommand {
    kind: CommandKind,
    label: String,
    command: Option<String>,
    args_json: Option<String>,
    query: Option<CanonicalQueryCommand>,
    shell_exec: Option<ShellExecPayload>,
    render: RemoteRenderMode,
    /// PR #5e-1: populated only for shell.exec; None otherwise.
    #[allow(dead_code)]
    streaming_prefs: Option<StreamingPrefs>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenCallCommandSummary {
    command_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    masked_args_json: Option<String>,
}

#[derive(Debug, Clone)]
struct ShellExecPayload {
    exec_mode: String,
    argv: Option<Vec<String>>,
    command_text: Option<String>,
    cwd: Option<String>,
    env: Option<BTreeMap<String, String>>,
    timeout_ms: Option<u64>,
    login: bool,
    stdin_mode: Option<String>,
    pty: Option<PtyRequestPayload>,
    output_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PtyRequestPayload {
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cols: Option<u16>,
}

/// PR #5e-1: caller-side streaming preferences derived from CLI flags.
/// `stream=true` routes the call through `subscribe_call_events_streaming`.
/// `output_file=Some(..)` implies streaming and writes stdout to that file.
/// `resume_call_id=Some(..)` bypasses open_call and rejoins an existing
/// session (PR #5e-3).
#[derive(Debug, Clone, Default)]
struct StreamingPrefs {
    pub stream: bool,
    pub output_file: Option<std::path::PathBuf>,
    pub resume_call_id: Option<String>,
    pub resume_relay_token: Option<String>,
    pub no_verify_digest: bool,
    pub interactive: bool,
    pub stdin: bool,
}

impl StreamingPrefs {
    /// Effective streaming mode: explicit --stream, or implied by --output-file
    /// or --resume-call-id.
    pub fn is_streaming(&self) -> bool {
        self.stream || self.output_file.is_some() || self.resume_call_id.is_some()
    }
}

/// PR #5e-3: cross-field validation for resume flags.
/// `--resume-call-id` and `--resume-relay-token` must be provided together; if
/// either appears without the other, return a helpful error string.
fn validate_streaming_prefs(prefs: &StreamingPrefs) -> Result<(), String> {
    match (
        prefs.resume_call_id.as_ref(),
        prefs.resume_relay_token.as_ref(),
    ) {
        (Some(_), None) => Err(
            "--resume-call-id requires --resume-relay-token to rejoin an existing call".to_string(),
        ),
        (None, Some(_)) => Err(
            "--resume-relay-token requires --resume-call-id to rejoin an existing call".to_string(),
        ),
        _ => Ok(()),
    }
}

/// Identifies which `file.*` operation produced a result, so the renderer can
/// turn the server's JSON response into human-friendly output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteFileOp {
    Read,
    ReadMany,
    List,
    Stat,
    Glob,
    Find,
    Hash,
    Outline,
    Write,
    Edit,
    Mkdir,
    Move,
    Delete,
    Patch,
}

#[derive(Debug, Clone)]
enum RemoteRenderMode {
    Raw,
    /// Capture stdout into `CallResult.stdout` without streaming or printing
    /// anything. Used by orchestrated multi-call flows (e.g. chunked file
    /// transfer) that need to parse each intermediate op's JSON result
    /// programmatically instead of surfacing it to the terminal.
    Capture,
    File {
        op: RemoteFileOp,
        json: bool,
    },
    Search {
        format: OutputFormat,
        no_color: bool,
        keyword: String,
        max_scan: Option<usize>,
        max_results: Option<usize>,
    },
    TrafficList {
        format: OutputFormat,
        no_color: bool,
    },
    TrafficGet {
        format: OutputFormat,
        no_color: bool,
    },
    /// Decode a base64 artifact (`data_base64`) from JSON stdout to a local file
    /// and print the stripped JSON summary (with `saved_to` and `byte_length`).
    Base64Output {
        output_path: String,
        kind: &'static str,
    },
}

#[derive(Debug, Clone, Deserialize)]
struct RemoteSearchProgressPayload {
    total_searched: usize,
    total_matched: usize,
    #[allow(dead_code)]
    next_cursor: Option<u64>,
    #[allow(dead_code)]
    has_more_hint: bool,
    #[allow(dead_code)]
    iterations: usize,
}

#[derive(Debug, Clone, Deserialize)]
struct RemoteSearchDonePayload {
    total_searched: usize,
    total_matched: usize,
    #[allow(dead_code)]
    next_cursor: Option<u64>,
    has_more: bool,
    #[allow(dead_code)]
    search_id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RemoteSearchErrorPayload {
    message: String,
}

enum RemoteSearchEvent {
    Result(Box<SearchResultItem>),
    Progress(RemoteSearchProgressPayload),
    Done(RemoteSearchDonePayload),
    Error(RemoteSearchErrorPayload),
}

#[derive(Default)]
struct RemoteSearchSseDecoder {
    partial_line: String,
    event_name: String,
    data_lines: Vec<String>,
}

struct RemoteSearchRenderer {
    format: OutputFormat,
    keyword: String,
    max_scan: Option<usize>,
    max_results: Option<usize>,
    use_color: bool,
    decoder: RemoteSearchSseDecoder,
    printed_header: bool,
    progress_visible: bool,
    total_matched: usize,
    total_searched: usize,
    has_more: bool,
    json_results: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LocalConnection {
    client_instance_id: String,
    device_name: String,
    platform: String,
    relay_url: String,
    grant_id: String,
    grant_mode: String,
    caller_fingerprint: String,
    connected_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_key_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_key_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transport_context_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_secret_encrypted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_session_expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_long_term_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    peer_binding_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_long_term_fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_access: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    computer_use: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    browser_use: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConnectionsFile {
    version: u32,
    connections: Vec<LocalConnection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteJobRecord {
    call_id: String,
    relay_token_encrypted: String,
    relay_url: String,
    client_instance_id: Option<String>,
    device_name: Option<String>,
    command_preview: Option<String>,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    call_nonce: Option<String>,
    created_at: u64,
    updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteJobsFile {
    version: u32,
    jobs: Vec<RemoteJobRecord>,
}

fn remote_jobs_path() -> PathBuf {
    bifrost_storage::data_dir().join(REMOTE_JOBS_FILE)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CallerIdentityFile {
    version: u32,
    caller_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_pubkey_b64: Option<String>,
}

struct CallerPopIdentity {
    caller_fingerprint: String,
    key_pair: Ed25519KeyPair,
}

#[cfg(test)]
fn load_or_create_caller_fingerprint_at(path: &Path) -> bifrost_core::Result<String> {
    let key_path = path
        .parent()
        .map(|parent| parent.join("remote-device.key"))
        .unwrap_or_else(|| bifrost_storage::data_dir().join("remote-device.key"));
    Ok(load_or_create_caller_identity_at(path, &key_path)?.caller_fingerprint)
}

fn load_or_create_caller_identity_at(
    identity_path: &Path,
    key_path: &Path,
) -> bifrost_core::Result<CallerPopIdentity> {
    let key_pair = load_or_create_caller_pop_key(key_path)?;
    let caller_pubkey_b64 = pop::caller_pubkey_b64(&key_pair);
    let caller_fingerprint =
        load_or_create_caller_fingerprint_value(identity_path, &caller_pubkey_b64)?;
    Ok(CallerPopIdentity {
        caller_fingerprint,
        key_pair,
    })
}

fn caller_pubkey_fingerprint(caller_pubkey_b64: &str) -> bifrost_core::Result<String> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(caller_pubkey_b64)
        .map_err(|e| BifrostError::Config(format!("decode caller_pubkey: {e}")))?;
    Ok(sha256_hex(&der))
}

fn load_or_create_caller_fingerprint_value(
    path: &Path,
    public_key: &str,
) -> bifrost_core::Result<String> {
    if path.try_exists()? {
        let content = std::fs::read_to_string(path).map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "read {}: {e}",
                path.display()
            )))
        })?;
        let file: CallerIdentityFile = serde_json::from_str(&content)
            .map_err(|e| BifrostError::Config(format!("parse {}: {e}", path.display())))?;
        if is_valid_caller_fingerprint(&file.caller_fingerprint) {
            if file.caller_pubkey_b64.as_deref() != Some(public_key) {
                write_caller_identity_file(path, &file.caller_fingerprint, Some(public_key))?;
            }
            return Ok(file.caller_fingerprint);
        }
        warn!(
            path = %path.display(),
            "remote caller identity file contained an invalid caller_fingerprint; rotating it"
        );
    }

    let caller_fingerprint = generate_random_caller_fingerprint()?;
    write_caller_identity_file(path, &caller_fingerprint, Some(public_key))?;
    Ok(caller_fingerprint)
}

fn write_caller_identity_file(
    path: &Path,
    caller_fingerprint: &str,
    caller_pubkey_b64: Option<&str>,
) -> bifrost_core::Result<()> {
    let content = serde_json::to_string_pretty(&CallerIdentityFile {
        version: 1,
        caller_fingerprint: caller_fingerprint.to_string(),
        caller_pubkey_b64: caller_pubkey_b64.map(str::to_string),
    })
    .map_err(|e| BifrostError::Config(format!("serialize caller identity: {e}")))?;
    write_private_file_atomic(path, content.as_bytes())
}

fn load_or_create_caller_pop_key(path: &Path) -> bifrost_core::Result<Ed25519KeyPair> {
    if path.try_exists()? {
        return Ok(load_ssh_key(path.to_string_lossy().as_ref(), None)?.key_pair);
    }

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| BifrostError::Config("generate caller PoP key failed".to_string()))?;
    let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| BifrostError::Config("parse generated caller PoP key failed".to_string()))?;
    let public_key_der = ed25519_public_key_to_spki_der(key_pair.public_key().as_ref());
    let device_code = derive_device_code(&public_key_der);
    let rendered = render_bifrost_key_file(&device_code, pkcs8.as_ref());

    write_private_file_atomic(path, rendered.as_bytes())?;
    Ok(key_pair)
}

fn render_bifrost_key_file(device_code: &str, private_key_pkcs8: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(private_key_pkcs8);
    format!("{BIFROST_KEY_BEGIN}\nDevice-Code: {device_code}\n{encoded}\n{BIFROST_KEY_END}\n")
}

fn generate_random_caller_fingerprint() -> bifrost_core::Result<String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 16];
    rng.fill(&mut bytes)
        .map_err(|_| BifrostError::Config("generate remote caller identity failed".to_string()))?;
    Ok(format!("caller-{}", hex_lower(&bytes)))
}

fn is_valid_caller_fingerprint(value: &str) -> bool {
    value
        .strip_prefix("caller-")
        .is_some_and(|rest| rest.len() == 32 && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn load_remote_jobs() -> bifrost_core::Result<Vec<RemoteJobRecord>> {
    let path = remote_jobs_path();
    load_remote_jobs_from_path(&path)
}

fn load_remote_jobs_from_path(path: &Path) -> bifrost_core::Result<Vec<RemoteJobRecord>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(path).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "read {}: {e}",
            path.display()
        )))
    })?;
    let file: RemoteJobsFile = serde_json::from_str(&content)
        .map_err(|e| BifrostError::Config(format!("parse {}: {e}", path.display())))?;
    Ok(file.jobs)
}

fn save_remote_jobs_to_path(path: &Path, jobs: &[RemoteJobRecord]) -> bifrost_core::Result<()> {
    let file = RemoteJobsFile {
        version: 1,
        jobs: jobs.to_vec(),
    };
    let content = serde_json::to_string_pretty(&file)
        .map_err(|e| BifrostError::Config(format!("serialize remote jobs: {e}")))?;
    write_private_file_atomic(path, content.as_bytes())
}

fn remember_remote_job(record: RemoteJobRecord) -> bifrost_core::Result<()> {
    let path = remote_jobs_path();
    remember_remote_job_at(&path, record)
}

fn remember_remote_job_at(path: &Path, record: RemoteJobRecord) -> bifrost_core::Result<()> {
    let mut jobs = load_remote_jobs_from_path(path)?;
    jobs.retain(|existing| existing.call_id != record.call_id);
    jobs.push(record);
    jobs.sort_by_key(|job| std::cmp::Reverse(job.updated_at));
    save_remote_jobs_to_path(path, &jobs)
}

fn resolve_remote_job(call_id: &str) -> bifrost_core::Result<(String, String)> {
    let resolved = resolve_remote_job_full(call_id)?;
    Ok((resolved.relay_token, resolved.relay_url))
}

struct ResolvedRemoteJob {
    relay_token: String,
    relay_url: String,
    client_instance_id: Option<String>,
    call_nonce: Option<String>,
}

fn resolve_remote_job_full(call_id: &str) -> bifrost_core::Result<ResolvedRemoteJob> {
    let jobs = load_remote_jobs()?;
    let job = jobs
        .iter()
        .find(|job| job.call_id == call_id)
        .ok_or_else(|| {
            BifrostError::Config(format!(
                "no local remote job cache for call_id {call_id}; run `bifrost remote job list` to see known jobs, or start the task again with `bifrost remote exec --detach`"
            ))
        })?;
    let token = decrypt_local_secret(&job.relay_token_encrypted).and_then(|bytes| {
        String::from_utf8(bytes)
            .map_err(|e| BifrostError::Config(format!("decode cached relay token failed: {e}")))
    })?;
    Ok(ResolvedRemoteJob {
        relay_token: token,
        relay_url: job.relay_url.clone(),
        client_instance_id: job.client_instance_id.clone(),
        call_nonce: job.call_nonce.clone(),
    })
}

fn update_remote_job_status(
    call_id: &str,
    status: &str,
    exit_code: Option<i32>,
) -> bifrost_core::Result<()> {
    let path = remote_jobs_path();
    update_remote_job_status_at(&path, call_id, status, exit_code)
}

fn update_remote_job_status_at(
    path: &Path,
    call_id: &str,
    status: &str,
    exit_code: Option<i32>,
) -> bifrost_core::Result<()> {
    let mut jobs = load_remote_jobs_from_path(path)?;
    let Some(job) = jobs.iter_mut().find(|job| job.call_id == call_id) else {
        return Ok(());
    };
    job.status = status.to_string();
    job.exit_code = exit_code;
    job.updated_at = now_millis();
    save_remote_jobs_to_path(path, &jobs)
}

fn render_remote_job_list(jobs: &[RemoteJobRecord]) {
    if jobs.is_empty() {
        println!("No detached remote jobs remembered locally.");
        return;
    }
    println!(
        "{:<36} {:<10} {:<9} {:<18} COMMAND",
        "CALL_ID", "STATUS", "EXIT", "DEVICE"
    );
    for job in jobs {
        let exit = job
            .exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{:<36} {:<10} {:<9} {:<18} {}",
            truncate(&job.call_id, 36),
            truncate(&job.status, 10),
            truncate(&exit, 9),
            truncate(job.device_name.as_deref().unwrap_or("-"), 18),
            job.command_preview.as_deref().unwrap_or("-")
        );
    }
}

fn upsert_local_connection(connections: &mut Vec<LocalConnection>, new_conn: LocalConnection) {
    connections.retain(|existing| {
        !(existing.client_instance_id == new_conn.client_instance_id
            && existing.relay_url == new_conn.relay_url)
    });
    connections.push(new_conn);
}

fn resolve_local_connection(
    connections: &[LocalConnection],
    explicit_id: Option<&str>,
) -> bifrost_core::Result<LocalConnection> {
    resolve_local_connection_with_terminal(connections, explicit_id, std::io::stdin().is_terminal())
}

fn resolve_local_connection_with_terminal(
    connections: &[LocalConnection],
    explicit_id: Option<&str>,
    stdin_is_terminal: bool,
) -> bifrost_core::Result<LocalConnection> {
    if let Some(prefix) = explicit_id {
        let matches: Vec<&LocalConnection> = connections
            .iter()
            .filter(|c| saved_connection_selector_matches(c, prefix))
            .collect();

        match matches.len() {
            0 => {
                let detail = if connections.is_empty() {
                    "no saved connections are available".to_string()
                } else {
                    format!(
                        "available targets:\n{}\n→ Put --client-id after `remote`, before the subcommand.",
                        saved_connection_choices(connections)
                    )
                };
                return Err(BifrostError::Config(format!(
                    "no saved connection matching '{prefix}'. {detail}\n→ If this is a new target, run `bifrost remote conn up <pair-code>` first"
                )));
            }
            1 => {
                let conn = matches[0];
                if conn.client_instance_id != prefix {
                    debug!(prefix = %prefix, full_id = %conn.client_instance_id, "resolved short client id from local connections");
                }
                return Ok(conn.clone());
            }
            n => {
                if !stdin_is_terminal {
                    return Err(BifrostError::Config(format!(
                        "ambiguous remote target selector '{prefix}' matches {n} saved connections, please be more specific:\n{}",
                        saved_connection_choices(&matches.into_iter().cloned().collect::<Vec<_>>())
                    )));
                }

                let items: Vec<String> = matches
                    .iter()
                    .map(|c| {
                        let short_id = remote_client_short_id(&c.client_instance_id);
                        format!("{} ({short_id})", c.device_name)
                    })
                    .collect();

                let selection = Select::with_theme(&ColorfulTheme::default())
                    .with_prompt(format!(
                        "Prefix '{prefix}' matches {n} connections, select one"
                    ))
                    .items(&items)
                    .default(0)
                    .interact()
                    .map_err(|e| BifrostError::Io(std::io::Error::other(e)))?;

                return Ok(matches[selection].clone());
            }
        }
    }

    match connections.len() {
        0 => Err(BifrostError::Config(
            "no saved connection, please run `bifrost remote conn up <pair-code>` first"
                .to_string(),
        )),
        1 => {
            let conn = &connections[0];
            if should_print_remote_progress_banner(std::io::stdout().is_terminal()) {
                let short_id = &conn.client_instance_id[..conn.client_instance_id.len().min(12)];
                println!(
                    "{}",
                    format!(
                        "→ Using saved connection: {} ({short_id})",
                        conn.device_name
                    )
                    .dimmed()
                );
            }
            Ok(conn.clone())
        }
        n => {
            if !stdin_is_terminal {
                return Err(BifrostError::Config(multiple_connections_error(
                    connections,
                )));
            }

            let items: Vec<String> = connections
                .iter()
                .map(|c| {
                    let short_id = remote_client_short_id(&c.client_instance_id);
                    format!("{} ({short_id})", c.device_name)
                })
                .collect();

            let selection = Select::with_theme(&ColorfulTheme::default())
                .with_prompt(format!("Found {n} saved connections, select one"))
                .items(&items)
                .default(0)
                .interact()
                .map_err(|e| BifrostError::Io(std::io::Error::other(e)))?;

            Ok(connections[selection].clone())
        }
    }
}

#[derive(Debug, Clone)]
struct StoredTransportContext {
    caller_ephemeral_pub: String,
    client_ephemeral_pub: String,
    shared_secret_encrypted: String,
}

#[derive(Debug)]
struct PendingCallerTransport {
    private_key: agreement::EphemeralPrivateKey,
    caller_ephemeral_pub: String,
}

impl PendingCallerTransport {
    fn generate() -> bifrost_core::Result<Self> {
        let rng = SystemRandom::new();
        let private_key =
            agreement::EphemeralPrivateKey::generate(&X25519, &rng).map_err(|_| {
                BifrostError::Config("generate caller ephemeral key failed".to_string())
            })?;
        let caller_ephemeral_pub = base64::engine::general_purpose::STANDARD.encode(
            private_key
                .compute_public_key()
                .map_err(|_| {
                    BifrostError::Config("compute caller ephemeral public key failed".to_string())
                })?
                .as_ref(),
        );
        Ok(Self {
            private_key,
            caller_ephemeral_pub,
        })
    }

    fn finalize(self, client_ephemeral_pub: &str) -> bifrost_core::Result<StoredTransportContext> {
        let client_pub_raw = base64::engine::general_purpose::STANDARD
            .decode(client_ephemeral_pub)
            .map_err(|e| {
                BifrostError::Config(format!("decode client_ephemeral_pub from relay: {e}"))
            })?;

        let peer_public = UnparsedPublicKey::new(&X25519, client_pub_raw);
        let shared_secret =
            agreement::agree_ephemeral(self.private_key, &peer_public, |secret| secret.to_vec())
                .map_err(|_| {
                    BifrostError::Config(
                        "derive encrypted transport shared secret failed".to_string(),
                    )
                })?;

        Ok(StoredTransportContext {
            caller_ephemeral_pub: self.caller_ephemeral_pub,
            client_ephemeral_pub: client_ephemeral_pub.to_string(),
            shared_secret_encrypted: encrypt_local_secret(&shared_secret)?,
        })
    }
}

#[derive(Debug, Clone)]
struct OpenCallTransportContext {
    client_instance_id: String,
    caller_ephemeral_pub: String,
    client_ephemeral_pub: String,
    shared_secret: Vec<u8>,
    caller_long_term_fp: String,
    peer_binding_fp: String,
    caller_call_nonce: String,
}

impl OpenCallTransportContext {
    fn with_call_nonce(&self, call_nonce: &str) -> Self {
        let mut next = self.clone();
        next.caller_call_nonce = call_nonce.to_string();
        next
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum CommandKind {
    #[serde(rename = "query.readonly")]
    QueryReadonly,
    #[serde(rename = "shell.exec")]
    ShellExec,
    #[serde(rename = "file")]
    File,
    #[serde(rename = "power.mgmt")]
    PowerMgmt,
    #[serde(rename = "computer.use")]
    ComputerUse,
    #[serde(rename = "browser.use")]
    BrowserUse,
}

impl CommandKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::QueryReadonly => "query.readonly",
            Self::ShellExec => "shell.exec",
            Self::File => "file",
            Self::PowerMgmt => "power.mgmt",
            Self::ComputerUse => "computer.use",
            Self::BrowserUse => "browser.use",
        }
    }

    fn to_admin_kind(self) -> admin_types::CommandKind {
        match self {
            Self::QueryReadonly => admin_types::CommandKind::QueryReadonly,
            Self::ShellExec => admin_types::CommandKind::ShellExec,
            Self::File => admin_types::CommandKind::File,
            Self::PowerMgmt => admin_types::CommandKind::PowerMgmt,
            Self::ComputerUse => admin_types::CommandKind::ComputerUse,
            Self::BrowserUse => admin_types::CommandKind::BrowserUse,
        }
    }
}

type EncryptedPayload = AdminEncryptedPayload;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CommandEnvelope {
    kind: String,
    command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    args_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<CanonicalQueryCommand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exec_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    argv: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    login: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdin_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pty: Option<PtyRequestPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stream_mode: Option<FrameDeliveryMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EncryptedFramePayload {
    chunk: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CallerInputFramePayload {
    data_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EncryptedExitPayload {
    exit_code: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_frames: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stdout_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stderr_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr_digest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalSecretEnvelope {
    version: u32,
    nonce: String,
    ciphertext: String,
}

fn load_or_create_connections_key() -> bifrost_core::Result<[u8; 32]> {
    let shared = bifrost_storage::remote_dir::RemoteDir::from_env();
    let path = shared
        .as_ref()
        .map_or_else(bifrost_storage::data_dir, |dir| dir.path().to_owned())
        .join(CONNECTIONS_KEY_FILE);
    if path.try_exists()? {
        let encoded = std::fs::read_to_string(&path).map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "read {}: {e}",
                path.display()
            )))
        })?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|e| BifrostError::Config(format!("parse {}: {e}", path.display())))?;
        let key: [u8; 32] = raw.try_into().map_err(|_| {
            BifrostError::Config(format!("{} must contain a 32-byte key", path.display()))
        })?;
        return Ok(key);
    }

    if let Some(parent) = path.parent().filter(|_| shared.is_none()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "mkdir {}: {e}",
                parent.display()
            )))
        })?;
        // The data dir holds the transport master key; restrict it to the
        // owner on Unix. Best-effort: log a warning on failure.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            {
                tracing::warn!(
                    "failed to set 0700 permissions on {}: {e}",
                    parent.display()
                );
            }
        }
    }

    let mut key = [0u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| BifrostError::Config("generate local transport key failed".to_string()))?;
    persist_or_load_private_key_32(&path, key)
}

fn encrypt_local_secret(plaintext: &[u8]) -> bifrost_core::Result<String> {
    let key_bytes = load_or_create_connections_key()?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes).map_err(|_| {
        BifrostError::Config("initialize local transport secret encryption failed".to_string())
    })?;
    let key = LessSafeKey::new(unbound);
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| BifrostError::Config("generate local transport nonce failed".to_string()))?;
    let mut ciphertext = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::empty(),
        &mut ciphertext,
    )
    .map_err(|_| BifrostError::Config("encrypt local transport secret failed".to_string()))?;

    serde_json::to_string(&LocalSecretEnvelope {
        version: LOCAL_SECRET_FORMAT_VERSION,
        nonce: base64::engine::general_purpose::STANDARD.encode(nonce),
        ciphertext: base64::engine::general_purpose::STANDARD.encode(ciphertext),
    })
    .map_err(|e| BifrostError::Config(format!("serialize local transport secret failed: {e}")))
}

fn decrypt_local_secret(encoded: &str) -> bifrost_core::Result<Vec<u8>> {
    let envelope: LocalSecretEnvelope = serde_json::from_str(encoded)
        .map_err(|e| BifrostError::Config(format!("parse local transport secret failed: {e}")))?;
    if envelope.version != LOCAL_SECRET_FORMAT_VERSION {
        return Err(BifrostError::Config(format!(
            "unsupported local transport secret version: {}",
            envelope.version
        )));
    }

    let key_bytes = load_or_create_connections_key()?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes).map_err(|_| {
        BifrostError::Config("initialize local transport secret decryption failed".to_string())
    })?;
    let key = LessSafeKey::new(unbound);
    let nonce_raw = base64::engine::general_purpose::STANDARD
        .decode(envelope.nonce)
        .map_err(|e| BifrostError::Config(format!("decode local transport nonce failed: {e}")))?;
    let nonce: [u8; NONCE_LEN] = nonce_raw
        .try_into()
        .map_err(|_| BifrostError::Config("local transport nonce must be 12 bytes".to_string()))?;
    let mut ciphertext = base64::engine::general_purpose::STANDARD
        .decode(envelope.ciphertext)
        .map_err(|e| {
            BifrostError::Config(format!("decode local transport ciphertext failed: {e}"))
        })?;
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| BifrostError::Config("decrypt local transport secret failed".to_string()))?;
    Ok(plaintext.to_vec())
}

fn encrypt_grant_session_token(token: &str) -> bifrost_core::Result<String> {
    encrypt_local_secret(token.as_bytes())
}

fn decrypt_grant_session_token(conn: &LocalConnection) -> bifrost_core::Result<String> {
    let encoded = conn.grant_session_token.as_deref().ok_or_else(|| {
        BifrostError::Config(
            "saved connection is missing grant_session_token; reconnect to refresh authorization"
                .to_string(),
        )
    })?;
    let decrypted = decrypt_local_secret(encoded)?;
    String::from_utf8(decrypted).map_err(|e| {
        BifrostError::Config(format!(
            "decrypt saved grant_session_token as utf-8 failed: {e}"
        ))
    })
}

fn store_grant_session_token(conn: &mut LocalConnection, token: &str) -> bifrost_core::Result<()> {
    conn.grant_session_token = Some(encrypt_grant_session_token(token)?);
    Ok(())
}

fn merge_transport_context(
    conn: &LocalConnection,
    grant: &GrantInfo,
) -> bifrost_core::Result<OpenCallTransportContext> {
    if conn.transport_context_version != Some(TRANSPORT_CONTEXT_VERSION) {
        return Err(BifrostError::Config(format!(
            "saved connection uses legacy E2EE transport version ({:?}, required v{TRANSPORT_CONTEXT_VERSION}); run `bifrost remote conn up` to re-authorize",
            conn.transport_context_version
        )));
    }
    let caller_ephemeral_pub = conn
        .caller_ephemeral_pub
        .clone()
        .or_else(|| grant.caller_ephemeral_pub.clone())
        .ok_or_else(|| {
            BifrostError::Config(
                "saved connection is missing caller_ephemeral_pub; reconnect to refresh encrypted transport context".to_string(),
            )
        })?;
    let client_ephemeral_pub = conn
        .client_ephemeral_pub
        .clone()
        .or_else(|| grant.client_ephemeral_pub.clone())
        .ok_or_else(|| {
            BifrostError::Config(
                "saved connection is missing client_ephemeral_pub; reconnect to refresh encrypted transport context".to_string(),
            )
        })?;
    let shared_secret_encrypted = conn.shared_secret_encrypted.clone().ok_or_else(|| {
        BifrostError::Config(
            "saved connection is missing encrypted transport secret; reconnect to refresh encrypted transport context".to_string(),
        )
    })?;

    if let Some(grant_caller_pub) = &grant.caller_ephemeral_pub {
        if grant_caller_pub != &caller_ephemeral_pub {
            return Err(BifrostError::Config(
                "relay grant caller_ephemeral_pub does not match saved encrypted transport context; reconnect required".to_string(),
            ));
        }
    }
    if let Some(grant_client_pub) = &grant.client_ephemeral_pub {
        if grant_client_pub != &client_ephemeral_pub {
            return Err(BifrostError::Config(
                "relay grant client_ephemeral_pub does not match saved encrypted transport context; reconnect required".to_string(),
            ));
        }
    }

    Ok(OpenCallTransportContext {
        client_instance_id: conn.client_instance_id.clone(),
        caller_ephemeral_pub,
        client_ephemeral_pub,
        shared_secret: decrypt_local_secret(&shared_secret_encrypted)?,
        caller_long_term_fp: conn.caller_long_term_fp.clone().unwrap_or_default(),
        peer_binding_fp: conn.peer_binding_fp.clone().unwrap_or_default(),
        caller_call_nonce: String::new(),
    })
}

fn conn_missing_scopes(conn: &LocalConnection) -> bool {
    conn.grant_scope.is_none()
        || conn.file_access.is_none()
        || conn.computer_use.is_none()
        || conn.browser_use.is_none()
}

fn apply_grant_summary_scopes(conn: &mut LocalConnection, summary: &GrantSummary) {
    if let Some(scope) = summary
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conn.grant_scope = Some(scope.to_string());
    }
    if let Some(fa) = summary
        .file_access
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conn.file_access = Some(fa.to_string());
    }
    if let Some(cu) = summary
        .computer_use
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conn.computer_use = Some(cu.to_string());
    }
    if let Some(bu) = summary
        .browser_use
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conn.browser_use = Some(bu.to_string());
    }
}

fn remote_device_scopes_json(
    conn: &LocalConnection,
    summary: Option<&GrantSummary>,
) -> serde_json::Value {
    let grant_scope = summary
        .and_then(|s| s.scope.as_deref())
        .or(conn.grant_scope.as_deref())
        .unwrap_or("unknown");
    let file_access = summary
        .and_then(|s| s.file_access.as_deref())
        .or(conn.file_access.as_deref())
        .unwrap_or("unknown");
    let computer_use = summary
        .and_then(|s| s.computer_use.as_deref())
        .or(conn.computer_use.as_deref())
        .unwrap_or("unknown");
    let browser_use = summary
        .and_then(|s| s.browser_use.as_deref())
        .or(conn.browser_use.as_deref())
        .unwrap_or("unknown");
    serde_json::json!({
        "grant_scope": grant_scope,
        "file_access": file_access,
        "computer_use": computer_use,
        "browser_use": browser_use,
    })
}

fn reconcile_reusable_grant_for_transport(
    conn: &mut LocalConnection,
    grant: GrantInfo,
) -> bifrost_core::Result<GrantInfo> {
    let grant_id_changed =
        !grant.grant_id.is_empty() && !conn.grant_id.is_empty() && grant.grant_id != conn.grant_id;
    if grant_id_changed {
        let saved_caller_pub = conn.caller_ephemeral_pub.as_deref().unwrap_or_default();
        let saved_client_pub = conn.client_ephemeral_pub.as_deref().unwrap_or_default();
        let relay_caller_pub = grant
            .caller_ephemeral_pub
            .as_deref()
            .unwrap_or(saved_caller_pub);
        let relay_client_pub = grant
            .client_ephemeral_pub
            .as_deref()
            .unwrap_or(saved_client_pub);

        if !saved_caller_pub.is_empty()
            && !relay_caller_pub.is_empty()
            && relay_caller_pub != saved_caller_pub
        {
            return Err(BifrostError::Config(
                "saved connection transport no longer matches relay reusable authorization; reconnect required"
                    .to_string(),
            ));
        }

        if !saved_client_pub.is_empty()
            && !relay_client_pub.is_empty()
            && relay_client_pub != saved_client_pub
        {
            return Err(BifrostError::Config(
                "saved connection transport no longer matches relay reusable authorization; reconnect required"
                    .to_string(),
            ));
        }
    }

    if let Some(token) = &grant.grant_session_token {
        store_grant_session_token(conn, token)?;
    }
    if let Some(expires_at) = &grant.expires_at {
        conn.grant_session_expires_at = Some(expires_at.clone());
    }
    if let Some(summary) = &grant.grant_summary {
        apply_grant_summary_scopes(conn, summary);
    }
    if grant.caller_ephemeral_pub.is_some() {
        conn.caller_ephemeral_pub = grant.caller_ephemeral_pub.clone();
    }
    if grant.client_ephemeral_pub.is_some() {
        conn.client_ephemeral_pub = grant.client_ephemeral_pub.clone();
    }
    if grant.shared_secret_encrypted.is_some() {
        conn.shared_secret_encrypted = grant.shared_secret_encrypted.clone();
    }
    if !grant_id_changed {
        return Ok(grant);
    }

    warn!(
        saved_grant_id = %conn.grant_id,
        relay_grant_id = %grant.grant_id,
        "relay returned a newer reusable grant with the same encrypted transport; updating saved grant_id"
    );
    conn.grant_id = grant.grant_id.clone();
    if grant.caller_ephemeral_pub.is_some() {
        conn.caller_ephemeral_pub = grant.caller_ephemeral_pub.clone();
    }
    if grant.client_ephemeral_pub.is_some() {
        conn.client_ephemeral_pub = grant.client_ephemeral_pub.clone();
    }
    Ok(grant)
}

fn local_grant_from_saved_session(conn: &LocalConnection) -> Option<GrantInfo> {
    if conn.grant_session_token.is_none()
        || conn.caller_ephemeral_pub.is_none()
        || conn.client_ephemeral_pub.is_none()
        || conn.shared_secret_encrypted.is_none()
    {
        return None;
    }

    Some(GrantInfo {
        grant_id: conn.grant_id.clone(),
        status: "active".to_string(),
        grant_session_token: None,
        expires_at: conn.grant_session_expires_at.clone(),
        grant_summary: None,
        caller_ephemeral_pub: conn.caller_ephemeral_pub.clone(),
        client_ephemeral_pub: conn.client_ephemeral_pub.clone(),
        shared_secret_encrypted: conn.shared_secret_encrypted.clone(),
    })
}

fn grant_session_needs_refresh(conn: &LocalConnection) -> bool {
    if conn.grant_session_token.is_none() {
        return true;
    }
    let Some(expires_at) = conn.grant_session_expires_at.as_deref() else {
        return true;
    };
    let Ok(expires_at) = chrono::DateTime::parse_from_rfc3339(expires_at) else {
        return true;
    };
    expires_at.timestamp() <= chrono::Utc::now().timestamp() + GRANT_SESSION_REFRESH_SKEW_SECS
}

fn is_grant_scope_mismatch_error(err: &BifrostError) -> bool {
    matches!(err, BifrostError::Network(msg)
        if msg.contains("open_call failed with status 403")
            && msg.contains("grant_scope_mismatch"))
}

fn is_grant_session_token_invalid_error(err: &BifrostError) -> bool {
    matches!(err, BifrostError::Network(msg)
        if msg.contains("open_call failed with status 401")
            && (msg.contains("grant_session_token_invalid")
                || msg.contains("invalid or expired grant_session_token")))
}

fn is_stale_remote_grant_error(err: &BifrostError) -> bool {
    if is_grant_session_token_invalid_error(err) {
        return true;
    }
    let BifrostError::Network(msg) = err else {
        return false;
    };
    if !(msg.contains("open_call failed with status 403")
        || msg.contains("open_call error code")
        || msg.contains("find_reusable_grant error code"))
    {
        return false;
    }
    msg.contains("grant_not_active")
        || msg.contains("grant_revoked")
        || msg.contains("grant_missing_shared_secret")
        || msg.contains("grant_not_found")
}

fn is_stale_grant_crypto_error_msg(message: &str) -> bool {
    message.contains("missing grant shared secret")
        || message.contains("not found locally; re-authorization required")
}

fn is_stale_grant_crypto_error(result: &CallResult) -> bool {
    if let Some(ref stderr) = result.stderr {
        return is_stale_grant_crypto_error_msg(stderr);
    }
    false
}

fn remove_matching_local_connection(
    connections: &mut Vec<LocalConnection>,
    stale: &LocalConnection,
) -> bool {
    let before = connections.len();
    connections.retain(|c| {
        !(c.client_instance_id == stale.client_instance_id && c.relay_url == stale.relay_url)
    });
    connections.len() != before
}

fn remove_stale_local_connection(
    connections: &mut Vec<LocalConnection>,
    stale: &LocalConnection,
) -> bifrost_core::Result<bool> {
    let removed = remove_saved_connections(&[stale])?;
    remove_matching_local_connection(connections, stale);
    Ok(removed)
}

fn stale_remote_grant_error(conn: &LocalConnection) -> BifrostError {
    let conn_label = if conn.device_name.is_empty() {
        &conn.client_instance_id
    } else {
        &conn.device_name
    };
    BifrostError::Config(format!(
        "authorization for '{conn_label}' expired or was revoked; local stale connection removed. Run `bifrost remote conn up <pair-code>` to re-connect."
    ))
}

fn shell_scope_upgrade_error(conn: &LocalConnection) -> BifrostError {
    if conn.auth_method.as_deref() == Some("ssh_publickey")
        && conn.ssh_key_source.is_some()
        && conn.device_code.is_some()
    {
        return BifrostError::Config(
            "saved remote authorization does not allow shell.exec. Ask the target device to raise this grant with `bifrost setting grant update --level shell` or `--level full`."
                .to_string(),
        );
    }

    BifrostError::Config(
        "saved remote authorization is read-only and does not allow shell.exec. Run `bifrost remote conn up <pair-code>` again and approve shell access on the remote device."
            .to_string(),
    )
}

fn resolve_command_stream_mode(command: &BuiltRemoteCommand, detached: bool) -> FrameDeliveryMode {
    let streaming_enabled = command
        .streaming_prefs
        .as_ref()
        .map(|prefs| prefs.is_streaming())
        .unwrap_or(false);
    if streaming_enabled || detached {
        FrameDeliveryMode::StreamOnly
    } else {
        FrameDeliveryMode::FrameOnly
    }
}

fn encrypt_remote_command(
    call_id: &str,
    command: &BuiltRemoteCommand,
    grant_id: &str,
    transport: &OpenCallTransportContext,
) -> bifrost_core::Result<EncryptedPayload> {
    encrypt_remote_command_with_stream_mode(
        call_id,
        command,
        grant_id,
        transport,
        resolve_command_stream_mode(command, false),
    )
}

fn encrypt_remote_command_with_stream_mode(
    call_id: &str,
    command: &BuiltRemoteCommand,
    _grant_id: &str,
    transport: &OpenCallTransportContext,
    stream_mode: FrameDeliveryMode,
) -> bifrost_core::Result<EncryptedPayload> {
    let command_kind = command.kind;
    let shell_exec = command.shell_exec.as_ref();
    let envelope = CommandEnvelope {
        kind: command_kind.as_str().to_string(),
        command: command.command.as_deref().unwrap_or_default().to_string(),
        args_json: command.args_json.clone(),
        query: command.query.clone(),
        exec_mode: shell_exec.map(|payload| payload.exec_mode.clone()),
        argv: shell_exec.and_then(|payload| payload.argv.clone()),
        command_text: shell_exec.and_then(|payload| payload.command_text.clone()),
        cwd: shell_exec.and_then(|payload| payload.cwd.clone()),
        env: shell_exec.and_then(|payload| payload.env.clone()),
        timeout_ms: shell_exec.and_then(|payload| payload.timeout_ms),
        login: shell_exec.map(|payload| payload.login).unwrap_or(false),
        stdin_mode: shell_exec.and_then(|payload| payload.stdin_mode.clone()),
        pty: shell_exec.and_then(|payload| payload.pty.clone()),
        output_mode: shell_exec.and_then(|payload| payload.output_mode.clone()),
        stream_mode: Some(stream_mode),
    };
    encrypt_open_call_command_v3(
        &envelope,
        &transport.shared_secret,
        &transport.caller_ephemeral_pub,
        &transport.client_ephemeral_pub,
        &transport.client_instance_id,
        command_kind.to_admin_kind(),
        call_id,
        &transport.caller_long_term_fp,
        &transport.peer_binding_fp,
        now_millis(),
    )
}

fn decrypt_frame_chunk(
    transport: &OpenCallTransportContext,
    call_id: &str,
    envelope: &Value,
) -> bifrost_core::Result<(u64, String)> {
    let parsed: AdminEncryptedEnvelope = serde_json::from_value(envelope.clone())
        .map_err(|e| BifrostError::Config(format!("invalid encrypted frame envelope JSON: {e}")))?;
    if parsed.direction != FrameDirection::ClientToCaller {
        return Err(BifrostError::Config(
            "encrypted frame direction must be client_to_caller".to_string(),
        ));
    }
    if parsed.call_id != call_id {
        return Err(BifrostError::Config(
            "encrypted frame call_id does not match active call".to_string(),
        ));
    }
    if parsed.seq == 0 {
        return Err(BifrostError::Config(
            "encrypted stdout frame seq must be >= 1".to_string(),
        ));
    }
    if parsed.nonce.is_empty() || parsed.tag.is_empty() {
        return Err(BifrostError::Config(
            "encrypted frame missing nonce or authentication tag; refusing plaintext downgrade"
                .to_string(),
        ));
    }

    let subkey = derive_call_subkey_v3(
        &transport.shared_secret,
        call_id,
        &transport.caller_call_nonce,
        &transport.caller_ephemeral_pub,
        &transport.client_ephemeral_pub,
        &transport.caller_long_term_fp,
        &transport.peer_binding_fp,
        CallSubkeyPurpose::ClientToCallerStdout,
    )?;
    let expected_aad = build_call_frame_aad_v3(
        call_id,
        parsed.seq,
        FrameDirection::ClientToCaller,
        "stdout",
    );
    let payload = AdminEncryptedPayload {
        version: parsed.version,
        nonce: parsed.nonce,
        ciphertext: parsed.ciphertext,
        tag: parsed.tag,
        aad: parsed.aad,
    };
    let frame: EncryptedFramePayload = decrypt_call_payload_v3(&payload, &subkey, &expected_aad)?;
    Ok((parsed.seq, frame.chunk))
}

fn decrypt_stream_frame_envelope(
    transport: &OpenCallTransportContext,
    call_id: &str,
    sse_data: &str,
) -> bifrost_core::Result<StreamFrame> {
    let outer: Value = serde_json::from_str(sse_data)
        .map_err(|e| BifrostError::Config(format!("invalid stream_frame SSE payload JSON: {e}")))?;
    let frame_json = outer
        .get("frame_json")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BifrostError::Config(
                "stream_frame SSE event missing encrypted frame_json; refusing plaintext"
                    .to_string(),
            )
        })?;
    let parsed: AdminEncryptedEnvelope = serde_json::from_str(frame_json).map_err(|_| {
        BifrostError::Config(
            "stream_frame payload is not a valid E2EE v3 EncryptedEnvelope; refusing plaintext"
                .to_string(),
        )
    })?;
    if parsed.direction != FrameDirection::ClientToCaller {
        return Err(BifrostError::Config(
            "encrypted stream_frame direction must be client_to_caller".to_string(),
        ));
    }
    if parsed.call_id != call_id {
        return Err(BifrostError::Config(
            "encrypted stream_frame call_id does not match active call".to_string(),
        ));
    }
    let frame_type = if parsed.seq == 0 {
        "stream_done"
    } else {
        "stream_frame"
    };
    let expected_aad = build_call_frame_aad_v3(
        call_id,
        parsed.seq,
        FrameDirection::ClientToCaller,
        frame_type,
    );
    let subkey = derive_call_subkey_v3(
        &transport.shared_secret,
        call_id,
        &transport.caller_call_nonce,
        &transport.caller_ephemeral_pub,
        &transport.client_ephemeral_pub,
        &transport.caller_long_term_fp,
        &transport.peer_binding_fp,
        CallSubkeyPurpose::ClientToCallerStreamFrame,
    )?;
    let payload = AdminEncryptedPayload {
        version: parsed.version,
        nonce: parsed.nonce,
        ciphertext: parsed.ciphertext,
        tag: parsed.tag,
        aad: parsed.aad,
    };
    decrypt_call_payload_v3::<StreamFrame>(&payload, &subkey, &expected_aad)
}

fn encrypt_caller_input_frame(
    transport: &OpenCallTransportContext,
    call_id: &str,
    seq: u64,
    bytes: &[u8],
) -> bifrost_core::Result<String> {
    let subkey = derive_call_subkey_v3(
        &transport.shared_secret,
        call_id,
        &transport.caller_call_nonce,
        &transport.caller_ephemeral_pub,
        &transport.client_ephemeral_pub,
        &transport.caller_long_term_fp,
        &transport.peer_binding_fp,
        CallSubkeyPurpose::CallerToClientStdin,
    )?;
    let aad = build_call_frame_aad_v3(call_id, seq, FrameDirection::CallerToClient, "stdin");
    let payload = encrypt_call_payload_v3(
        &CallerInputFramePayload {
            data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
        },
        &subkey,
        &aad,
    )?;
    serde_json::to_string(&AdminEncryptedEnvelope {
        version: payload.version,
        call_id: call_id.to_string(),
        seq,
        direction: FrameDirection::CallerToClient,
        nonce: payload.nonce,
        ciphertext: payload.ciphertext,
        tag: payload.tag,
        aad: payload.aad,
    })
    .map_err(|e| BifrostError::Config(format!("serialize caller input envelope failed: {e}")))
}

fn decrypt_exit_payload(
    transport: &OpenCallTransportContext,
    call_id: &str,
    payload: &EncryptedPayload,
) -> bifrost_core::Result<EncryptedExitPayload> {
    let subkey = derive_call_subkey_v3(
        &transport.shared_secret,
        call_id,
        &transport.caller_call_nonce,
        &transport.caller_ephemeral_pub,
        &transport.client_ephemeral_pub,
        &transport.caller_long_term_fp,
        &transport.peer_binding_fp,
        CallSubkeyPurpose::ClientToCallerExit,
    )?;
    let expected_aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
    decrypt_call_payload_v3(payload, &subkey, &expected_aad)
}

pub fn handle_remote_command(opts: RemoteOptions) -> bifrost_core::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| BifrostError::Config(format!("failed to build tokio runtime: {e}")))?;

    rt.block_on(async_handle_remote_command(opts))
}

async fn async_handle_remote_command(opts: RemoteOptions) -> bifrost_core::Result<()> {
    match &opts.action {
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Setup(args)) => {
            return crate::commands::remote_automation::handle_remote_setup(args).await;
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Doctor(args)) => {
            return crate::commands::remote_automation::handle_remote_doctor(args).await;
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(args)) => {
            return crate::commands::remote_mcp::run_mcp_stdio_server(args, Some(&opts)).await;
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::BrowserHost(args)) => {
            return crate::commands::remote_automation::handle_browser_host(args).await;
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Computer(args))
            if args.local =>
        {
            return crate::commands::remote_automation::handle_local_computer(args).await;
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Browser(args))
            if args.local =>
        {
            return crate::commands::remote_automation::handle_local_browser(args).await;
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Repl(args))
            if args.local =>
        {
            return crate::commands::remote_automation::handle_local_repl(args).await;
        }
        _ => {}
    }

    let caller = CallerRelayClient::try_new(&opts.relay_url, opts.allow_insecure_http)?;
    let caller_identity = load_or_create_caller_identity()?;

    if let RemoteCommands::Conn {
        action:
            RemoteConnCommands::Up {
                pair_code,
                ssh_key,
                device_code,
                label,
            },
    } = &opts.action
    {
        let caller_info = build_caller_info(&caller_identity, label.clone());
        if let Some(ssh_key) = ssh_key {
            return handle_connect_with_ssh(
                &caller,
                ssh_key,
                device_code.as_deref(),
                &caller_info,
                &caller_identity,
                &opts.relay_url,
            )
            .await;
        }

        let pair_code = pair_code.as_deref().ok_or_else(|| {
            BifrostError::Config(
                "either <pair_code> or --ssh-key is required for `bifrost remote conn up`"
                    .to_string(),
            )
        })?;
        return handle_connect(
            &caller,
            pair_code,
            &caller_info,
            &caller_identity,
            &opts.relay_url,
        )
        .await;
    }

    let mut connections = load_connections()?;

    if let RemoteCommands::Conn {
        action: RemoteConnCommands::Down { all, grant_id },
    } = &opts.action
    {
        return handle_disconnect(
            &caller,
            &connections,
            &caller_identity,
            opts.client_id.as_deref(),
            *all,
            grant_id.as_deref(),
        )
        .await;
    }

    if let RemoteCommands::Job { action } = &opts.action {
        return handle_remote_job_command(
            &caller,
            action,
            &opts.relay_url,
            opts.allow_insecure_http,
            &connections,
        )
        .await;
    }

    let mut conn = resolve_local_connection(&connections, opts.client_id.as_deref())?;
    if let RemoteCommands::Exec(exec_args) = &opts.action {
        if let Err(msg) = validate_remote_command_exec_flags(exec_args) {
            return Err(BifrostError::Config(msg));
        }
    }
    let is_file_transfer = matches!(
        &opts.action,
        RemoteCommands::File { action }
            if matches!(
                action.as_ref(),
                RemoteFileCommands::Upload { .. } | RemoteFileCommands::Download { .. }
            )
    );
    let mut command = if matches!(&opts.action, RemoteCommands::Run(_)) || is_file_transfer {
        None
    } else {
        Some(build_remote_command_checked(&opts.action)?)
    };

    if let Some(query) = command.as_ref().and_then(|built| built.query.as_ref()) {
        crate::operation::check(
            crate::operation::caller(),
            bifrost_command::operation::query_operation(query),
        )
        .map_err(BifrostError::Config)?;
    }
    let grant = if !grant_session_needs_refresh(&conn) {
        local_grant_from_saved_session(&conn)
    } else {
        debug!("saved v5 grant session is expired or near expiry; refreshing before open_call");
        None
    };
    let grant = if let Some(local_grant) = grant {
        debug!("using saved v5 grant session");
        local_grant
    } else {
        let grant = caller
            .find_reusable_grant(&conn.client_instance_id, &caller_identity, Some(&conn))
            .await?;

        match grant {
            Some(g) => g,
            None => {
                let conn_label = if conn.device_name.is_empty() {
                    &conn.client_instance_id
                } else {
                    &conn.device_name
                };
                eprintln!(
                    "{}",
                    format!(
                        "✗ Authorization for '{}' expired or revoked on the relay.",
                        conn_label
                    )
                    .bright_red()
                );
                if let Err(error) = remove_saved_connections(&[&conn]) {
                    warn!(error = %error, "failed to remove stale connection");
                } else {
                    eprintln!(
                        "  {} Stale connection removed from local cache.",
                        "→".bright_yellow()
                    );
                }
                eprintln!(
                    "  {} Run `bifrost remote conn up <pair-code>` to re-authorize.",
                    "→".bright_yellow()
                );
                std::process::exit(1);
            }
        }
    };

    let grant = reconcile_reusable_grant_for_transport(&mut conn, grant)?;
    persist_connection_if_changed(&mut connections, &conn)?;

    debug!("found reusable v5 grant session");
    if should_print_remote_progress_banner(std::io::stdout().is_terminal()) {
        println!(
            "{}",
            format!(
                "✓ Using authorization for {}",
                remote_client_short_id(&conn.client_instance_id)
            )
            .bright_green()
        );
    }

    let transport = merge_transport_context(&conn, &grant)?;
    if let Some(prefs) = command
        .as_ref()
        .and_then(|command| command.streaming_prefs.as_ref())
    {
        if let Err(msg) = validate_streaming_prefs(prefs) {
            return Err(BifrostError::Config(msg));
        }
        if let (Some(resume_id), Some(resume_token)) = (
            prefs.resume_call_id.as_ref(),
            prefs.resume_relay_token.as_ref(),
        ) {
            debug!(call_id = %resume_id, "resume-call-id bypass: skipping open_call and rejoining existing call");
            if should_print_remote_progress_banner(std::io::stdout().is_terminal()) {
                println!(
                    "{}",
                    format!(
                        "→ Rejoining existing remote call (call_id: {})...",
                        &resume_id[..resume_id.len().min(8)]
                    )
                    .dimmed()
                );
            }
            let resume_call_nonce = resolve_remote_job_full(resume_id)
                .ok()
                .and_then(|job| job.call_nonce)
                .unwrap_or_else(|| resume_id.clone());
            let resume_transport = transport.with_call_nonce(&resume_call_nonce);
            let stream_result = tokio::select! {
                result = run_streaming_dispatch(
                    &caller,
                    resume_id,
                    resume_token,
                    &resume_transport,
                    prefs,
                ) => result?,
                _ = wait_for_remote_call_cancel_signal() => {
                    eprintln!("{}", "→ Cancellation requested, notifying remote device...".bright_yellow());
                    let _ = caller
                        .cancel_call(resume_id, resume_token)
                        .await;
                    synthesized_cancelled_result()
                }
            };
            if stream_result.exit_code != 0 {
                std::process::exit(stream_result.exit_code);
            }
            return Ok(());
        }
    }
    if let RemoteCommands::File { action } = &opts.action {
        if matches!(
            action.as_ref(),
            RemoteFileCommands::Upload { .. } | RemoteFileCommands::Download { .. }
        ) {
            return transfer::handle_remote_file_transfer(
                &caller,
                &conn,
                &grant,
                &caller_identity,
                &transport,
                action.as_ref(),
            )
            .await;
        }
    }
    let mut remote_run_cleanup: Option<(String, Option<String>)> = None;
    if let RemoteCommands::Run(run_args) = &opts.action {
        let remote_script_path = prepare_remote_run_script(
            &caller,
            &conn,
            &grant,
            &caller_identity,
            &transport,
            run_args,
        )
        .await?;
        if should_print_remote_progress_banner(std::io::stdout().is_terminal()) {
            println!(
                "{}",
                format!("→ Uploaded script to {remote_script_path}").dimmed()
            );
        }
        if run_args.detach {
            eprintln!(
                "  {} Detached `remote run` keeps the uploaded script for inspection: {}",
                "→".bright_yellow(),
                remote_script_path
            );
        } else if !run_args.keep {
            remote_run_cleanup = Some((remote_script_path.clone(), run_args.cwd.clone()));
        }
        command = Some(build_remote_run_shell_exec_command(
            run_args,
            remote_script_path,
        ));
    }
    let command = command.expect("remote command should be built before open_call");
    let should_detach = match &opts.action {
        RemoteCommands::Exec(exec_args) => exec_args.detach,
        RemoteCommands::Run(run_args) => run_args.detach,
        _ => false,
    };
    let active_grant_id = grant.grant_id.clone();
    let call_id = uuid::Uuid::new_v4().to_string();
    let call_transport = transport.with_call_nonce(&call_id);
    let command_summary = build_open_call_command_summary(&command);
    let stream_mode = resolve_command_stream_mode(&command, should_detach);
    let command_encrypted = encrypt_remote_command_with_stream_mode(
        &call_id,
        &command,
        &active_grant_id,
        &call_transport,
        stream_mode,
    )?;
    let open_request = OpenCallRequest {
        call_id: call_id.clone(),
        client_instance_id: conn.client_instance_id.clone(),
        command_summary: command_summary.clone(),
        command_kind: command.kind,
        command_encrypted,
        pty_enabled: command
            .shell_exec
            .as_ref()
            .and_then(|payload| payload.pty.as_ref())
            .map(|pty| pty.enabled),
    };
    let mut grant_session_token = decrypt_grant_session_token(&conn)?;

    let mut call_result = caller
        .open_call(&open_request, &grant_session_token, &caller_identity)
        .await;
    if let Err(err) = &call_result {
        if is_grant_session_token_invalid_error(err) {
            debug!(
                "saved v5 grant session token was rejected; refreshing and retrying open_call once"
            );
            let refreshed = caller
                .find_reusable_grant(&conn.client_instance_id, &caller_identity, Some(&conn))
                .await?;
            if let Some(refreshed) = refreshed {
                let refreshed_grant = reconcile_reusable_grant_for_transport(&mut conn, refreshed)?;
                persist_connection_if_changed(&mut connections, &conn)?;
                grant_session_token = decrypt_grant_session_token(&conn)?;
                call_result = caller
                    .open_call(&open_request, &grant_session_token, &caller_identity)
                    .await;
                if call_result.is_ok() {
                    debug!(
                        grant_id = %refreshed_grant.grant_id,
                        "open_call succeeded after refreshing v5 grant session token"
                    );
                }
            }
        }
    }

    let call_result = match call_result {
        Ok(result) => result,
        Err(err)
            if command.kind == CommandKind::ShellExec && is_grant_scope_mismatch_error(&err) =>
        {
            return Err(shell_scope_upgrade_error(&conn));
        }
        Err(err) if is_stale_remote_grant_error(&err) => {
            match remove_stale_local_connection(&mut connections, &conn) {
                Ok(true) => eprintln!(
                    "  {} Stale connection removed from local cache.",
                    "→".bright_yellow()
                ),
                Ok(false) => {}
                Err(error) => warn!(error = %error, "failed to remove stale connection"),
            }
            return Err(stale_remote_grant_error(&conn));
        }
        Err(err) => return Err(err),
    };

    debug!(call_id = %call_result.call_id, grant_id = %active_grant_id, "call opened, subscribing to events");
    if should_detach {
        let now = now_millis();
        remember_remote_job(RemoteJobRecord {
            call_id: call_result.call_id.clone(),
            relay_token_encrypted: encrypt_local_secret(call_result.relay_token.as_bytes())?,
            relay_url: opts.relay_url.clone(),
            client_instance_id: Some(conn.client_instance_id.clone()),
            device_name: Some(conn.device_name.clone()),
            command_preview: Some(command_summary.command_preview.clone()),
            status: "running".to_string(),
            exit_code: None,
            call_nonce: Some(call_id.clone()),
            created_at: now,
            updated_at: now,
        })?;
        println!("Detached remote job started");
        println!("call_id={}", call_result.call_id);
        println!("watch: bifrost remote job watch {}", call_result.call_id);
        return Ok(());
    }
    if should_print_remote_progress_banner(std::io::stdout().is_terminal()) {
        println!("{}", "→ Executing command on remote device...".dimmed());
    }

    let streaming_enabled = command
        .streaming_prefs
        .as_ref()
        .map(|p| p.is_streaming())
        .unwrap_or(false);

    if streaming_enabled {
        let prefs = command
            .streaming_prefs
            .as_ref()
            .expect("streaming_prefs present when streaming_enabled");
        let stdin_forwarder = prefs.stdin.then(|| {
            spawn_remote_stdin_forwarder(
                Arc::new(caller.clone()),
                call_result.call_id.clone(),
                call_result.relay_token.clone(),
                call_transport.clone(),
                prefs.interactive,
            )
        });
        let stream_result = tokio::select! {
            result = run_streaming_dispatch(
                &caller,
                &call_result.call_id,
                &call_result.relay_token,
                &call_transport,
                prefs,
            ) => result?,
            _ = wait_for_remote_call_cancel_signal() => {
                eprintln!("{}", "→ Cancellation requested, notifying remote device...".bright_yellow());
                let _ = caller
                    .cancel_call(&call_result.call_id, &call_result.relay_token)
                    .await;
                synthesized_cancelled_result()
            }
        };
        if let Some(handle) = stdin_forwarder {
            handle.abort();
        }
        if let Some((remote_path, cwd)) = remote_run_cleanup.as_ref() {
            cleanup_remote_run_script(
                &caller,
                &conn,
                &grant,
                &caller_identity,
                &transport,
                cwd.clone(),
                remote_path,
            )
            .await;
        }
        if stream_result.exit_code != 0 {
            std::process::exit(stream_result.exit_code);
        }
        return Ok(());
    }

    let stdin_forwarder = command
        .streaming_prefs
        .as_ref()
        .filter(|prefs| prefs.stdin)
        .map(|prefs| {
            spawn_remote_stdin_forwarder(
                Arc::new(caller.clone()),
                call_result.call_id.clone(),
                call_result.relay_token.clone(),
                call_transport.clone(),
                prefs.interactive,
            )
        });
    let subscribe_outcome = tokio::select! {
        result = caller.subscribe_call_events(
            &call_result.call_id,
            &call_result.relay_token,
            &call_transport,
            &command.render,
            CALL_EVENT_TIMEOUT_SECS,
        ) => result,
        _ = wait_for_remote_call_cancel_signal() => {
            eprintln!("{}", "→ Cancellation requested, notifying remote device...".bright_yellow());
            let cancel_requested = match caller.cancel_call(&call_result.call_id, &call_result.relay_token).await {
                Ok(()) => true,
                Err(err) => {
                    warn!(call_id = %call_result.call_id, error = %err, "failed to send remote call cancel");
                    false
                }
            };
            match tokio::time::timeout(
                Duration::from_secs(CANCEL_SETTLE_TOTAL_TIMEOUT_SECS),
                caller.settle_cancelled_call(
                    &call_result.call_id,
                    &call_result.relay_token,
                    &call_transport,
                    &command.render,
                    cancel_requested,
                ),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => {
                    warn!(
                        call_id = %call_result.call_id,
                        "cancel settle exceeded total timeout, synthesizing cancelled result"
                    );
                    Ok(synthesized_cancelled_result())
                }
            }
        }
    };
    if let Some(handle) = stdin_forwarder {
        handle.abort();
    }

    let result = match subscribe_outcome {
        Ok(result) => result,
        Err(err) if is_stale_grant_crypto_error_msg(&err.to_string()) => {
            let conn_label = if conn.device_name.is_empty() {
                &conn.client_instance_id
            } else {
                &conn.device_name
            };
            eprintln!(
                "{}",
                format!(
                    "✗ Authorization for '{}' expired or revoked on the relay.",
                    conn_label
                )
                .bright_red()
            );
            if let Err(error) = remove_saved_connections(&[&conn]) {
                warn!(error = %error, "failed to remove stale connection");
            } else {
                eprintln!(
                    "  {} Stale connection removed from local cache.",
                    "→".bright_yellow()
                );
            }
            eprintln!(
                "  {} Run `bifrost remote conn up <pair-code>` to re-authorize.",
                "→".bright_yellow()
            );
            std::process::exit(1);
        }
        Err(err) => {
            if should_cancel_remote_call_on_subscribe_error(command.kind) {
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    caller.cancel_call(&call_result.call_id, &call_result.relay_token),
                )
                .await;
            }
            return Err(err);
        }
    };

    // If the remote client lost its grant crypto (e.g. data corruption / reinstall),
    // the call will fail with a "missing grant shared secret" error.
    // Treat this as an expired/revoked grant: clean up the stale local connection.
    if is_stale_grant_crypto_error(&result) {
        let conn_label = if conn.device_name.is_empty() {
            &conn.client_instance_id
        } else {
            &conn.device_name
        };
        eprintln!(
            "{}",
            format!(
                "✗ Authorization for '{}' expired or revoked on the relay.",
                conn_label
            )
            .bright_red()
        );
        if let Err(error) = remove_saved_connections(&[&conn]) {
            warn!(error = %error, "failed to remove stale connection");
        } else {
            eprintln!(
                "  {} Stale connection removed from local cache.",
                "→".bright_yellow()
            );
        }
        eprintln!(
            "  {} Run `bifrost remote conn up <pair-code>` to re-authorize.",
            "→".bright_yellow()
        );
        std::process::exit(1);
    }

    if let Some((remote_path, cwd)) = remote_run_cleanup.as_ref() {
        cleanup_remote_run_script(
            &caller,
            &conn,
            &grant,
            &caller_identity,
            &transport,
            cwd.clone(),
            remote_path,
        )
        .await;
    }

    print_remote_result(&command, &result);

    if result.exit_code != 0 {
        std::process::exit(result.exit_code);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_and_pin_target_identity(
    client_instance_id: &str,
    relay_url: &str,
    caller_long_term_fp: &str,
    caller_ephemeral_pub: &str,
    client_ephemeral_pub: &str,
    client_long_term_pubkey: Option<&str>,
    client_ephemeral_sig: Option<&str>,
    existing_connections: &[LocalConnection],
) -> bifrost_core::Result<Option<String>> {
    let existing_pinned = existing_connections
        .iter()
        .find(|c| c.client_instance_id == client_instance_id && c.relay_url == relay_url)
        .and_then(|c| c.client_long_term_fp.as_deref());

    match (client_long_term_pubkey, client_ephemeral_sig) {
        (Some(pub_b64), Some(sig)) if !pub_b64.trim().is_empty() && !sig.trim().is_empty() => {
            let fp = verify_target_ephemeral_sig(
                pub_b64,
                client_instance_id,
                caller_long_term_fp,
                caller_ephemeral_pub,
                client_ephemeral_pub,
                sig,
                existing_pinned,
                now_millis(),
            )?;
            Ok(Some(fp))
        }
        (Some(pub_b64), _) if !pub_b64.trim().is_empty() => Err(BifrostError::Config(
            "target advertised client_long_term_pubkey without client_ephemeral_sig; refusing potentially downgraded handshake"
                .to_string(),
        )),
        (_, Some(sig)) if !sig.trim().is_empty() => Err(BifrostError::Config(
            "target sent client_ephemeral_sig without client_long_term_pubkey; refusing malformed handshake"
                .to_string(),
        )),
        _ => {
            if let Some(pinned) = existing_pinned {
                return Err(BifrostError::Config(format!(
                    "target identity was previously pinned ({pinned}) but relay omitted client_long_term_pubkey/client_ephemeral_sig; refusing downgrade"
                )));
            }
            Ok(None)
        }
    }
}

async fn handle_connect(
    caller: &CallerRelayClient,
    pair_code: &str,
    caller_info: &CallerInfo,
    caller_identity: &CallerPopIdentity,
    relay_url: &str,
) -> bifrost_core::Result<()> {
    let pending_transport = PendingCallerTransport::generate()?;
    let caller_pubkey_b64 = pop::caller_pubkey_b64(&caller_identity.key_pair);
    let caller_long_term_fp = fingerprint_long_term_pubkey(&caller_pubkey_b64)?;
    let sig_ts = now_millis();
    let caller_ephemeral_sig = pop::sign_ephemeral_pub_v2(
        &caller_identity.key_pair,
        &pair_code_binding_context(pair_code),
        &caller_long_term_fp,
        &pending_transport.caller_ephemeral_pub,
        sig_ts,
    );
    let mut enriched_caller_info = caller_info.clone();
    enriched_caller_info.caller_ephemeral_sig = Some(caller_ephemeral_sig.clone());

    println!(
        "{}",
        format!(
            "→ Initiating pairing with code {}...",
            pair_code.bright_cyan()
        )
        .dimmed()
    );

    let pairing_result = start_pairing_with_retry(
        caller,
        &StartPairingRequest {
            pair_code: pair_code.to_string(),
            caller_info: enriched_caller_info,
            caller_pubkey: caller_pubkey_b64,
            caller_ephemeral_pub: pending_transport.caller_ephemeral_pub.clone(),
            caller_ephemeral_sig: Some(caller_ephemeral_sig),
        },
    )
    .await?;

    let short_caller_fp = &caller_info.fingerprint[..caller_info.fingerprint.len().min(16)];
    println!(
        "  Caller Fingerprint: {} (verify on remote device before approving)",
        short_caller_fp.bright_cyan()
    );
    println!(
        "{}",
        "⏳ Waiting for approval on the remote device...".bright_yellow()
    );

    let approval = caller
        .watch_pairing(&pairing_result.pairing_id, &pairing_result.watch_token)
        .await?;

    match approval.status.as_str() {
        "approved" => {
            let claim_token = approval.claim_token.as_deref().ok_or_else(|| {
                BifrostError::Config("pairing approved without claim_token".to_string())
            })?;
            let caller_eph_for_verify = pending_transport.caller_ephemeral_pub.clone();
            let grant = caller
                .claim_grant(
                    &pairing_result.client_instance_id,
                    pair_code,
                    claim_token,
                    pending_transport,
                    caller_identity,
                )
                .await?;
            let _guard = lock_controller()?;
            let mut connections = load_connections()?;
            let client_eph_for_verify = grant.client_ephemeral_pub.as_deref().unwrap_or_default();
            let pinned_client_fp = verify_and_pin_target_identity(
                &pairing_result.client_instance_id,
                relay_url,
                &caller_long_term_fp,
                &caller_eph_for_verify,
                client_eph_for_verify,
                grant
                    .grant_summary
                    .as_ref()
                    .and_then(|s| s.client_long_term_pubkey.as_deref()),
                grant
                    .grant_summary
                    .as_ref()
                    .and_then(|s| s.client_ephemeral_sig.as_deref()),
                &connections,
            )?;
            let device_name =
                remote_client_short_id(&pairing_result.client_instance_id).to_string();
            let short_id = remote_client_short_id(&pairing_result.client_instance_id);
            let platform = "unknown".to_string();
            let grant_mode = grant
                .grant_summary
                .as_ref()
                .and_then(|summary| summary.mode.clone())
                .unwrap_or_else(|| "unknown".to_string());
            let grant_session_token = grant
                .grant_session_token
                .as_deref()
                .map(encrypt_grant_session_token)
                .transpose()?;

            let mut new_conn = LocalConnection {
                client_instance_id: pairing_result.client_instance_id.clone(),
                device_name: device_name.clone(),
                platform: platform.clone(),
                relay_url: relay_url.to_string(),
                grant_id: String::new(),
                grant_mode,
                caller_fingerprint: caller_info.fingerprint.clone(),
                connected_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
                auth_method: Some("pair_code".to_string()),
                ssh_key_fingerprint: None,
                ssh_key_source: None,
                device_code: None,
                transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                caller_ephemeral_pub: grant.caller_ephemeral_pub,
                client_ephemeral_pub: grant.client_ephemeral_pub,
                shared_secret_encrypted: grant.shared_secret_encrypted,
                grant_session_token,
                grant_session_expires_at: grant.expires_at,
                caller_long_term_fp: Some(caller_long_term_fp),
                peer_binding_fp: None,
                client_long_term_fp: pinned_client_fp,
                grant_scope: None,
                file_access: None,
                computer_use: None,
                browser_use: None,
            };
            if let Some(summary) = grant.grant_summary.as_ref() {
                apply_grant_summary_scopes(&mut new_conn, summary);
            }

            upsert_local_connection(&mut connections, new_conn);
            save_connections(&connections)?;

            println!(
                "{}",
                "✓ Connected! Authorization granted."
                    .to_string()
                    .bright_green()
            );
            println!(
                "{}",
                format!("  Device: {device_name} ({platform})").dimmed()
            );
            println!(
                "{}",
                format!(
                    "  You can now run commands like: bifrost remote conn status --client-id {short_id}"
                )
                .dimmed()
            );
            println!(
                "{}",
                "  Pair codes are one-time only. After connect succeeds, use remote status or other read-only remote commands instead of reconnecting with the same code."
                    .dimmed()
            );
            Ok(())
        }
        "rejected" => {
            println!("{}", "✗ Pairing was rejected.".bright_red());
            Err(BifrostError::Config("pairing rejected".to_string()))
        }
        other => {
            println!(
                "{}",
                format!("✗ Pairing ended with status: {other}").bright_red()
            );
            Err(BifrostError::Config(format!(
                "pairing failed with status: {other}"
            )))
        }
    }
}

async fn handle_connect_with_ssh(
    caller: &CallerRelayClient,
    ssh_key: &str,
    device_code_override: Option<&str>,
    caller_info: &CallerInfo,
    caller_identity: &CallerPopIdentity,
    relay_url: &str,
) -> bifrost_core::Result<()> {
    let pending_transport = PendingCallerTransport::generate()?;
    let loaded_key = load_ssh_key(ssh_key, device_code_override)?;
    let caller_pubkey_b64 = pop::caller_pubkey_b64(&caller_identity.key_pair);
    let caller_long_term_fp = fingerprint_long_term_pubkey(&caller_pubkey_b64)?;

    println!(
        "{}",
        format!(
            "→ Initiating SSH authorization with device code {}...",
            loaded_key.device_code.bright_cyan()
        )
        .dimmed()
    );

    let challenge = caller
        .request_ssh_challenge(&loaded_key.device_code)
        .await?;
    let timestamp = now_millis();
    let payload = build_ssh_connect_signature_payload(
        &challenge.challenge,
        &challenge.challenge_id,
        &loaded_key.device_code,
        timestamp,
    );
    let signature = base64::engine::general_purpose::STANDARD
        .encode(loaded_key.key_pair.sign(payload.as_bytes()).as_ref());

    // F-03: End-to-end SSH signature covering caller_ephemeral_pub and caller_pubkey,
    // verified directly by the target against its local ssh_key_store (no trust in relay_verified).
    let e2e_payload = build_ssh_e2e_signature_payload(
        &loaded_key.device_code,
        &loaded_key.ssh_key_fingerprint,
        &challenge.challenge_id,
        &challenge.challenge,
        &pending_transport.caller_ephemeral_pub,
        &caller_pubkey_b64,
        timestamp,
    );
    let e2e_sig = base64::engine::general_purpose::STANDARD
        .encode(loaded_key.key_pair.sign(e2e_payload.as_bytes()).as_ref());
    let ssh_auth_proof = SshAuthProof {
        challenge_id: challenge.challenge_id.clone(),
        challenge: challenge.challenge.clone(),
        timestamp,
        signature: e2e_sig,
    };
    let caller_ephemeral_sig = pop::sign_ephemeral_pub_v2(
        &caller_identity.key_pair,
        &ssh_device_binding_context(&loaded_key.device_code),
        &caller_long_term_fp,
        &pending_transport.caller_ephemeral_pub,
        timestamp,
    );
    let mut enriched_caller_info = caller_info.clone();
    enriched_caller_info.caller_ephemeral_sig = Some(caller_ephemeral_sig.clone());
    enriched_caller_info.ssh_auth_proof = Some(ssh_auth_proof.clone());

    let response = caller
        .ssh_connect(&SshConnectRequest {
            device_code: loaded_key.device_code.clone(),
            challenge_id: challenge.challenge_id,
            signature,
            timestamp,
            caller_pubkey: Some(caller_pubkey_b64),
            caller_info: Some(enriched_caller_info),
            caller_ephemeral_pub: Some(pending_transport.caller_ephemeral_pub.clone()),
            caller_ephemeral_sig: Some(caller_ephemeral_sig),
            ssh_auth_proof: Some(ssh_auth_proof),
        })
        .await?;

    println!(
        "{}",
        "⏳ Waiting for SSH authorization confirmation on the remote device...".bright_yellow()
    );

    let result = caller
        .watch_ssh_connect_result(&response.connect_id, &response.relay_token)
        .await?;

    match result.status.as_str() {
        "approved" => {
            let grant_id = result
                .grant_id
                .clone()
                .unwrap_or_else(|| "unknown".to_string());
            let client_instance_id = result.client_instance_id.clone().ok_or_else(|| {
                BifrostError::Config(
                    "ssh connect succeeded but relay did not return client_instance_id".to_string(),
                )
            })?;
            let grant_mode = result
                .grant_mode
                .clone()
                .unwrap_or_else(|| "once".to_string());
            let caller_fingerprint = result
                .caller_fingerprint
                .clone()
                .unwrap_or_else(|| caller_info.fingerprint.clone());

            let caller_eph_for_verify = pending_transport.caller_ephemeral_pub.clone();
            let mut target_lt_pubkey = result.client_long_term_pubkey.clone();
            let mut target_eph_sig = result.client_ephemeral_sig.clone();

            // P0-3: prefer single-use claim_token exchanged for a real grant_session_token via PoP.
            let (grant_session_token_plain, grant_session_expires_at, transport, ssh_grant_summary) =
                if let Some(claim_token) = result.claim_token.as_deref() {
                    let redeemed = caller
                        .redeem_ssh_claim(
                            &client_instance_id,
                            claim_token,
                            pending_transport,
                            caller_identity,
                        )
                        .await?;
                    if target_lt_pubkey.is_none() {
                        target_lt_pubkey = redeemed
                            .grant_summary
                            .as_ref()
                            .and_then(|s| s.client_long_term_pubkey.clone());
                    }
                    if target_eph_sig.is_none() {
                        target_eph_sig = redeemed
                            .grant_summary
                            .as_ref()
                            .and_then(|s| s.client_ephemeral_sig.clone());
                    }
                    let transport_finalized = redeemed
                        .client_ephemeral_pub
                        .as_deref()
                        .and_then(|client_eph| {
                            redeemed.caller_ephemeral_pub.as_deref().map(|caller_eph| {
                                StoredTransportContext {
                                    caller_ephemeral_pub: caller_eph.to_string(),
                                    client_ephemeral_pub: client_eph.to_string(),
                                    shared_secret_encrypted: redeemed
                                        .shared_secret_encrypted
                                        .clone()
                                        .unwrap_or_default(),
                                }
                            })
                        })
                        .ok_or_else(|| {
                            BifrostError::Network(
                                "redeem_ssh_claim response missing transport context".to_string(),
                            )
                        })?;
                    (
                        redeemed.grant_session_token,
                        redeemed.expires_at,
                        transport_finalized,
                        redeemed.grant_summary,
                    )
                } else {
                    // Legacy path when talking to bifrost-server-v4 before P0-3 SSH claim_token rollout.
                    let client_ephemeral_pub =
                        result.client_ephemeral_pub.as_deref().ok_or_else(|| {
                            BifrostError::Config(
                            "ssh connect succeeded but relay did not return client_ephemeral_pub"
                                .to_string(),
                        )
                        })?;
                    let t = pending_transport.finalize(client_ephemeral_pub)?;
                    (
                        result.grant_session_token.clone(),
                        result.grant_session_expires_at.clone(),
                        t,
                        None,
                    )
                };

            let _guard = lock_controller()?;
            let mut connections = load_connections()?;
            let pinned_client_fp = verify_and_pin_target_identity(
                &client_instance_id,
                relay_url,
                &caller_long_term_fp,
                &caller_eph_for_verify,
                &transport.client_ephemeral_pub,
                target_lt_pubkey.as_deref(),
                target_eph_sig.as_deref(),
                &connections,
            )?;

            let grant_session_token = grant_session_token_plain
                .as_deref()
                .map(encrypt_grant_session_token)
                .transpose()?;

            let mut new_conn = LocalConnection {
                client_instance_id: client_instance_id.clone(),
                device_name: format!("SSH {}", loaded_key.device_code),
                platform: "unknown".to_string(),
                relay_url: relay_url.to_string(),
                grant_id: grant_id.clone(),
                grant_mode,
                caller_fingerprint,
                connected_at: now_millis(),
                auth_method: Some("ssh_publickey".to_string()),
                ssh_key_fingerprint: Some(loaded_key.ssh_key_fingerprint.clone()),
                ssh_key_source: Some(loaded_key.source_label.clone()),
                device_code: Some(loaded_key.device_code.clone()),
                transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                caller_ephemeral_pub: Some(transport.caller_ephemeral_pub),
                client_ephemeral_pub: Some(transport.client_ephemeral_pub),
                shared_secret_encrypted: Some(transport.shared_secret_encrypted),
                grant_session_token,
                grant_session_expires_at,
                caller_long_term_fp: Some(caller_long_term_fp),
                peer_binding_fp: Some(loaded_key.ssh_key_fingerprint.clone()),
                client_long_term_fp: pinned_client_fp,
                grant_scope: None,
                file_access: None,
                computer_use: None,
                browser_use: None,
            };
            if let Some(summary) = ssh_grant_summary.as_ref() {
                apply_grant_summary_scopes(&mut new_conn, summary);
            }

            upsert_local_connection(&mut connections, new_conn);
            save_connections(&connections)?;

            let short_id = &client_instance_id[..client_instance_id.len().min(12)];
            println!(
                "{}",
                format!(
                    "✓ Connected with SSH key (grant: {})",
                    &grant_id[..grant_id.len().min(8)]
                )
                .bright_green()
            );
            println!(
                "{}",
                format!("  Device Code: {}", loaded_key.device_code).dimmed()
            );
            println!(
                "{}",
                format!("  Key Source: {}", loaded_key.source_label).dimmed()
            );
            println!(
                "{}",
                format!(
                    "  You can now run commands like: bifrost remote conn status --client-id {short_id}"
                )
                .dimmed()
            );
            Ok(())
        }
        "rejected" => Err(BifrostError::Config(
            result
                .reason
                .unwrap_or_else(|| "ssh connect rejected".to_string()),
        )),
        other => Err(BifrostError::Config(format!(
            "ssh connect failed with status: {other}"
        ))),
    }
}

async fn start_pairing_with_retry(
    caller: &CallerRelayClient,
    req: &StartPairingRequest,
) -> bifrost_core::Result<StartPairingResponse> {
    let mut retry_idx = 0usize;

    loop {
        match caller.start_pairing(req).await {
            Ok(result) => return Ok(result),
            Err(err) if is_retryable_start_pairing_overload(&err) => {
                if retry_idx >= START_PAIRING_OVERLOAD_RETRY_DELAYS_MS.len() {
                    return Err(start_pairing_overload_error());
                }

                let delay_ms = START_PAIRING_OVERLOAD_RETRY_DELAYS_MS[retry_idx];
                retry_idx += 1;

                warn!(
                    attempt = retry_idx,
                    delay_ms, "relay overload protection triggered during start_pairing, retrying"
                );
                println!(
                    "{}",
                    format!("↻ Relay is temporarily busy, retrying pairing in {delay_ms}ms...")
                        .dimmed()
                );
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn is_retryable_start_pairing_overload(err: &BifrostError) -> bool {
    let BifrostError::Network(message) = err else {
        return false;
    };

    let lower = message.to_ascii_lowercase();
    lower.contains("start_pairing failed with status 503") && lower.contains("overload-protect")
}

fn start_pairing_overload_error() -> BifrostError {
    BifrostError::Network(
        "pairing service is temporarily busy (relay overload protection triggered). Please wait a few seconds and run `bifrost remote conn up <pair-code>` again.".to_string(),
    )
}

async fn handle_disconnect(
    caller: &CallerRelayClient,
    connections: &[LocalConnection],
    caller_identity: &CallerPopIdentity,
    client_id: Option<&str>,
    all: bool,
    grant_id: Option<&str>,
) -> bifrost_core::Result<()> {
    if let Some(gid) = grant_id {
        let conn = connections
            .iter()
            .find(|conn| conn.grant_id == gid)
            .ok_or_else(|| BifrostError::Config(format!("no saved connection for grant {gid}")))?;
        let outcome = caller.delete_grant(conn, caller_identity).await?;
        remove_saved_connections(&[conn])?;
        let short_id = &gid[..gid.len().min(8)];
        match outcome {
            DeleteGrantOutcome::Deleted => {
                println!("{}", format!("✓ Grant {short_id} revoked.").bright_green())
            }
            DeleteGrantOutcome::AlreadyMissing => println!(
                "{}",
                format!("✓ Grant {short_id} was already missing on relay; local record removed.")
                    .bright_green()
            ),
        }
        return Ok(());
    }

    if all {
        if connections.is_empty() {
            println!("{}", "No saved connections.".dimmed());
            return Ok(());
        }

        println!(
            "{}",
            format!("Revoking {} connection(s)…", connections.len()).bright_yellow()
        );

        let mut deleted = 0usize;
        let total = connections.len();
        let mut to_remove = Vec::new();

        for conn in connections {
            let short_id = &conn.grant_id[..conn.grant_id.len().min(12)];
            match revoke_saved_connection(caller, conn, caller_identity).await {
                Ok(_revoked) => {
                    deleted += 1;
                    to_remove.push(conn);
                    println!(
                        "  {} {} ({})",
                        "✓".bright_green(),
                        short_id,
                        conn.device_name
                    );
                }
                Err(e) => {
                    eprintln!(
                        "  {} {} ({}) — {}",
                        "✗".bright_red(),
                        short_id,
                        conn.device_name,
                        e
                    );
                }
            }
        }

        remove_saved_connections(&to_remove)?;

        println!(
            "{}",
            format!("Revoked {deleted}/{total} connection(s).").bright_green()
        );
        return Ok(());
    }

    let conn = resolve_local_connection(connections, client_id)?;
    let short_id = &conn.grant_id[..conn.grant_id.len().min(12)];

    revoke_saved_connection(caller, &conn, caller_identity).await?;

    remove_saved_connections(&[&conn])?;

    println!(
        "{}",
        format!(
            "✓ Disconnected from {} (grant: {short_id})",
            conn.device_name
        )
        .bright_green()
    );
    Ok(())
}

async fn revoke_saved_connection(
    caller: &CallerRelayClient,
    conn: &LocalConnection,
    caller_identity: &CallerPopIdentity,
) -> bifrost_core::Result<usize> {
    match caller.delete_grant(conn, caller_identity).await? {
        DeleteGrantOutcome::Deleted | DeleteGrantOutcome::AlreadyMissing => Ok(1),
    }
}

#[cfg(test)]
fn build_remote_command(action: &RemoteCommands) -> BuiltRemoteCommand {
    build_remote_command_checked(action).expect("remote command should build")
}

fn build_remote_command_checked(
    action: &RemoteCommands,
) -> bifrost_core::Result<BuiltRemoteCommand> {
    match action {
        RemoteCommands::Conn {
            action: RemoteConnCommands::Up { .. },
        } => unreachable!("conn up handled separately"),
        RemoteCommands::Conn {
            action: RemoteConnCommands::Down { .. },
        } => unreachable!("conn down handled separately"),
        RemoteCommands::Conn {
            action: RemoteConnCommands::Status,
        } => Ok(BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "status".to_string(),
            command: Some("status".to_string()),
            args_json: None,
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        }),
        RemoteCommands::Job { .. } => Err(BifrostError::Config(
            "`remote job` is handled locally and should not build an encrypted command".to_string(),
        )),
        RemoteCommands::Exec(exec_args) => Ok(build_remote_shell_exec_command(exec_args)),
        RemoteCommands::Run(_) => Err(BifrostError::Config(
            "`remote run` must upload its script before building the final remote exec command"
                .to_string(),
        )),
        RemoteCommands::File { action } => build_remote_file_command(action.as_ref()),
        RemoteCommands::KeepAwake { action } => {
            let (op, args) = crate::commands::keepawake::build_remote_args(action);
            Ok(BuiltRemoteCommand {
                kind: CommandKind::PowerMgmt,
                label: format!("keepawake.{op}"),
                command: Some(op),
                args_json: Some(args.to_string()),
                query: None,
                shell_exec: None,
                render: RemoteRenderMode::Raw,
                streaming_prefs: None,
            })
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Computer(args)) => {
            let (op, payload) =
                crate::commands::remote_automation::build_computer_remote_args(&args.action);
            let render = match &args.action {
                crate::commands::remote_automation::RemoteComputerAction::Screenshot(shot_args) => {
                    if let Some(output_path) = shot_args.output.clone() {
                        RemoteRenderMode::Base64Output {
                            output_path,
                            kind: "screenshot",
                        }
                    } else {
                        RemoteRenderMode::Raw
                    }
                }
                _ => RemoteRenderMode::Raw,
            };
            Ok(BuiltRemoteCommand {
                kind: CommandKind::ComputerUse,
                label: format!("computer.{op}"),
                command: Some(op),
                args_json: Some(payload.to_string()),
                query: None,
                shell_exec: None,
                render,
                streaming_prefs: None,
            })
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Browser(args)) => {
            let (op, payload) = crate::commands::remote_automation::build_browser_remote_args(
                &args.action,
                args.endpoint.as_deref(),
            )?;
            let render = match &args.action {
                crate::commands::remote_automation::RemoteBrowserAction::Screenshot(shot_args) => {
                    if let Some(output_path) = shot_args.output.clone() {
                        RemoteRenderMode::Base64Output {
                            output_path,
                            kind: "screenshot",
                        }
                    } else {
                        RemoteRenderMode::Raw
                    }
                }
                crate::commands::remote_automation::RemoteBrowserAction::PrintPdf(pdf_args) => {
                    if let Some(output_path) = pdf_args.output.clone() {
                        RemoteRenderMode::Base64Output {
                            output_path,
                            kind: "PDF",
                        }
                    } else {
                        RemoteRenderMode::Raw
                    }
                }
                _ => RemoteRenderMode::Raw,
            };
            Ok(BuiltRemoteCommand {
                kind: CommandKind::BrowserUse,
                label: format!("browser.{op}"),
                command: Some(op),
                args_json: Some(payload.to_string()),
                query: None,
                shell_exec: None,
                render,
                streaming_prefs: None,
            })
        }
        RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Repl(args)) => {
            let (op, payload) = crate::commands::remote_automation::build_repl_remote_args(args)?;
            Ok(BuiltRemoteCommand {
                kind: CommandKind::BrowserUse,
                label: format!("automation.{op}"),
                command: Some(op),
                args_json: Some(payload.to_string()),
                query: None,
                shell_exec: None,
                render: RemoteRenderMode::Raw,
                streaming_prefs: None,
            })
        }
        RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Setup(_)
            | crate::cli::RemoteAutomationCommands::Doctor(_)
            | crate::cli::RemoteAutomationCommands::Mcp(_)
            | crate::cli::RemoteAutomationCommands::BrowserHost(_),
        ) => {
            unreachable!(
                "local automation setup/doctor/mcp/browser-host handled before remote open_call"
            )
        }
        RemoteCommands::Traffic {
            action: RemoteTrafficCommands::Search(search_args),
        } => {
            let query = CanonicalQueryCommand::Search(command_search_args(search_args));
            let command_id = query.command_id().to_string();
            Ok(BuiltRemoteCommand {
                kind: CommandKind::QueryReadonly,
                label: "search.stream".to_string(),
                command: Some(command_id),
                args_json: query_args_json(&query),
                query: Some(query),
                shell_exec: None,
                render: RemoteRenderMode::Search {
                    format: search_args.format.parse().unwrap_or(OutputFormat::Table),
                    no_color: search_args.no_color,
                    keyword: search_args.keyword.clone().unwrap_or_default(),
                    max_scan: search_args.max_scan,
                    max_results: Some(search_args.max_results.unwrap_or(search_args.limit)),
                },
                streaming_prefs: None,
            })
        }
        RemoteCommands::Traffic { action } => match action {
            RemoteTrafficCommands::List(list_args) => {
                let list_args = list_args.as_ref();
                let query = CanonicalQueryCommand::TrafficList(TrafficListArgs {
                    limit: Some(list_args.limit),
                    cursor: list_args.cursor,
                    direction: if list_args.direction == "forward" {
                        TrafficListDirection::Forward
                    } else {
                        TrafficListDirection::Backward
                    },
                    method: list_args.method.clone(),
                    status: list_args.status,
                    status_min: list_args.status_min,
                    status_max: list_args.status_max,
                    protocol: list_args.protocol.clone(),
                    host: list_args.host.clone(),
                    url: list_args.url.clone(),
                    path: list_args.path.clone(),
                    content_type: list_args.content_type.clone(),
                    client_ip: list_args.client_ip.clone(),
                    client_app: list_args.client_app.clone(),
                    listener_port: list_args.listener_port,
                    has_rule_hit: list_args.has_rule_hit,
                    is_websocket: list_args.is_websocket,
                    is_sse: list_args.is_sse,
                    is_tunnel: list_args.is_tunnel,
                });
                let command_id = query.command_id().to_string();
                Ok(BuiltRemoteCommand {
                    kind: CommandKind::QueryReadonly,
                    label: "traffic.list".to_string(),
                    command: Some(command_id),
                    args_json: query_args_json(&query),
                    query: Some(query),
                    shell_exec: None,
                    render: RemoteRenderMode::TrafficList {
                        format: list_args.format.parse().unwrap_or(OutputFormat::Table),
                        no_color: list_args.no_color,
                    },
                    streaming_prefs: None,
                })
            }
            RemoteTrafficCommands::Get {
                id,
                request_body,
                response_body,
                format,
                no_color,
            } => {
                let query = CanonicalQueryCommand::TrafficGet(TrafficGetArgs {
                    id: id.clone(),
                    request_body: *request_body,
                    response_body: *response_body,
                    ..Default::default()
                });
                let command_id = query.command_id().to_string();
                Ok(BuiltRemoteCommand {
                    kind: CommandKind::QueryReadonly,
                    label: "traffic.get".to_string(),
                    command: Some(command_id),
                    args_json: query_args_json(&query),
                    query: Some(query),
                    shell_exec: None,
                    render: RemoteRenderMode::TrafficGet {
                        format: format.parse().unwrap_or(OutputFormat::JsonPretty),
                        no_color: *no_color,
                    },
                    streaming_prefs: None,
                })
            }
            RemoteTrafficCommands::Search(_) => unreachable!("traffic search handled above"),
        },
    }
}

fn is_safe_coarse_command_preview(value: &str) -> bool {
    let len = value.len();
    if len == 0 || len > 64 {
        return false;
    }
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

fn build_open_call_command_summary(command: &BuiltRemoteCommand) -> OpenCallCommandSummary {
    // F-02: Never transmit unredacted args_json, shell command text, file paths,
    // or payloads in plaintext command_summary to the relay. Only send a coarse
    // allowlisted operation identifier; full command text and arguments travel
    // exclusively inside AEAD ciphertext.
    let preview = match command.kind {
        CommandKind::ShellExec => {
            if command.label == "remote.run" {
                "remote.run".to_string()
            } else {
                "shell.exec".to_string()
            }
        }
        _ => command
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| is_safe_coarse_command_preview(s))
            .unwrap_or_else(|| command.kind.as_str())
            .to_string(),
    };
    OpenCallCommandSummary {
        command_preview: preview,
        masked_args_json: None,
    }
}

async fn open_and_wait_remote_command(
    caller: &CallerRelayClient,
    conn: &LocalConnection,
    grant: &GrantInfo,
    caller_identity: &CallerPopIdentity,
    transport: &OpenCallTransportContext,
    command: &BuiltRemoteCommand,
    timeout_secs: u64,
) -> bifrost_core::Result<CallResult> {
    let command_summary = build_open_call_command_summary(command);
    let call_id = uuid::Uuid::new_v4().to_string();
    let call_transport = transport.with_call_nonce(&call_id);
    let command_encrypted =
        encrypt_remote_command(&call_id, command, &grant.grant_id, &call_transport)?;
    let open_request = OpenCallRequest {
        call_id,
        client_instance_id: conn.client_instance_id.clone(),
        command_summary,
        command_kind: command.kind,
        command_encrypted,
        pty_enabled: command
            .shell_exec
            .as_ref()
            .and_then(|payload| payload.pty.as_ref())
            .map(|pty| pty.enabled),
    };
    let grant_session_token = decrypt_grant_session_token(conn)?;
    let mut call_result = caller
        .open_call(&open_request, &grant_session_token, caller_identity)
        .await;
    if let Err(err) = &call_result {
        if is_grant_session_token_invalid_error(err) {
            debug!(
                "saved v5 grant session token was rejected in helper path; refreshing and retrying open_call once"
            );
            let refreshed = caller
                .find_reusable_grant(&conn.client_instance_id, caller_identity, Some(conn))
                .await?;
            if let Some(refreshed) = refreshed {
                let mut refreshed_conn = conn.clone();
                reconcile_reusable_grant_for_transport(&mut refreshed_conn, refreshed)?;
                if let Ok(mut conns) = load_connections() {
                    let _ = persist_connection_if_changed(&mut conns, &refreshed_conn);
                }
                let refreshed_token = decrypt_grant_session_token(&refreshed_conn)?;
                call_result = caller
                    .open_call(&open_request, &refreshed_token, caller_identity)
                    .await;
            }
        }
    }
    let call_result = call_result?;
    caller
        .subscribe_call_events(
            &call_result.call_id,
            &call_result.relay_token,
            &call_transport,
            &command.render,
            timeout_secs,
        )
        .await
}

/// Executes a Computer Use or Browser Use command over Remote Invoke using
/// `RemoteRenderMode::Capture` (never writing to local stdout so callers such
/// as the MCP stdio server stay protocol-clean) and parses the returned JSON.
pub(crate) async fn execute_remote_automation_json(
    opts: &RemoteOptions,
    kind: CommandKind,
    op: &str,
    payload: &Value,
) -> bifrost_core::Result<Value> {
    let (caller, caller_identity, conn, grant, transport) =
        resolve_remote_call_context(opts).await?;
    let prefix = match kind {
        CommandKind::ComputerUse => "computer",
        CommandKind::BrowserUse => "browser",
        other => other.as_str(),
    };
    let command = BuiltRemoteCommand {
        kind,
        label: format!("{prefix}.{op}"),
        command: Some(op.to_string()),
        args_json: Some(payload.to_string()),
        query: None,
        shell_exec: None,
        render: RemoteRenderMode::Capture,
        streaming_prefs: None,
    };

    let result = open_and_wait_remote_command(
        &caller,
        &conn,
        &grant,
        &caller_identity,
        &transport,
        &command,
        CALL_EVENT_TIMEOUT_SECS,
    )
    .await?;

    if result.cancelled {
        return Err(BifrostError::Config(format!(
            "remote automation command '{prefix}.{op}' was cancelled"
        )));
    }
    if result.exit_code != 0 {
        let detail = result
            .stderr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                result
                    .stdout
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("remote automation command failed");
        if bifrost_automation::error::StructuredAutomationError::from_json_str(detail).is_some() {
            return Err(BifrostError::Config(detail.to_string()));
        }
        return Err(BifrostError::Config(format!(
            "remote {prefix}.{op} failed (exit {}): {detail}",
            result.exit_code
        )));
    }

    let stdout = result.stdout.unwrap_or_default();
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str::<Value>(trimmed).map_err(|e| {
        BifrostError::Config(format!("remote {prefix}.{op} returned invalid JSON: {e}"))
    })
}

async fn resolve_remote_call_context(
    opts: &RemoteOptions,
) -> bifrost_core::Result<(
    CallerRelayClient,
    CallerPopIdentity,
    LocalConnection,
    GrantInfo,
    OpenCallTransportContext,
)> {
    let caller = cached_caller_relay_client(&opts.relay_url, opts.allow_insecure_http)?;
    let caller_identity = load_or_create_caller_identity()?;
    let mut connections = load_connections()?;
    let mut conn = resolve_local_connection(&connections, opts.client_id.as_deref())?;

    let grant = if !grant_session_needs_refresh(&conn) {
        local_grant_from_saved_session(&conn)
    } else {
        None
    };
    let grant = if let Some(local_grant) = grant {
        local_grant
    } else {
        match caller
            .find_reusable_grant(&conn.client_instance_id, &caller_identity, Some(&conn))
            .await?
        {
            Some(g) => g,
            None => {
                let conn_label = if conn.device_name.is_empty() {
                    conn.client_instance_id.clone()
                } else {
                    conn.device_name.clone()
                };
                let _ = remove_saved_connections(&[&conn]);
                return Err(BifrostError::Config(format!(
                    "authorization for '{conn_label}' expired or revoked on the relay; run `bifrost remote conn up <pair-code>` to re-authorize"
                )));
            }
        }
    };

    let grant = reconcile_reusable_grant_for_transport(&mut conn, grant)?;
    persist_connection_if_changed(&mut connections, &conn)?;
    let transport = merge_transport_context(&conn, &grant)?;
    Ok((caller, caller_identity, conn, grant, transport))
}

/// Builds a capture-mode `CommandKind::File` request from MCP `remote_file` arguments.
fn build_remote_file_mcp_command(args: &Value) -> bifrost_core::Result<BuiltRemoteCommand> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BifrostError::Config(
                "remote_file requires 'action' (read|read_many|scratch-dir|list|stat|glob|find|hash|outline|write|edit|mkdir|move|delete|patch)".to_string(),
            )
        })?;
    let action_lower = action.to_ascii_lowercase();
    let file_op = match action_lower.as_str() {
        "read" => "file.read",
        "read_many" | "read-many" => "file.read_many",
        "scratch-dir" | "scratch_dir" => "file.mkdir",
        "list" | "ls" => "file.list",
        "stat" => "file.stat",
        "glob" => "file.glob",
        "find" | "search" => "file.search",
        "hash" => "file.hash",
        "outline" => "file.outline",
        "write" => "file.write",
        "edit" => "file.edit",
        "mkdir" => "file.mkdir",
        "move" | "mv" => "file.move",
        "delete" | "rm" => "file.delete",
        "patch" | "apply_patch" => "file.apply_patch",
        other => {
            return Err(BifrostError::Config(format!(
                "unsupported remote_file action '{other}' (expected read|read_many|scratch-dir|list|stat|glob|find|hash|outline|write|edit|mkdir|move|delete|patch)"
            )));
        }
    };
    let mut payload = args.clone();
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("action");
        obj.remove("device");
        obj.remove("target");

        match action_lower.as_str() {
            "write" if !obj.contains_key("content_b64") => {
                if let Some(content) = obj.remove("content").and_then(|v| match v {
                    Value::String(s) => Some(s),
                    _ => None,
                }) {
                    let encoded =
                        base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
                    obj.insert("content_b64".to_string(), Value::String(encoded));
                }
            }
            "scratch-dir" | "scratch_dir" => {
                let dir_name = obj
                    .remove("name")
                    .and_then(|v| match v {
                        Value::String(s) if !s.trim().is_empty() => Some(s),
                        _ => None,
                    })
                    .or_else(|| {
                        obj.get("path")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| ".bifrost-scratch".to_string());
                obj.insert("path".to_string(), Value::String(dir_name));
                obj.insert("parents".to_string(), Value::Bool(true));
            }
            "mkdir" if !obj.contains_key("parents") => {
                if let Some(cp) = obj.remove("create_parents") {
                    obj.insert("parents".to_string(), cp);
                }
            }
            "move" | "mv" => {
                if let Some(from) = obj.remove("from") {
                    if !obj.contains_key("path") {
                        obj.insert("path".to_string(), from);
                    }
                }
                if let Some(to) = obj.remove("to") {
                    if !obj.contains_key("to_path") {
                        obj.insert("to_path".to_string(), to);
                    }
                }
            }
            "patch" | "apply_patch" => {
                if let Some(patch) = obj.remove("patch") {
                    if !obj.contains_key("patch_text") {
                        obj.insert("patch_text".to_string(), patch);
                    }
                }
            }
            "find" | "search" if !obj.contains_key("patterns") => {
                if let Some(pat) = obj.get("pattern").cloned() {
                    obj.insert("patterns".to_string(), Value::Array(vec![pat]));
                }
            }
            _ => {}
        }
    }
    let path_hint = payload
        .get("path")
        .or_else(|| payload.get("pattern"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let label = if action_lower == "scratch-dir" || action_lower == "scratch_dir" {
        format!("file.scratch_dir {path_hint}")
    } else if path_hint.is_empty() {
        file_op.to_string()
    } else {
        format!("{file_op} {path_hint}")
    };
    Ok(BuiltRemoteCommand {
        kind: CommandKind::File,
        label,
        command: Some(file_op.to_string()),
        args_json: Some(payload.to_string()),
        query: None,
        shell_exec: None,
        render: RemoteRenderMode::Capture,
        streaming_prefs: None,
    })
}

/// Builds a capture-mode `CommandKind::ShellExec` request from MCP `remote_exec` arguments.
/// Returns `(command, detach)`.
fn build_remote_exec_mcp_command(args: &Value) -> bifrost_core::Result<(BuiltRemoteCommand, bool)> {
    let shell_text = args
        .get("shell_text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let program = args
        .get("program")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let argv_override = args.get("argv").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    });
    let extra_args = args
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let cwd = args
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
    let login = args.get("login").and_then(Value::as_bool).unwrap_or(false);
    let detach = args.get("detach").and_then(Value::as_bool).unwrap_or(false);
    let env = args.get("env").and_then(Value::as_object).map(|map| {
        map.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect::<std::collections::BTreeMap<String, String>>()
    });

    let (shell_exec, preview) = if let Some(text) = shell_text {
        (
            ShellExecPayload {
                exec_mode: "shell_text".to_string(),
                argv: None,
                command_text: Some(text.clone()),
                cwd,
                env,
                timeout_ms,
                login,
                stdin_mode: None,
                pty: None,
                output_mode: None,
            },
            text,
        )
    } else {
        let mut argv = Vec::new();
        if let Some(prog) = program {
            argv.push(prog);
            argv.extend(extra_args);
        } else if let Some(list) = argv_override {
            argv = list;
        }
        if argv.is_empty() {
            return Err(BifrostError::Config(
                "remote_exec requires either 'program' (with optional 'args') or 'shell_text'"
                    .to_string(),
            ));
        }
        let preview = argv.join(" ");
        (
            ShellExecPayload {
                exec_mode: "argv_exec".to_string(),
                argv: Some(argv),
                command_text: None,
                cwd,
                env,
                timeout_ms,
                login: false,
                stdin_mode: None,
                pty: None,
                output_mode: None,
            },
            preview,
        )
    };

    Ok((
        BuiltRemoteCommand {
            kind: CommandKind::ShellExec,
            label: "shell.exec".to_string(),
            command: Some(preview),
            args_json: None,
            query: None,
            shell_exec: Some(shell_exec),
            render: RemoteRenderMode::Capture,
            streaming_prefs: None,
        },
        detach,
    ))
}

/// Executes a policy-gated `remote_file` command over Remote Invoke in Capture mode
/// (protocol-clean for MCP stdio) and returns structured JSON.
pub(crate) async fn execute_remote_file_json(
    opts: &RemoteOptions,
    args: &Value,
) -> bifrost_core::Result<Value> {
    let command = build_remote_file_mcp_command(args)?;
    let (caller, caller_identity, conn, grant, transport) =
        resolve_remote_call_context(opts).await?;
    let result = open_and_wait_remote_command(
        &caller,
        &conn,
        &grant,
        &caller_identity,
        &transport,
        &command,
        CALL_EVENT_TIMEOUT_SECS,
    )
    .await?;

    format_remote_file_mcp_result(&command.label, &result)
}

fn format_remote_file_mcp_result(label: &str, result: &CallResult) -> bifrost_core::Result<Value> {
    if result.cancelled {
        return Err(BifrostError::Config(format!(
            "remote file command '{label}' was cancelled"
        )));
    }
    let trimmed = result.stdout.as_deref().map(str::trim).unwrap_or("");
    if result.exit_code != 0 {
        let detail = result
            .stderr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| (!trimmed.is_empty()).then_some(trimmed))
            .unwrap_or("remote file command failed");
        return Err(BifrostError::Config(format!(
            "remote {label} failed (exit {}): {detail}",
            result.exit_code
        )));
    }
    if trimmed.is_empty() {
        return Ok(serde_json::json!({ "ok": true }));
    }
    Ok(serde_json::from_str::<Value>(trimmed)
        .unwrap_or_else(|_| serde_json::json!({ "ok": true, "output": trimmed })))
}

/// Executes a `remote_exec` command over Remote Invoke in Capture mode (supporting `detach: true`).
pub(crate) async fn execute_remote_exec_json(
    opts: &RemoteOptions,
    args: &Value,
) -> bifrost_core::Result<Value> {
    let (command, detach) = build_remote_exec_mcp_command(args)?;
    let (caller, caller_identity, conn, grant, transport) =
        resolve_remote_call_context(opts).await?;
    if detach {
        let call_id = uuid::Uuid::new_v4().to_string();
        let call_transport = transport.with_call_nonce(&call_id);
        let command_summary = build_open_call_command_summary(&command);
        let stream_mode = resolve_command_stream_mode(&command, true);
        let command_encrypted = encrypt_remote_command_with_stream_mode(
            &call_id,
            &command,
            &grant.grant_id,
            &call_transport,
            stream_mode,
        )?;
        let open_request = OpenCallRequest {
            call_id: call_id.clone(),
            client_instance_id: conn.client_instance_id.clone(),
            command_summary: command_summary.clone(),
            command_kind: command.kind,
            command_encrypted,
            pty_enabled: None,
        };
        let grant_session_token = decrypt_grant_session_token(&conn)?;
        let mut open_res = caller
            .open_call(&open_request, &grant_session_token, &caller_identity)
            .await;
        if let Err(err) = &open_res {
            if is_grant_session_token_invalid_error(err) {
                if let Ok(Some(refreshed)) = caller
                    .find_reusable_grant(&conn.client_instance_id, &caller_identity, Some(&conn))
                    .await
                {
                    let mut refreshed_conn = conn.clone();
                    if reconcile_reusable_grant_for_transport(&mut refreshed_conn, refreshed)
                        .is_ok()
                    {
                        if let Ok(mut conns) = load_connections() {
                            let _ = persist_connection_if_changed(&mut conns, &refreshed_conn);
                        }
                        if let Ok(refreshed_token) = decrypt_grant_session_token(&refreshed_conn) {
                            open_res = caller
                                .open_call(&open_request, &refreshed_token, &caller_identity)
                                .await;
                        }
                    }
                }
            }
        }
        let opened = open_res?;
        let now = now_millis();
        remember_remote_job(RemoteJobRecord {
            call_id: opened.call_id.clone(),
            relay_token_encrypted: encrypt_local_secret(opened.relay_token.as_bytes())?,
            relay_url: opts.relay_url.clone(),
            client_instance_id: Some(conn.client_instance_id.clone()),
            device_name: Some(conn.device_name.clone()),
            command_preview: Some(command_summary.command_preview.clone()),
            status: "running".to_string(),
            exit_code: None,
            call_nonce: Some(call_id),
            created_at: now,
            updated_at: now,
        })?;
        return Ok(serde_json::json!({
            "detached": true,
            "call_id": opened.call_id,
            "status": "running",
            "device_name": conn.device_name,
            "client_instance_id": conn.client_instance_id,
            "command": command_summary.command_preview,
        }));
    }

    let result = open_and_wait_remote_command(
        &caller,
        &conn,
        &grant,
        &caller_identity,
        &transport,
        &command,
        CALL_EVENT_TIMEOUT_SECS,
    )
    .await?;
    Ok(serde_json::json!({
        "exit_code": result.exit_code,
        "cancelled": result.cancelled,
        "stdout": result.stdout.unwrap_or_default(),
        "stderr": result.stderr.unwrap_or_default(),
        "device_name": conn.device_name,
        "client_instance_id": conn.client_instance_id,
    }))
}

/// Inspects or rejoins locally remembered detached remote jobs
/// (`action: list | status | logs | watch`) in protocol-clean JSON mode for MCP.
pub(crate) async fn execute_remote_job_json(
    opts: &RemoteOptions,
    args: &Value,
) -> bifrost_core::Result<Value> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("list");
    match action.to_ascii_lowercase().as_str() {
        "list" => {
            let jobs = load_remote_jobs()?;
            let items: Vec<Value> = jobs
                .into_iter()
                .map(|j| {
                    serde_json::json!({
                        "call_id": j.call_id,
                        "status": j.status,
                        "exit_code": j.exit_code,
                        "device_name": j.device_name,
                        "client_instance_id": j.client_instance_id,
                        "command": j.command_preview,
                        "created_at": j.created_at,
                        "updated_at": j.updated_at,
                    })
                })
                .collect();
            Ok(serde_json::json!({ "jobs": items }))
        }
        "status" => {
            let call_id = args
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BifrostError::Config(
                        "remote_job action='status' requires 'call_id'".to_string(),
                    )
                })?;
            let wait_ms = args.get("wait_ms").and_then(Value::as_u64).unwrap_or(0);
            let (resolved_token, relay_url) = resolve_remote_job(call_id)?;
            let effective_relay = if relay_url.is_empty() {
                opts.relay_url.as_str()
            } else {
                relay_url.as_str()
            };
            let caller = cached_caller_relay_client(effective_relay, opts.allow_insecure_http)?;
            match caller
                .poll_call_terminal_status(call_id, &resolved_token, Duration::from_millis(wait_ms))
                .await?
            {
                Some(status) => {
                    update_remote_job_status(call_id, &status.status, status.exit_code)?;
                    Ok(serde_json::json!({
                        "call_id": call_id,
                        "status": status.status,
                        "exit_code": status.exit_code,
                        "duration_ms": status.duration_ms,
                    }))
                }
                None => {
                    update_remote_job_status(call_id, "running", None)?;
                    Ok(serde_json::json!({
                        "call_id": call_id,
                        "status": "running",
                    }))
                }
            }
        }
        action_name @ ("logs" | "watch") => {
            let call_id = args
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BifrostError::Config(format!(
                        "remote_job action='{action_name}' requires 'call_id'"
                    ))
                })?;
            let no_verify_digest = args
                .get("no_verify_digest")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let resolved = resolve_remote_job_full(call_id)?;
            let effective_relay = if resolved.relay_url.is_empty() {
                opts.relay_url.as_str()
            } else {
                resolved.relay_url.as_str()
            };
            let caller = cached_caller_relay_client(effective_relay, opts.allow_insecure_http)?;
            let connections = load_connections()?;
            let conn = resolve_local_connection(
                &connections,
                resolved
                    .client_instance_id
                    .as_deref()
                    .or(opts.client_id.as_deref()),
            )?;
            let local_grant = local_grant_from_saved_session(&conn).ok_or_else(|| {
                BifrostError::Config(
                    "saved connection is missing encrypted transport context for job stream decryption; reconnect required"
                        .to_string(),
                )
            })?;
            let base_transport = merge_transport_context(&conn, &local_grant)?;
            let call_nonce = resolved.call_nonce.unwrap_or_else(|| call_id.to_string());
            let job_transport = base_transport.with_call_nonce(&call_nonce);
            let result = run_streaming_dispatch_capture(
                &caller,
                call_id,
                &resolved.relay_token,
                &job_transport,
                !no_verify_digest,
            )
            .await?;
            let final_status = if result.cancelled {
                "cancelled"
            } else {
                "exited"
            };
            update_remote_job_status(call_id, final_status, Some(result.exit_code))?;
            Ok(serde_json::json!({
                "call_id": call_id,
                "status": final_status,
                "exit_code": result.exit_code,
                "cancelled": result.cancelled,
                "duration_ms": result.duration_ms,
                "stdout": result.stdout.unwrap_or_default(),
                "stderr": result.stderr.unwrap_or_default(),
                "device_name": conn.device_name,
                "client_instance_id": conn.client_instance_id,
            }))
        }
        other => Err(BifrostError::Config(format!(
            "unsupported remote_job action '{other}' (expected 'list', 'status', 'logs', or 'watch')"
        ))),
    }
}

/// Looks up the saved relay URL for a paired remote device matching `selector`
/// (client instance ID prefix or device name), falling back to the single saved
/// connection when `selector` is omitted.
pub(crate) fn lookup_saved_connection_relay_url(selector: Option<&str>) -> Option<String> {
    let connections = load_connections().ok()?;
    lookup_saved_connection_relay_url_in(&connections, selector)
}

pub(crate) fn has_paired_connection(selector: &str) -> bool {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(connections) = load_connections() else {
        return false;
    };
    resolve_local_connection_with_terminal(&connections, Some(trimmed), false).is_ok()
}

pub(crate) struct RelayAdminSession {
    caller: CallerRelayClient,
    caller_identity: CallerPopIdentity,
    conn: LocalConnection,
    grant: GrantInfo,
    transport: OpenCallTransportContext,
}

impl RelayAdminSession {
    pub(crate) async fn connect(
        relay_url: &str,
        client_id: &str,
        allow_insecure_http: bool,
    ) -> bifrost_core::Result<Self> {
        let opts = RemoteOptions {
            relay_url: relay_url.to_string(),
            client_id: Some(client_id.to_string()),
            allow_insecure_http,
            action: crate::cli::RemoteCommands::Conn {
                action: crate::cli::RemoteConnCommands::Status,
            },
        };
        let (caller, caller_identity, conn, grant, transport) =
            resolve_remote_call_context(&opts).await?;
        Ok(Self {
            caller,
            caller_identity,
            conn,
            grant,
            transport,
        })
    }

    pub(crate) async fn execute_admin_http(
        &self,
        req: &bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyRequest,
    ) -> bifrost_core::Result<bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyResponse>
    {
        let (command, timeout_secs) = build_admin_http_remote_command(req)?;
        let result = open_and_wait_remote_command(
            &self.caller,
            &self.conn,
            &self.grant,
            &self.caller_identity,
            &self.transport,
            &command,
            timeout_secs,
        )
        .await?;
        parse_admin_http_remote_result(result)
    }
}

fn build_admin_http_remote_command(
    req: &bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyRequest,
) -> bifrost_core::Result<(BuiltRemoteCommand, u64)> {
    let args_json = serde_json::to_string(req)
        .map_err(|e| BifrostError::Config(format!("failed serializing admin.http request: {e}")))?;
    let command = BuiltRemoteCommand {
        kind: CommandKind::QueryReadonly,
        label: "admin.http".to_string(),
        command: Some("admin.http".to_string()),
        args_json: Some(args_json),
        query: None,
        shell_exec: None,
        render: RemoteRenderMode::Capture,
        streaming_prefs: None,
    };
    let timeout_secs = req
        .timeout_ms
        .map(|ms| (ms / 1000).clamp(5, 120))
        .unwrap_or(CALL_EVENT_TIMEOUT_SECS);
    Ok((command, timeout_secs))
}

fn parse_admin_http_remote_result(
    result: CallResult,
) -> bifrost_core::Result<bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyResponse> {
    if result.cancelled {
        return Err(BifrostError::Config(
            "remote admin.http call was cancelled".to_string(),
        ));
    }
    if result.exit_code != 0 {
        let detail = result
            .stderr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                result
                    .stdout
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("remote admin.http failed");
        return Err(BifrostError::Config(format!(
            "remote admin.http failed (exit {}): {detail}",
            result.exit_code
        )));
    }
    let stdout = result.stdout.unwrap_or_default();
    serde_json::from_str(stdout.trim()).map_err(|e| {
        BifrostError::Config(format!(
            "remote admin.http returned invalid response JSON: {e}"
        ))
    })
}

fn lookup_saved_connection_relay_url_in(
    connections: &[LocalConnection],
    selector: Option<&str>,
) -> Option<String> {
    let matched = if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
        connections
            .iter()
            .find(|c| saved_connection_selector_matches(c, sel))
    } else if connections.len() == 1 {
        connections.first()
    } else {
        None
    };
    matched
        .map(|c| c.relay_url.trim().to_string())
        .filter(|url| !url.is_empty())
}

/// Lists paired remote devices from the local Remote Invoke connection store,
/// optionally probing the relay (with a bounded 2.5s timeout per device) to
/// report whether each saved grant is currently active/online.
pub(crate) async fn list_paired_remote_devices(probe_relay: bool) -> Vec<Value> {
    let mut connections = match load_connections() {
        Ok(conns) if !conns.is_empty() => conns,
        _ => return Vec::new(),
    };
    let caller_identity = if probe_relay {
        load_or_create_caller_identity().ok()
    } else {
        None
    };
    let (entries, updated_conns) =
        list_paired_remote_devices_with_updates(connections.clone(), caller_identity, probe_relay)
            .await;
    for updated in updated_conns {
        let _ = persist_connection_if_changed(&mut connections, &updated);
    }
    entries
}

#[cfg(test)]
async fn list_paired_remote_devices_from(
    connections: Vec<LocalConnection>,
    caller_identity: Option<CallerPopIdentity>,
    probe_relay: bool,
) -> Vec<Value> {
    list_paired_remote_devices_with_updates(connections, caller_identity, probe_relay)
        .await
        .0
}

async fn list_paired_remote_devices_with_updates(
    connections: Vec<LocalConnection>,
    caller_identity: Option<CallerPopIdentity>,
    probe_relay: bool,
) -> (Vec<Value>, Vec<LocalConnection>) {
    let identity_ref = caller_identity.as_ref();
    let futures = connections.into_iter().map(|mut conn| async move {
        let short_id = remote_client_short_id(&conn.client_instance_id).to_string();
        let has_fresh_local_session =
            !grant_session_needs_refresh(&conn) && local_grant_from_saved_session(&conn).is_some();
        let needs_scope_backfill = conn_missing_scopes(&conn);
        let (online, status, error, probed_summary) = if !probe_relay {
            (false, "paired_unverified".to_string(), None, None)
        } else if has_fresh_local_session && !needs_scope_backfill {
            (true, "online".to_string(), None, None)
        } else if let Some(ident) = identity_ref {
            match CallerRelayClient::try_new(&conn.relay_url, false) {
                Ok(caller) => match tokio::time::timeout(
                    std::time::Duration::from_millis(2_500),
                    caller.find_reusable_grant(&conn.client_instance_id, ident, Some(&conn)),
                )
                .await
                {
                    Ok(Ok(Some(g))) => (true, "online".to_string(), None, Some(g)),
                    Ok(Ok(None)) => (false, "expired_or_revoked".to_string(), None, None),
                    Ok(Err(e)) => {
                        if has_fresh_local_session {
                            (true, "online".to_string(), None, None)
                        } else {
                            (false, "unreachable".to_string(), Some(e.to_string()), None)
                        }
                    }
                    Err(_) => {
                        if has_fresh_local_session {
                            (true, "online".to_string(), None, None)
                        } else {
                            (
                                false,
                                "unreachable".to_string(),
                                Some("relay probe timed out".to_string()),
                                None,
                            )
                        }
                    }
                },
                Err(e) => {
                    if has_fresh_local_session {
                        (true, "online".to_string(), None, None)
                    } else {
                        (false, "unreachable".to_string(), Some(e.to_string()), None)
                    }
                }
            }
        } else if has_fresh_local_session {
            (true, "online".to_string(), None, None)
        } else {
            (false, "paired_unverified".to_string(), None, None)
        };

        let mut updated_conn = None;
        let probed_summary_ref = probed_summary
            .as_ref()
            .and_then(|g| g.grant_summary.as_ref())
            .cloned();
        if let Some(probed_grant) = probed_summary {
            if reconcile_reusable_grant_for_transport(&mut conn, probed_grant).is_ok() {
                updated_conn = Some(conn.clone());
            } else if let Some(summary) = probed_summary_ref.as_ref() {
                apply_grant_summary_scopes(&mut conn, summary);
                updated_conn = Some(conn.clone());
            }
        }

        let scopes = remote_device_scopes_json(&conn, probed_summary_ref.as_ref());
        let mut entry = serde_json::json!({
            "id": conn.client_instance_id,
            "short_id": short_id,
            "device_name": conn.device_name,
            "platform": conn.platform,
            "relay_url": conn.relay_url,
            "grant_mode": conn.grant_mode,
            "scopes": scopes,
            "online": online,
            "status": status,
        });
        if let Some(err) = error {
            entry["error"] = serde_json::json!(err);
        }
        (entry, updated_conn)
    });

    let results = futures::future::join_all(futures).await;
    let mut entries = Vec::with_capacity(results.len());
    let mut updated = Vec::new();
    for (entry, conn_opt) in results {
        entries.push(entry);
        if let Some(c) = conn_opt {
            updated.push(c);
        }
    }
    (entries, updated)
}

async fn run_remote_file_command_or_fail(
    caller: &CallerRelayClient,
    conn: &LocalConnection,
    grant: &GrantInfo,
    caller_identity: &CallerPopIdentity,
    transport: &OpenCallTransportContext,
    command: &BuiltRemoteCommand,
    phase: &str,
) -> bifrost_core::Result<()> {
    let result = open_and_wait_remote_command(
        caller,
        conn,
        grant,
        caller_identity,
        transport,
        command,
        CALL_EVENT_TIMEOUT_SECS,
    )
    .await?;
    if result.exit_code == 0 {
        return Ok(());
    }
    print_remote_result(command, &result);
    Err(BifrostError::Config(format!(
        "remote run failed while {phase}; see remote file error above"
    )))
}

async fn prepare_remote_run_script(
    caller: &CallerRelayClient,
    conn: &LocalConnection,
    grant: &GrantInfo,
    caller_identity: &CallerPopIdentity,
    transport: &OpenCallTransportContext,
    run_args: &RemoteRunArgs,
) -> bifrost_core::Result<String> {
    let script_file = run_args.script_file.as_ref().ok_or_else(|| {
        BifrostError::Config("`remote run --script-file <path>` is required".to_string())
    })?;
    let remote_path = remote_run_script_remote_path(run_args)?;
    let scratch_command = build_remote_file_command(&RemoteFileCommands::ScratchDir {
        cwd: run_args.cwd.clone(),
        name: run_args.scratch_name.clone(),
        output: "json".to_string(),
    })?;
    run_remote_file_command_or_fail(
        caller,
        conn,
        grant,
        caller_identity,
        transport,
        &scratch_command,
        "creating the remote scratch directory",
    )
    .await?;
    let write_command = build_remote_file_command(&RemoteFileCommands::Write {
        path: Some(remote_path.clone()),
        path_flag: None,
        content: None,
        content_file: Some(script_file.to_string_lossy().to_string()),
        content_b64: None,
        base_sha256: None,
        allow_overwrite: Some(false),
        create_parents: true,
        cwd: run_args.cwd.clone(),
        output: "json".to_string(),
    })?;
    run_remote_file_command_or_fail(
        caller,
        conn,
        grant,
        caller_identity,
        transport,
        &write_command,
        "uploading the local script",
    )
    .await?;
    Ok(remote_path)
}

async fn cleanup_remote_run_script(
    caller: &CallerRelayClient,
    conn: &LocalConnection,
    grant: &GrantInfo,
    caller_identity: &CallerPopIdentity,
    transport: &OpenCallTransportContext,
    cwd: Option<String>,
    remote_path: &str,
) {
    let Ok(delete_command) = build_remote_file_command(&RemoteFileCommands::Delete {
        path: remote_path.to_string(),
        recursive: false,
        cwd,
        output: "json".to_string(),
    }) else {
        return;
    };
    match open_and_wait_remote_command(
        caller,
        conn,
        grant,
        caller_identity,
        transport,
        &delete_command,
        CALL_EVENT_TIMEOUT_SECS,
    )
    .await
    {
        Ok(result) if result.exit_code == 0 => {}
        Ok(result) => {
            eprintln!(
                "  {} remote run cleanup did not delete {} (exit_code={})",
                "→".bright_yellow(),
                remote_path,
                result.exit_code
            );
        }
        Err(error) => {
            eprintln!(
                "  {} remote run cleanup did not delete {}: {}",
                "→".bright_yellow(),
                remote_path,
                error
            );
        }
    }
}

/// Phase 6 (review fix): pure helper that encodes the post-exit scheduling
/// contract. Exposed for unit testing so that regression coverage does not
/// have to spin up a full SSE stream.
///
/// Returns `true` if the outer subscribe loop should reset its idle-deadline
/// timer on this incoming chunk, `false` if the current timer (typically the
/// 3-second post-exit grace) must be left untouched.
///
/// The rule is simple: once `exit_received` is true, a late frame or
/// keep-alive MUST NOT push the deadline further out, otherwise a post-exit
/// `stream_frame` cadence tighter than the grace window keeps the loop
/// alive forever.
pub(crate) fn should_reset_idle_deadline_on_chunk(exit_received: bool) -> bool {
    !exit_received
}

/// Phase 6 (review fix): reject semantically conflicting CLI flags that clap
/// cannot express directly. `--resume-call-id` rejoins an existing remote
/// call (bypassing open_call), so a fresh command body (`--shell-text` /
/// trailing `argv`) would be silently ignored, confusing operators. Fail
/// fast at arg-parse time with an actionable message.
pub(crate) fn validate_remote_command_exec_flags(
    exec_args: &RemoteCommandExecArgs,
) -> Result<(), String> {
    if exec_args.resume_call_id.is_some() {
        if exec_args.shell_text.is_some() {
            return Err(
                "--resume-call-id cannot be combined with --shell-text:                  resume rejoins an existing call and ignores any new command"
                    .to_string(),
            );
        }
        if !exec_args.argv.is_empty() {
            return Err(
                "--resume-call-id cannot be combined with a trailing program/argv:                  resume rejoins an existing call and ignores any new command"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn build_remote_shell_exec_command(exec_args: &RemoteCommandExecArgs) -> BuiltRemoteCommand {
    let interactive = exec_args.interactive;
    let stdin_enabled = exec_args.stdin || interactive;
    let pty_enabled = exec_args.pty || interactive;
    let stdin_mode = stdin_enabled.then(|| "stream".to_string());
    let pty = pty_enabled.then(|| {
        let (cols, rows) = current_terminal_size();
        PtyRequestPayload {
            enabled: true,
            rows: Some(rows),
            cols: Some(cols),
        }
    });
    let output_mode = pty_enabled.then(|| "pty_merged".to_string());
    let shell_exec = if let Some(shell_text) = &exec_args.shell_text {
        ShellExecPayload {
            exec_mode: "shell_text".to_string(),
            argv: None,
            command_text: Some(shell_text.clone()),
            cwd: exec_args.cwd.clone(),
            env: remote_shell_exec_env(&exec_args.env),
            timeout_ms: exec_args.timeout_ms,
            login: exec_args.login,
            stdin_mode: stdin_mode.clone(),
            pty: pty.clone(),
            output_mode: output_mode.clone(),
        }
    } else {
        ShellExecPayload {
            exec_mode: "argv_exec".to_string(),
            argv: Some(exec_args.argv.clone()),
            command_text: None,
            cwd: exec_args.cwd.clone(),
            env: remote_shell_exec_env(&exec_args.env),
            timeout_ms: exec_args.timeout_ms,
            login: false,
            stdin_mode,
            pty,
            output_mode,
        }
    };

    let preview = exec_args
        .shell_text
        .clone()
        .or_else(|| exec_args.argv.first().cloned())
        .unwrap_or_else(|| "shell.exec".to_string());

    let streaming_prefs = StreamingPrefs {
        stream: exec_args.stream || interactive,
        output_file: exec_args.output_file.as_ref().map(std::path::PathBuf::from),
        resume_call_id: exec_args.resume_call_id.clone(),
        resume_relay_token: exec_args.resume_relay_token.clone(),
        no_verify_digest: exec_args.no_verify_digest || interactive,
        interactive,
        stdin: stdin_enabled,
    };

    BuiltRemoteCommand {
        kind: CommandKind::ShellExec,
        label: "shell.exec".to_string(),
        command: Some(preview),
        args_json: None,
        query: None,
        shell_exec: Some(shell_exec),
        render: RemoteRenderMode::Raw,
        streaming_prefs: Some(streaming_prefs),
    }
}

fn build_remote_run_shell_exec_command(
    run_args: &RemoteRunArgs,
    remote_script_path: String,
) -> BuiltRemoteCommand {
    let mut argv = vec![run_args.interpreter.clone(), remote_script_path.clone()];
    argv.extend(run_args.args.clone());
    let shell_exec = ShellExecPayload {
        exec_mode: "argv_exec".to_string(),
        argv: Some(argv),
        command_text: None,
        cwd: run_args.cwd.clone(),
        env: remote_shell_exec_env(&run_args.env),
        timeout_ms: run_args.timeout_ms,
        login: false,
        stdin_mode: None,
        pty: None,
        output_mode: None,
    };
    let streaming_prefs = StreamingPrefs {
        stream: run_args.stream,
        output_file: run_args.output_file.as_ref().map(PathBuf::from),
        resume_call_id: None,
        resume_relay_token: None,
        no_verify_digest: run_args.no_verify_digest,
        interactive: false,
        stdin: false,
    };

    BuiltRemoteCommand {
        kind: CommandKind::ShellExec,
        label: "remote.run".to_string(),
        command: Some(format!(
            "run {} {}",
            run_args.interpreter, remote_script_path
        )),
        args_json: None,
        query: None,
        shell_exec: Some(shell_exec),
        render: RemoteRenderMode::Raw,
        streaming_prefs: Some(streaming_prefs),
    }
}

fn sanitize_remote_run_filename(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "script".to_string()
    } else {
        trimmed.to_string()
    }
}

fn remote_run_script_remote_path(run_args: &RemoteRunArgs) -> bifrost_core::Result<String> {
    let scratch_name = run_args.scratch_name.trim_matches('/');
    if scratch_name.is_empty() || scratch_name.contains("..") {
        return Err(BifrostError::Config(
            "`remote run --scratch-name` must be a non-empty relative directory name".to_string(),
        ));
    }
    let script_file = run_args.script_file.as_ref().ok_or_else(|| {
        BifrostError::Config("`remote run --script-file <path>` is required".to_string())
    })?;
    let local_name = script_file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("script");
    let remote_name = run_args
        .remote_name
        .as_deref()
        .map(sanitize_remote_run_filename)
        .unwrap_or_else(|| {
            format!(
                "run-{}-{}",
                now_millis(),
                sanitize_remote_run_filename(local_name)
            )
        });
    Ok(format!("{scratch_name}/{remote_name}"))
}

fn current_terminal_size() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((80, 24))
}

fn build_remote_file_command(
    action: &RemoteFileCommands,
) -> bifrost_core::Result<BuiltRemoteCommand> {
    use serde_json::json;
    let (file_op, label, args_value, output) = match action {
        RemoteFileCommands::Read {
            path,
            max_bytes,
            allow_binary,
            offset,
            limit,
            cwd,
            output,
        } => (
            "file.read",
            format!("file.read {}", path),
            json!({
                "path": path,
                "max_bytes": max_bytes,
                "allow_binary": allow_binary,
                "offset": offset,
                "limit": limit,
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::ReadMany {
            paths,
            max_bytes,
            allow_binary,
            cwd,
            output,
        } => (
            "file.read_many",
            format!("file.read_many ({} files)", paths.len()),
            json!({
                "paths": paths,
                "max_bytes": max_bytes,
                "allow_binary": allow_binary,
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::ScratchDir { cwd, name, output } => (
            "file.mkdir",
            format!("file.scratch_dir {}", name),
            json!({
                "path": name,
                "parents": true,
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::List {
            path,
            depth,
            max_matches,
            cursor,
            no_ignore,
            exclude_patterns,
            cwd,
            output,
        } => (
            "file.list",
            format!("file.list {}", path.clone().unwrap_or_else(|| ".".into())),
            json!({
                "path": path,
                "depth": depth,
                "max_matches": max_matches,
                "cursor": cursor,
                "respect_gitignore": !no_ignore,
                "exclude_patterns": if exclude_patterns.is_empty() { None } else { Some(exclude_patterns) },
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::Stat { path, cwd, output } => (
            "file.stat",
            format!("file.stat {}", path),
            json!({ "path": path, "cwd": cwd }),
            output.clone(),
        ),
        RemoteFileCommands::Glob {
            pattern,
            max_matches,
            cursor,
            no_ignore,
            exclude_patterns,
            cwd,
            output,
        } => (
            "file.glob",
            format!("file.glob {}", pattern),
            json!({
                "pattern": pattern,
                "max_matches": max_matches,
                "cursor": cursor,
                "respect_gitignore": !no_ignore,
                "exclude_patterns": if exclude_patterns.is_empty() { None } else { Some(exclude_patterns) },
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::Find {
            pattern,
            regex,
            path,
            max_matches,
            max_scan,
            cursor,
            context_before,
            context_after,
            around,
            case_insensitive,
            fixed_strings,
            word,
            glob,
            no_ignore,
            exclude_patterns,
            cwd,
            output,
        } => {
            // P1-3: gather positional `pattern` plus every repeated `--regex`
            // into one OR-list. `patterns` is the canonical wire field; the
            // legacy single `pattern` is kept populated for back-compat with
            // older servers.
            let mut patterns: Vec<String> = Vec::new();
            if let Some(p) = pattern.clone() {
                patterns.push(p);
            }
            patterns.extend(regex.clone());
            if patterns.is_empty() {
                return Err(BifrostError::Config(
                    "[file.invalid_args] file find requires a positional <PATTERN> or at least one --regex".to_string(),
                ));
            }
            let label = format!("file.search {}", patterns.join("|"));
            (
                "file.search",
                label,
                json!({
                    // Back-compat: first pattern also sent as the scalar field.
                    "pattern": patterns.first().cloned(),
                    "patterns": patterns,
                    "path": path,
                    "max_matches": max_matches,
                    "max_scan_bytes": max_scan,
                    "cursor": cursor,
                    "case_insensitive": case_insensitive,
                    "fixed_strings": fixed_strings,
                    "word": word,
                    "glob": glob,
                    "respect_gitignore": !no_ignore,
                    "exclude_patterns": if exclude_patterns.is_empty() { None } else { Some(exclude_patterns) },
                    "context_before": context_before,
                    "context_after": context_after,
                    "around": around,
                    "cwd": cwd,
                }),
                output.clone(),
            )
        }
        RemoteFileCommands::Hash {
            path,
            algo,
            cwd,
            output,
        } => (
            "file.hash",
            format!("file.hash {}", path),
            json!({ "path": path, "algo": algo, "cwd": cwd }),
            output.clone(),
        ),
        RemoteFileCommands::Outline {
            path,
            max_symbols,
            max_bytes,
            cwd,
            output,
        } => (
            "file.outline",
            format!("file.outline {}", path),
            json!({
                "path": path,
                "max_symbols": max_symbols,
                "max_bytes": max_bytes,
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::Write {
            path,
            path_flag,
            content: cli_content,
            content_file,
            content_b64: cli_content_b64,
            base_sha256,
            allow_overwrite,
            create_parents,
            cwd,
            output,
        } => {
            let path = resolve_file_write_path(path, path_flag)?;
            let content_b64 = if let Some(b64) = cli_content_b64.as_deref() {
                b64.to_string()
            } else if let Some(text) = cli_content.as_deref() {
                base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
            } else {
                match content_file.as_deref() {
                    Some("-") => {
                        use std::io::Read;
                        let mut buf = Vec::new();
                        std::io::stdin().read_to_end(&mut buf).map_err(|e| {
                            BifrostError::Io(std::io::Error::other(format!(
                                "read stdin for file.write: {e}"
                            )))
                        })?;
                        base64::engine::general_purpose::STANDARD.encode(&buf)
                    }
                    None => {
                        return Err(BifrostError::Config(
                            "missing content source for file.write: use --content, --from-local/--content-file, --content-b64, or --from-local - to read stdin".to_string(),
                        ));
                    }
                    Some(p) => std::fs::read(p)
                        .map(|b| base64::engine::general_purpose::STANDARD.encode(&b))
                        .map_err(|e| {
                            BifrostError::Io(std::io::Error::other(format!(
                                "read content file {p}: {e}"
                            )))
                        })?,
                }
            };
            (
                "file.write",
                format!("file.write {}", path),
                json!({
                    "path": path,
                    "content_b64": content_b64,
                    "base_sha256": base_sha256,
                    "allow_overwrite": allow_overwrite,
                    "create_parents": create_parents,
                    "cwd": cwd,
                }),
                output.clone(),
            )
        }
        RemoteFileCommands::Edit {
            path,
            edits,
            edits_file,
            base_sha256,
            cwd,
            output,
        } => {
            let edits_text = read_remote_file_edit_source(edits, edits_file)?;
            let edits_val: serde_json::Value = serde_json::from_str(&edits_text).map_err(|e| {
                BifrostError::Config(format!(
                    "invalid --edits JSON: {e}. Expected a JSON array like \
                     '[{{\"start_line\":10,\"end_line\":12,\"replacement\":\"new text\\n\"}}]' \
                     (1-based inclusive line numbers)."
                ))
            })?;
            if !edits_val.is_array() {
                return Err(BifrostError::Config(
                    "invalid --edits: expected a JSON array of \
                     {start_line,end_line,replacement} objects."
                        .to_string(),
                ));
            }
            (
                "file.edit",
                format!("file.edit {}", path),
                json!({
                    "path": path,
                    "edits": edits_val,
                    "base_sha256": base_sha256,
                    "cwd": cwd,
                }),
                output.clone(),
            )
        }
        RemoteFileCommands::Mkdir {
            path,
            parents,
            cwd,
            output,
        } => (
            "file.mkdir",
            format!("file.mkdir {}", path),
            json!({ "path": path, "parents": parents, "cwd": cwd }),
            output.clone(),
        ),
        RemoteFileCommands::Move {
            from,
            to,
            base_sha256,
            allow_overwrite,
            cwd,
            output,
        } => (
            "file.move",
            format!("file.move {} -> {}", from, to),
            json!({
                "path": from,
                "to_path": to,
                "base_sha256": base_sha256,
                "allow_overwrite": allow_overwrite,
                "cwd": cwd,
            }),
            output.clone(),
        ),
        RemoteFileCommands::Delete {
            path,
            recursive,
            cwd,
            output,
        } => (
            "file.delete",
            format!("file.delete {}", path),
            json!({ "path": path, "recursive": recursive, "cwd": cwd }),
            output.clone(),
        ),
        RemoteFileCommands::Patch {
            patch_file,
            patch_b64,
            base_sha,
            cwd,
            output,
        } => {
            let patch_text = if let Some(b64) = patch_b64.as_deref() {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|e| {
                        BifrostError::Io(std::io::Error::other(format!("decode --patch-b64: {e}")))
                    })?;
                String::from_utf8(decoded).map_err(|e| {
                    BifrostError::Io(std::io::Error::other(format!(
                        "patch-b64 is not valid utf-8: {e}"
                    )))
                })?
            } else if let Some(pf) = patch_file.as_deref() {
                if pf == "-" {
                    use std::io::Read;
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf).map_err(|e| {
                        BifrostError::Io(std::io::Error::other(format!(
                            "read stdin for file.apply-patch: {e}"
                        )))
                    })?;
                    buf
                } else {
                    std::fs::read_to_string(pf).map_err(|e| {
                        BifrostError::Io(std::io::Error::other(format!(
                            "read patch file {pf}: {e}"
                        )))
                    })?
                }
            } else {
                return Err(BifrostError::Config(
                    "apply-patch requires --from-local/--patch-file or --patch-b64".to_string(),
                ));
            };
            // Parse `--base-sha PATH=SHA` pairs into a map for the server-side
            // per-file optimistic lock. An empty SHA asserts the target does
            // not yet exist (creation guard).
            let mut base_shas = serde_json::Map::new();
            for pair in base_sha {
                let (p, sha) = pair.split_once('=').ok_or_else(|| {
                    BifrostError::Config(format!(
                        "invalid --base-sha '{pair}': expected PATH=SHA256 (SHA may be empty)"
                    ))
                })?;
                base_shas.insert(p.to_string(), Value::String(sha.to_string()));
            }
            let base_shas_val = if base_shas.is_empty() {
                Value::Null
            } else {
                Value::Object(base_shas)
            };
            (
                "file.apply_patch",
                format!("file.apply_patch ({} bytes)", patch_text.len()),
                json!({ "patch_text": patch_text, "base_shas": base_shas_val, "cwd": cwd }),
                output.clone(),
            )
        }
        RemoteFileCommands::Upload { .. } | RemoteFileCommands::Download { .. } => {
            return Err(BifrostError::Config(
                "`remote file upload`/`download` use the chunked transfer orchestrator and \
                 do not build a single encrypted command"
                    .to_string(),
            ));
        }
    };

    let render_op = match action {
        RemoteFileCommands::Read { .. } => RemoteFileOp::Read,
        RemoteFileCommands::ReadMany { .. } => RemoteFileOp::ReadMany,
        RemoteFileCommands::List { .. } => RemoteFileOp::List,
        RemoteFileCommands::Stat { .. } => RemoteFileOp::Stat,
        RemoteFileCommands::Glob { .. } => RemoteFileOp::Glob,
        RemoteFileCommands::Find { .. } => RemoteFileOp::Find,
        RemoteFileCommands::Hash { .. } => RemoteFileOp::Hash,
        RemoteFileCommands::Outline { .. } => RemoteFileOp::Outline,
        RemoteFileCommands::Write { .. } => RemoteFileOp::Write,
        RemoteFileCommands::Edit { .. } => RemoteFileOp::Edit,
        RemoteFileCommands::ScratchDir { .. } => RemoteFileOp::Mkdir,
        RemoteFileCommands::Mkdir { .. } => RemoteFileOp::Mkdir,
        RemoteFileCommands::Move { .. } => RemoteFileOp::Move,
        RemoteFileCommands::Delete { .. } => RemoteFileOp::Delete,
        RemoteFileCommands::Patch { .. } => RemoteFileOp::Patch,
        RemoteFileCommands::Upload { .. } | RemoteFileCommands::Download { .. } => {
            unreachable!("upload/download handled by the transfer orchestrator")
        }
    };
    let render_json = output.eq_ignore_ascii_case("json");

    Ok(BuiltRemoteCommand {
        kind: CommandKind::File,
        label,
        command: Some(file_op.to_string()),
        args_json: Some(args_value.to_string()),
        query: None,
        shell_exec: None,
        render: RemoteRenderMode::File {
            op: render_op,
            json: render_json,
        },
        streaming_prefs: None,
    })
}

async fn handle_remote_job_command(
    caller: &CallerRelayClient,
    action: &RemoteJobCommands,
    default_relay_url: &str,
    allow_insecure_http: bool,
    connections: &[LocalConnection],
) -> bifrost_core::Result<()> {
    match action {
        RemoteJobCommands::List => {
            let jobs = load_remote_jobs()?;
            render_remote_job_list(&jobs);
            Ok(())
        }
        RemoteJobCommands::Status { call_id, wait_ms } => {
            let (resolved_token, relay_url) = resolve_remote_job(call_id)?;
            let job_caller;
            let caller = if !relay_url.is_empty() && relay_url != default_relay_url {
                job_caller = CallerRelayClient::try_new(&relay_url, allow_insecure_http)?;
                &job_caller
            } else {
                caller
            };
            match caller
                .poll_call_terminal_status(
                    call_id,
                    &resolved_token,
                    Duration::from_millis(*wait_ms),
                )
                .await?
            {
                Some(status) => {
                    println!("status={}", status.status);
                    if let Some(exit_code) = status.exit_code {
                        println!("exit_code={exit_code}");
                    }
                    if let Some(duration_ms) = status.duration_ms {
                        println!("duration_ms={duration_ms}");
                    }
                    update_remote_job_status(call_id, &status.status, status.exit_code)?;
                }
                None => {
                    println!("status=running");
                    println!("call_id={call_id}");
                    update_remote_job_status(call_id, "running", None)?;
                }
            }
            Ok(())
        }
        RemoteJobCommands::Logs {
            call_id,
            output_file,
            no_verify_digest,
        }
        | RemoteJobCommands::Watch {
            call_id,
            output_file,
            no_verify_digest,
        } => {
            let resolved = resolve_remote_job_full(call_id)?;
            let job_caller;
            let caller = if !resolved.relay_url.is_empty()
                && resolved.relay_url != default_relay_url
            {
                job_caller = CallerRelayClient::try_new(&resolved.relay_url, allow_insecure_http)?;
                &job_caller
            } else {
                caller
            };
            let conn =
                resolve_local_connection(connections, resolved.client_instance_id.as_deref())?;
            let local_grant = local_grant_from_saved_session(&conn).ok_or_else(|| {
                BifrostError::Config(
                    "saved connection is missing encrypted transport context for job stream decryption; reconnect required"
                        .to_string(),
                )
            })?;
            let base_transport = merge_transport_context(&conn, &local_grant)?;
            let call_nonce = resolved.call_nonce.unwrap_or_else(|| call_id.to_string());
            let job_transport = base_transport.with_call_nonce(&call_nonce);
            let prefs = StreamingPrefs {
                stream: true,
                output_file: output_file.as_ref().map(PathBuf::from),
                resume_call_id: Some(call_id.clone()),
                resume_relay_token: Some(resolved.relay_token.clone()),
                no_verify_digest: *no_verify_digest,
                interactive: false,
                stdin: false,
            };
            let result = run_streaming_dispatch(
                caller,
                call_id,
                &resolved.relay_token,
                &job_transport,
                &prefs,
            )
            .await?;
            if matches!(action, RemoteJobCommands::Watch { .. }) {
                update_remote_job_status(call_id, "exited", Some(result.exit_code))?;
                if result.exit_code != 0 {
                    std::process::exit(result.exit_code);
                }
            }
            Ok(())
        }
    }
}

fn remote_shell_exec_env(env_pairs: &[(String, String)]) -> Option<BTreeMap<String, String>> {
    if env_pairs.is_empty() {
        return None;
    }

    Some(env_pairs.iter().cloned().collect())
}

fn read_remote_file_edit_source(
    edits: &Option<String>,
    edits_file: &Option<String>,
) -> Result<String, BifrostError> {
    match (edits.as_deref(), edits_file.as_deref()) {
        (Some(text), None) => Ok(text.to_string()),
        (None, Some("-")) => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf).map_err(|e| {
                BifrostError::Io(std::io::Error::other(format!(
                    "read stdin for file.edit --from-local: {e}"
                )))
            })?;
            Ok(buf)
        }
        (None, Some(path)) => std::fs::read_to_string(path).map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "read edits file {path}: {e}"
            )))
        }),
        (Some(_), Some(_)) => Err(BifrostError::Config(
            "file.edit accepts either --edits or --from-local, not both".to_string(),
        )),
        (None, None) => Err(BifrostError::Config(
            "file.edit requires --edits JSON or --from-local <local-json-file>".to_string(),
        )),
    }
}

fn resolve_file_write_path(
    positional: &Option<String>,
    path_flag: &Option<String>,
) -> bifrost_core::Result<String> {
    match (positional.as_ref(), path_flag.as_ref()) {
        (Some(path), None) | (None, Some(path)) => Ok(path.clone()),
        (Some(_), Some(_)) => Err(BifrostError::Config(
            "[file.invalid_args] pass the target path only once: use `bifrost remote file write <path> ...` or the compatibility form `--path <path>`, not both".to_string(),
        )),
        (None, None) => Err(BifrostError::Config(
            "[file.invalid_args] missing target path for file write\n→ Use: bifrost remote file write <path> --from-local <local-file>".to_string(),
        )),
    }
}

fn query_args_json(query: &CanonicalQueryCommand) -> Option<String> {
    match query {
        CanonicalQueryCommand::Search(args) => serde_json::to_string(args).ok(),
        CanonicalQueryCommand::TrafficList(args) => serde_json::to_string(args).ok(),
        CanonicalQueryCommand::TrafficGet(args) => serde_json::to_string(args).ok(),
        CanonicalQueryCommand::TrafficClear(args) => serde_json::to_string(args).ok(),
    }
}

fn command_search_args(args: &RemoteSearchArgs) -> SearchArgs {
    let scope_all = !(args.url
        || args.headers
        || args.body
        || args.req_header
        || args.res_header
        || args.req_body
        || args.res_body);

    let mut filters = SearchFilters::default();
    if let Some(status) = &args.status {
        filters.status_ranges.push(status.clone());
    }
    if let Some(protocol) = &args.protocol {
        filters.protocols.push(protocol.to_lowercase());
    }
    if let Some(content_type) = &args.content_type {
        filters.content_types.push(content_type.clone());
    }
    if let Some(domain) = &args.domain {
        filters.domains.push(domain.clone());
    }
    if let Some(method) = &args.method {
        filters.conditions.push(FilterCondition {
            field: "method".to_string(),
            operator: "equals".to_string(),
            value: method.clone(),
        });
    }
    if let Some(host) = &args.host {
        filters.conditions.push(FilterCondition {
            field: "host".to_string(),
            operator: "contains".to_string(),
            value: host.clone(),
        });
    }
    if let Some(path) = &args.path {
        filters.conditions.push(FilterCondition {
            field: "path".to_string(),
            operator: "contains".to_string(),
            value: path.clone(),
        });
    }
    if let Some(listener_port) = args.listener_port {
        filters.conditions.push(FilterCondition {
            field: "listener_port".to_string(),
            operator: "equals".to_string(),
            value: listener_port.to_string(),
        });
    }

    for entry in &args.req_json {
        if let Some((path, value)) = entry.split_once('=') {
            let p = path.trim();
            if p.is_empty() {
                continue;
            }
            let field = crate::cli::search_args::body_field("req", p);
            filters.conditions.push(FilterCondition {
                field,
                operator: "equals".to_string(),
                value: value.trim().to_string(),
            });
        }
    }
    for entry in &args.res_json {
        if let Some((path, value)) = entry.split_once('=') {
            let p = path.trim();
            if p.is_empty() {
                continue;
            }
            let field = crate::cli::search_args::body_field("res", p);
            filters.conditions.push(FilterCondition {
                field,
                operator: "equals".to_string(),
                value: value.trim().to_string(),
            });
        }
    }
    for entry in &args.req_header_eq {
        if let Some((name, value)) = entry.split_once('=') {
            let n = name.trim();
            if n.is_empty() {
                continue;
            }
            filters.conditions.push(FilterCondition {
                field: format!("req.header.{}", n),
                operator: "equals".to_string(),
                value: value.trim().to_string(),
            });
        }
    }
    for entry in &args.res_header_eq {
        if let Some((name, value)) = entry.split_once('=') {
            let n = name.trim();
            if n.is_empty() {
                continue;
            }
            filters.conditions.push(FilterCondition {
                field: format!("res.header.{}", n),
                operator: "equals".to_string(),
                value: value.trim().to_string(),
            });
        }
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut time_range: Option<bifrost_command::TimeRange> = None;
    let parse_arg = |s: &str| -> Option<i64> {
        let t = s.trim();
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(t) {
            return Some(dt.timestamp_millis());
        }
        if let Ok(n) = t.parse::<i64>() {
            return Some(n);
        }
        crate::commands::search::parse_duration_ms(t).map(|ms| now_ms - ms)
    };
    if let Some(s) = args.latest.as_deref() {
        if let Some(ms) = crate::commands::search::parse_duration_ms(s) {
            let tr = time_range.get_or_insert_with(bifrost_command::TimeRange::default);
            tr.since_ms = Some(now_ms - ms);
        }
    }
    if let Some(s) = args.since.as_deref() {
        if let Some(v) = parse_arg(s) {
            let tr = time_range.get_or_insert_with(bifrost_command::TimeRange::default);
            tr.since_ms = Some(v);
        }
    }
    if let Some(s) = args.until.as_deref() {
        if let Some(v) = parse_arg(s) {
            let tr = time_range.get_or_insert_with(bifrost_command::TimeRange::default);
            tr.until_ms = Some(v);
        }
    }

    SearchArgs {
        keyword: args.keyword.clone().unwrap_or_default(),
        scope: SearchScope {
            request_body: args.body || args.req_body,
            response_body: args.body || args.res_body,
            request_headers: args.headers || args.req_header,
            response_headers: args.headers || args.res_header,
            url: args.url,
            websocket_messages: false,
            sse_events: false,
            all: scope_all,
        },
        filters,
        limit: Some(args.limit),
        max_scan: args.max_scan,
        max_results: Some(args.max_results.unwrap_or(args.limit)),
        time_range,
        ..SearchArgs::default()
    }
}

impl RemoteSearchSseDecoder {
    fn push_chunk(&mut self, chunk: &str) -> bifrost_core::Result<Vec<RemoteSearchEvent>> {
        self.partial_line.push_str(chunk);
        let mut events = Vec::new();

        while let Some(pos) = self.partial_line.find('\n') {
            let line = self.partial_line[..pos].trim_end_matches('\r').to_string();
            self.partial_line = self.partial_line[pos + 1..].to_string();

            if line.is_empty() {
                if self.event_name.is_empty() || self.data_lines.is_empty() {
                    self.event_name.clear();
                    self.data_lines.clear();
                    continue;
                }

                let data_text = self.data_lines.join("\n");
                let event = match self.event_name.as_str() {
                    "result" => serde_json::from_str::<SearchResultItem>(&data_text)
                        .map(|item| RemoteSearchEvent::Result(Box::new(item)))
                        .map_err(|e| {
                            BifrostError::Parse(format!(
                                "failed to parse remote search result event: {e}"
                            ))
                        })?,
                    "progress" => serde_json::from_str::<RemoteSearchProgressPayload>(&data_text)
                        .map(RemoteSearchEvent::Progress)
                        .map_err(|e| {
                            BifrostError::Parse(format!(
                                "failed to parse remote search progress event: {e}"
                            ))
                        })?,
                    "done" => serde_json::from_str::<RemoteSearchDonePayload>(&data_text)
                        .map(RemoteSearchEvent::Done)
                        .map_err(|e| {
                            BifrostError::Parse(format!(
                                "failed to parse remote search done event: {e}"
                            ))
                        })?,
                    "error" => serde_json::from_str::<RemoteSearchErrorPayload>(&data_text)
                        .map(RemoteSearchEvent::Error)
                        .map_err(|e| {
                            BifrostError::Parse(format!(
                                "failed to parse remote search error event: {e}"
                            ))
                        })?,
                    _ => {
                        self.event_name.clear();
                        self.data_lines.clear();
                        continue;
                    }
                };

                events.push(event);
                self.event_name.clear();
                self.data_lines.clear();
            } else if let Some(rest) = line.strip_prefix("event:") {
                self.event_name = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("data:") {
                self.data_lines.push(rest.trim().to_string());
            }
        }

        Ok(events)
    }
}

impl RemoteSearchRenderer {
    fn from_render_mode(render: &RemoteRenderMode) -> Option<Self> {
        match render {
            RemoteRenderMode::Search {
                format,
                no_color,
                keyword,
                max_scan,
                max_results,
            } => Some(Self {
                format: *format,
                keyword: keyword.clone(),
                max_scan: *max_scan,
                max_results: *max_results,
                use_color: !*no_color && std::io::stdout().is_terminal(),
                decoder: RemoteSearchSseDecoder::default(),
                printed_header: false,
                progress_visible: false,
                total_matched: 0,
                total_searched: 0,
                has_more: false,
                json_results: Vec::new(),
            }),
            _ => None,
        }
    }

    fn consume_chunk(&mut self, chunk: &str) -> bifrost_core::Result<()> {
        for event in self.decoder.push_chunk(chunk)? {
            self.render_event(event)?;
        }
        Ok(())
    }

    fn render_event(&mut self, event: RemoteSearchEvent) -> bifrost_core::Result<()> {
        match event {
            RemoteSearchEvent::Result(item) => match self.format {
                OutputFormat::Table => self.render_table_result(&item),
                OutputFormat::Compact => self.render_compact_result(&item),
                OutputFormat::Json | OutputFormat::JsonPretty => {
                    self.json_results.push(serde_json::json!({
                        "id": item.record.id,
                        "seq": item.record.seq,
                        "method": item.record.m,
                        "host": item.record.h,
                        "path": item.record.p,
                        "status": item.record.s,
                        "protocol": item.record.proto,
                        "request_size": item.record.req_sz,
                        "response_size": item.record.res_sz,
                        "duration_ms": item.record.dur,
                        "timestamp": item.record.ts,
                        "matches": item.matches.iter().map(|m| {
                            serde_json::json!({
                                "field": m.field,
                                "preview": m.preview,
                            })
                        }).collect::<Vec<_>>(),
                    }));
                    Ok(())
                }
                OutputFormat::Ndjson => {
                    let line = serde_json::json!({
                        "type": "result",
                        "id": item.record.id,
                        "seq": item.record.seq,
                        "method": item.record.m,
                        "host": item.record.h,
                        "path": item.record.p,
                        "status": item.record.s,
                        "protocol": item.record.proto,
                        "request_size": item.record.req_sz,
                        "response_size": item.record.res_sz,
                        "duration_ms": item.record.dur,
                        "timestamp": item.record.ts,
                        "matches": item.matches.iter().map(|m| {
                            serde_json::json!({
                                "field": m.field,
                                "preview": m.preview,
                            })
                        }).collect::<Vec<_>>(),
                    });
                    println!("{}", line);
                    Ok(())
                }
            },
            RemoteSearchEvent::Progress(progress) => {
                self.total_searched = progress.total_searched;
                self.total_matched = progress.total_matched;
                if self.format == OutputFormat::Table && self.use_color {
                    eprint!(
                        "\r\x1b[90m  ⏳ Searching... {} records scanned, {} matched\x1b[0m\x1b[K",
                        render_search_number(progress.total_searched),
                        progress.total_matched,
                    );
                    self.progress_visible = true;
                }
                Ok(())
            }
            RemoteSearchEvent::Done(done) => {
                self.total_matched = done.total_matched;
                self.total_searched = done.total_searched;
                self.has_more = done.has_more;
                self.finish_render();
                Ok(())
            }
            RemoteSearchEvent::Error(error) => {
                if self.progress_visible && self.use_color {
                    eprint!("\r\x1b[K");
                }
                match self.format {
                    OutputFormat::Json | OutputFormat::JsonPretty => {
                        let output = serde_json::json!({
                            "error": error.message,
                            "results": self.json_results,
                            "total_matched": self.total_matched,
                            "total_searched": self.total_searched,
                            "has_more": self.has_more,
                        });
                        if self.format == OutputFormat::JsonPretty {
                            println!("{}", serde_json::to_string_pretty(&output).unwrap());
                        } else {
                            println!("{}", output);
                        }
                    }
                    OutputFormat::Table | OutputFormat::Compact => {
                        eprintln!("\x1b[31m✗\x1b[0m Search failed: {}", error.message);
                    }
                    OutputFormat::Ndjson => {
                        let line = serde_json::json!({
                            "type": "error",
                            "error": error.message,
                        });
                        println!("{}", line);
                    }
                }
                Ok(())
            }
        }
    }

    fn render_table_result(&mut self, item: &SearchResultItem) -> bifrost_core::Result<()> {
        if self.progress_visible && self.use_color {
            eprint!("\r\x1b[K");
            self.progress_visible = false;
        }
        if !self.printed_header {
            println!();
            if self.use_color {
                println!(
                    "\x1b[1;37m{:>10}  {:>6}  {:>6}  {:7}  {:40}  {:46}  {:>10}  {:>8}\x1b[0m",
                    "SEQ", "STATUS", "METHOD", "PROTO", "HOST", "PATH", "SIZE", "TIME"
                );
            } else {
                println!(
                    "{:>10}  {:>6}  {:>6}  {:7}  {:40}  {:46}  {:>10}  {:>8}",
                    "SEQ", "STATUS", "METHOD", "PROTO", "HOST", "PATH", "SIZE", "TIME"
                );
            }
            println!("{}", "─".repeat(150));
            self.printed_header = true;
        }

        self.total_matched += 1;
        print_remote_search_table_row(item, &self.keyword, self.use_color);
        Ok(())
    }

    fn render_compact_result(&mut self, item: &SearchResultItem) -> bifrost_core::Result<()> {
        let r = &item.record;
        let status = if r.s == 0 {
            "...".to_string()
        } else {
            r.s.to_string()
        };

        if self.use_color {
            let status_color = match r.s {
                0 => "\x1b[90m",
                200..=299 => "\x1b[32m",
                300..=399 => "\x1b[33m",
                400..=499 => "\x1b[31m",
                500..=599 => "\x1b[1;31m",
                _ => "\x1b[37m",
            };
            println!(
                "\x1b[90m{:>10}\x1b[0m {}{}\x1b[0m {} \x1b[36m{}\x1b[0m{}",
                r.seq, status_color, status, r.m, r.h, r.p
            );
        } else {
            println!("{:>10} {} {} {}{}", r.seq, status, r.m, r.h, r.p);
        }
        Ok(())
    }

    fn finish_render(&mut self) {
        if self.progress_visible && self.use_color {
            eprint!("\r\x1b[K");
            self.progress_visible = false;
        }

        match self.format {
            OutputFormat::Table => {
                if self.total_matched == 0 {
                    println!(
                        "\x1b[33m⚠\x1b[0m No results found for '\x1b[1m{}\x1b[0m'",
                        self.keyword
                    );
                } else {
                    println!();
                }
                print_remote_search_summary(
                    &self.keyword,
                    self.max_scan,
                    self.max_results,
                    self.total_searched,
                    self.total_matched,
                    self.has_more,
                    self.use_color,
                );
            }
            OutputFormat::Compact => {}
            OutputFormat::Json | OutputFormat::JsonPretty => {
                let output = serde_json::json!({
                    "results": self.json_results,
                    "total_matched": self.total_matched,
                    "total_searched": self.total_searched,
                    "has_more": self.has_more,
                });
                if self.format == OutputFormat::JsonPretty {
                    println!("{}", serde_json::to_string_pretty(&output).unwrap());
                } else {
                    println!("{}", output);
                }
            }
            OutputFormat::Ndjson => {
                let line = serde_json::json!({
                    "type": "done",
                    "total_matched": self.total_matched,
                    "total_searched": self.total_searched,
                    "has_more": self.has_more,
                });
                println!("{}", line);
            }
        }
    }
}

fn truncate_search_str(s: &str, max_len: usize) -> String {
    let len = s.chars().count();
    if len <= max_len {
        return s.to_string();
    }

    let keep = max_len.saturating_sub(3);
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= keep {
            break;
        }
        out.push(ch);
    }
    if keep < max_len {
        out.push_str("...");
    }
    out
}

fn highlight_remote_search_keyword(text: &str, keyword: &str, use_color: bool) -> String {
    if !use_color || keyword.is_empty() {
        return text.to_string();
    }

    let lower_text = text.to_lowercase();
    let lower_keyword = keyword.to_lowercase();
    if !lower_text.contains(&lower_keyword) {
        return text.to_string();
    }

    let mut result = String::new();
    let mut last_end = 0;
    for (start, _) in lower_text.match_indices(&lower_keyword) {
        let Some(prefix) = text.get(last_end..start) else {
            return text.to_string();
        };
        result.push_str(prefix);
        result.push_str("\x1b[1;33m");
        let end = start + lower_keyword.len();
        let Some(highlighted) = text.get(start..end) else {
            return text.to_string();
        };
        result.push_str(highlighted);
        result.push_str("\x1b[0m");
        last_end = end;
    }
    let Some(rest) = text.get(last_end..) else {
        return text.to_string();
    };
    result.push_str(rest);
    result
}

fn render_search_size(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = KB * 1024;

    if bytes >= MB {
        format!("{:.1}MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1}KB", bytes as f64 / KB as f64)
    } else {
        format!("{}B", bytes)
    }
}

fn render_search_duration(ms: u64) -> String {
    if ms == 0 {
        "...".to_string()
    } else if ms >= 1000 {
        format!("{:.2}s", ms as f64 / 1000.0)
    } else {
        format!("{}ms", ms)
    }
}

fn render_search_number(value: usize) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}K", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

fn print_remote_search_table_row(item: &SearchResultItem, keyword: &str, use_color: bool) {
    let r = &item.record;
    let status_str = if r.s == 0 {
        "...".to_string()
    } else {
        r.s.to_string()
    };
    let (status_color, status_display) = if use_color {
        match r.s {
            0 => ("\x1b[90m", format!("{:>6}", status_str)),
            200..=299 => ("\x1b[32m", format!("{:>6}", status_str)),
            300..=399 => ("\x1b[33m", format!("{:>6}", status_str)),
            400..=499 => ("\x1b[31m", format!("{:>6}", status_str)),
            500..=599 => ("\x1b[1;31m", format!("{:>6}", status_str)),
            _ => ("\x1b[37m", format!("{:>6}", status_str)),
        }
    } else {
        ("", format!("{:>6}", status_str))
    };

    let method_display = if use_color {
        match r.m.as_str() {
            "GET" => format!("\x1b[36m{:>6}\x1b[0m", r.m),
            "POST" => format!("\x1b[33m{:>6}\x1b[0m", r.m),
            "PUT" => format!("\x1b[35m{:>6}\x1b[0m", r.m),
            "DELETE" => format!("\x1b[31m{:>6}\x1b[0m", r.m),
            "PATCH" => format!("\x1b[34m{:>6}\x1b[0m", r.m),
            _ => format!("{:>6}", r.m),
        }
    } else {
        format!("{:>6}", r.m)
    };

    let proto = truncate_search_str(&r.proto, 7);
    let host = highlight_remote_search_keyword(&truncate_search_str(&r.h, 40), keyword, use_color);
    let path = highlight_remote_search_keyword(&truncate_search_str(&r.p, 46), keyword, use_color);
    let size = render_search_size(r.res_sz);
    let time = render_search_duration(r.dur);
    let seq = r.seq.to_string();

    if use_color {
        println!(
            "\x1b[90m{:>10}\x1b[0m  {}{}  {}  {:7}  {}  {}  {:>10}  {:>8}\x1b[0m",
            seq, status_color, status_display, method_display, proto, host, path, size, time
        );
    } else {
        println!(
            "{:>10}  {}  {}  {:7}  {}  {}  {:>10}  {:>8}",
            seq, status_display, method_display, proto, host, path, size, time
        );
    }

    if !item.matches.is_empty() && item.matches.iter().any(|m| m.field != "url") {
        for matched in &item.matches {
            if matched.field == "url" {
                continue;
            }
            let preview = highlight_remote_search_keyword(&matched.preview, keyword, use_color);
            if use_color {
                println!(
                    "        \x1b[90m└─ \x1b[34m{}\x1b[90m: {}\x1b[0m",
                    matched.field, preview
                );
            } else {
                println!("        └─ {}: {}", matched.field, preview);
            }
        }
    }
}

fn print_remote_search_summary(
    keyword: &str,
    max_scan: Option<usize>,
    max_results: Option<usize>,
    total_searched: usize,
    total_matched: usize,
    has_more: bool,
    use_color: bool,
) {
    let scan_range = max_scan.unwrap_or(0);
    let result_limit = max_results.unwrap_or(100);

    if use_color {
        if total_matched > 0 {
            println!(
                "\x1b[1;32m✓\x1b[0m Found \x1b[1m{}\x1b[0m matches (scanned {} records, scan range: {}, max results: {})",
                total_matched,
                render_search_number(total_searched),
                render_search_number(scan_range),
                render_search_number(result_limit),
            );
        } else {
            println!(
                "  Scanned {} records for '\x1b[1m{}\x1b[0m' (scan range: {}, max results: {})",
                render_search_number(total_searched),
                keyword,
                render_search_number(scan_range),
                render_search_number(result_limit),
            );
        }
        if has_more {
            println!("\x1b[33m  ⚡ Search stopped early — more data may match.\x1b[0m");
        }
    } else {
        if total_matched > 0 {
            println!(
                "Found {} matches (scanned {} records, scan range: {}, max results: {})",
                total_matched,
                render_search_number(total_searched),
                render_search_number(scan_range),
                render_search_number(result_limit),
            );
        } else {
            println!(
                "Scanned {} records for '{}' (scan range: {}, max results: {})",
                render_search_number(total_searched),
                keyword,
                render_search_number(scan_range),
                render_search_number(result_limit),
            );
        }
        if has_more {
            println!("  Search stopped early — more data may match.");
        }
    }
}

#[cfg(test)]
fn should_stream_remote_command(command: &BuiltRemoteCommand) -> bool {
    matches!(command.query, Some(CanonicalQueryCommand::Search(_)))
}

fn should_stream_remote_render(render: &RemoteRenderMode) -> bool {
    matches!(render, RemoteRenderMode::Raw)
}

async fn wait_for_remote_call_cancel_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        let mut sigint = signal(SignalKind::interrupt()).expect("failed to install SIGINT handler");
        let mut sighup = signal(SignalKind::hangup()).expect("failed to install SIGHUP handler");

        tokio::select! {
            _ = sigterm.recv() => {},
            _ = sigint.recv() => {},
            _ = sighup.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

struct RawModeGuard {
    enabled: bool,
}

impl RawModeGuard {
    fn enable(enabled: bool) -> Self {
        if enabled {
            let _ = crossterm::terminal::enable_raw_mode();
        }
        Self { enabled }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

struct RemoteStdinForwarder {
    handle: tokio::task::JoinHandle<()>,
    _raw_mode: RawModeGuard,
}

impl RemoteStdinForwarder {
    fn abort(self) {
        self.handle.abort();
    }
}

fn spawn_remote_stdin_forwarder(
    caller: Arc<CallerRelayClient>,
    call_id: String,
    relay_token: String,
    transport: OpenCallTransportContext,
    raw_mode: bool,
) -> RemoteStdinForwarder {
    let raw_mode_guard = RawModeGuard::enable(raw_mode);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    std::thread::Builder::new()
        .name("bifrost-remote-stdin-reader".to_string())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0_u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .ok();

    let handle = tokio::spawn(async move {
        let mut seq = 1_u64;
        while let Some(bytes) = rx.recv().await {
            match encrypt_caller_input_frame(&transport, &call_id, seq, &bytes) {
                Ok(envelope_json) => {
                    if let Err(error) = caller
                        .post_call_input(&call_id, &relay_token, envelope_json)
                        .await
                    {
                        warn!(error = %error, call_id = %call_id, "failed to forward local stdin to remote call");
                        break;
                    }
                }
                Err(error) => {
                    warn!(error = %error, call_id = %call_id, "failed to encrypt remote stdin frame");
                    break;
                }
            }
            seq = seq.saturating_add(1);
        }
    });
    RemoteStdinForwarder {
        handle,
        _raw_mode: raw_mode_guard,
    }
}

fn classify_delete_grant_failure(
    status: reqwest::StatusCode,
    body: &str,
) -> Option<DeleteGrantOutcome> {
    if status == reqwest::StatusCode::NOT_FOUND || body.contains("grant_not_found") {
        return Some(DeleteGrantOutcome::AlreadyMissing);
    }
    None
}

fn get_hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn get_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into())
}

fn render_remote_base64_output(
    stdout: &str,
    output_path: &str,
    kind: &str,
) -> bifrost_core::Result<()> {
    let mut parsed: Value = serde_json::from_str(stdout)
        .map_err(|e| BifrostError::Config(format!("parse remote {kind} JSON: {e}")))?;
    crate::commands::remote_automation::write_base64_output_if_present(
        &mut parsed,
        output_path,
        kind,
    )?;
    let rendered = serde_json::to_string_pretty(&parsed)
        .map_err(|e| BifrostError::Config(format!("format remote {kind} JSON: {e}")))?;
    crate::commands::remote_automation::write_stdout_line_ignoring_broken_pipe(&rendered)
}

fn print_remote_result(command: &BuiltRemoteCommand, result: &CallResult) {
    if let Some(ref stdout) = result.stdout {
        if !stdout.is_empty() {
            match &command.render {
                RemoteRenderMode::Raw => {
                    use std::io::Write;
                    let mut out = std::io::stdout().lock();
                    let _ = out.write_all(stdout.as_bytes());
                    if !stdout.ends_with('\n') {
                        let _ = out.write_all(b"\n");
                    }
                }
                // Capture mode is consumed programmatically by the caller
                // (chunked transfer orchestrator); never echo it to stdout.
                RemoteRenderMode::Capture => {}
                RemoteRenderMode::File { op, json } => {
                    if *json {
                        let _ = if stdout.ends_with('\n') {
                            crate::commands::remote_automation::write_stdout_ignoring_broken_pipe(
                                stdout,
                            )
                        } else {
                            crate::commands::remote_automation::write_stdout_line_ignoring_broken_pipe(
                                stdout,
                            )
                        };
                    } else {
                        render_remote_file_human(*op, stdout);
                    }
                }
                RemoteRenderMode::Search { .. } => {}
                RemoteRenderMode::TrafficList { format, no_color } => {
                    if let Err(error) = render_traffic_list_body(stdout, *format, *no_color) {
                        eprintln!(
                            "{}",
                            format!("✗ Failed to render remote traffic list: {}", error)
                                .bright_red()
                        );
                    }
                }
                RemoteRenderMode::TrafficGet { format, no_color } => {
                    if let Err(error) = render_traffic_detail_body(stdout, *format, *no_color) {
                        eprintln!(
                            "{}",
                            format!("✗ Failed to render remote traffic detail: {}", error)
                                .bright_red()
                        );
                    }
                }
                RemoteRenderMode::Base64Output { output_path, kind } => {
                    if let Err(error) = render_remote_base64_output(stdout, output_path, kind) {
                        eprintln!(
                            "{}",
                            format!("✗ Failed to write remote {kind} output to '{output_path}': {error}")
                                .bright_red()
                        );
                    }
                }
            }
        }
    }

    if let Some(ref stderr) = result.stderr {
        if !stderr.is_empty() {
            eprint!("{stderr}");
            if !stderr.ends_with('\n') {
                eprintln!();
            }
            // For file ops, surface an actionable remediation hint based on the
            // structured `[file.xxx]` error code the server embeds in stderr.
            if matches!(command.render, RemoteRenderMode::File { .. }) {
                if let Some(hint) = remote_file_error_hint(stderr) {
                    eprintln!("  {} {}", "→".bright_yellow(), hint.bright_yellow());
                }
            }
        }
    }

    if result.cancelled {
        eprintln!(
            "{}",
            format!("Remote command '{}' cancelled by caller.", command.label).bright_yellow()
        );
        return;
    }

    if result.exit_code != 0 {
        eprintln!(
            "{}",
            format!(
                "Remote command '{}' exited with code {}{}",
                command.label,
                result.exit_code,
                if result.stderr.is_none() {
                    " (no error details received from remote)"
                } else {
                    ""
                }
            )
            .bright_red()
        );
    }
}

/// Map a structured `[file.xxx]` error code (embedded by the server in stderr)
/// to a one-line, actionable remediation hint for coding agents.
fn remote_file_error_hint(stderr: &str) -> Option<&'static str> {
    let code = stderr
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(code, _)| code.trim())?;
    let hint = match code {
        "file.out_of_scope" => {
            "Path is outside the granted roots. If this was /tmp, macOS may resolve it to \
             /private/tmp outside the policy; use `remote file scratch-dir` under the repo/cwd \
             or ask the target to add the path to FileAccessPolicy."
        }
        "file.op_not_permitted" => {
            "The active file policy does not allow this operation. For `read-many`, fall back to \
             repeated `remote file read` calls or ask the target to add the read_many op."
        }
        "file.anchor_not_found" => {
            "Anchor text not in file — likely changed between your read and write. \
             Re-`read` the file and re-anchor to the latest content."
        }
        "file.anchor_not_unique" => {
            "Anchor matched multiple times. Pass `expected_count` matching the actual \
             count, or use a more specific old_string."
        }
        "file.deny_pattern" => {
            "Path matched a policy `denies` rule (e.g. .ssh, .env, target/, *.pfx). The owner \
             deliberately excluded it; pick a different path — re-authorizing will NOT unblock it."
        }
        "file.permission_denied" => {
            "Write blocked because the grant is read-only (or recursive delete is disabled). \
             Ask the target to re-authorize with read-write File Access."
        }
        "file.already_exists" => {
            "Target already exists. For `mkdir`, drop it or add --parents (idempotent on existing \
             dirs); for `move`, pass --overwrite or choose a new destination."
        }
        "file.cross_device" => {
            "Source and destination are on different filesystems, so an atomic rename is impossible. \
             Use `file read` + `file write` to copy across the boundary instead of `move`."
        }
        "file.binary_not_allowed" => {
            "File looks binary. Re-run `read` with --allow-binary, or use `file hash` + chunked reads."
        }
        "file.sha_mismatch" => {
            "Optimistic-lock failed: the file changed since you read it. Re-run `read`, take the \
             fresh sha256/file_sha256, and retry with --base-sha256."
        }
        "file.not_found" => {
            "Path does not exist. Use `file write --create-parents` or `file mkdir --parents` first."
        }
        "file.is_a_directory" => "Target is a directory; switch to `file list`/`file delete --recursive`.",
        "file.not_a_directory" => "A path component is a file, not a directory; check the path.",
        "file.invalid_args" => {
            "Invalid arguments. For `edit`, line numbers are 1-based inclusive and must be within \
             the file; re-`read` to get current line numbers."
        }
        "file.invalid_regex" => "The search regex is invalid; check the pattern syntax.",
        "file.invalid_glob" => "The glob pattern is invalid; e.g. use '*.rs' or 'src/**/*.ts'.",
        "file.precondition_failed" => {
            "Patch context did not match the current file. Re-`read` the target and regenerate \
             the unified diff against the latest content."
        }
        _ => return None,
    };
    Some(hint)
}

/// Render a `file.*` JSON response into compact, human-friendly text for
/// terminals and coding agents. Falls back to printing the raw JSON if the
/// payload cannot be parsed, so no information is ever lost.
fn render_remote_file_human(op: RemoteFileOp, stdout: &str) {
    let trimmed = stdout.trim();
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => {
            print!("{stdout}");
            if !stdout.ends_with('\n') {
                println!();
            }
            return;
        }
    };

    match op {
        RemoteFileOp::Read => render_file_read_human(&value),
        RemoteFileOp::ReadMany => render_file_read_many_human(&value),
        RemoteFileOp::List => render_file_list_human(&value),
        RemoteFileOp::Stat => render_file_stat_human(&value),
        RemoteFileOp::Glob => render_file_glob_human(&value),
        RemoteFileOp::Find => render_file_find_human(&value),
        RemoteFileOp::Hash => render_file_hash_human(&value),
        RemoteFileOp::Outline => render_file_outline_human(&value),
        RemoteFileOp::Write | RemoteFileOp::Edit => render_file_write_human(op, &value),
        RemoteFileOp::Mkdir => render_file_mkdir_human(&value),
        RemoteFileOp::Move => render_file_move_human(&value),
        RemoteFileOp::Delete => render_file_delete_human(&value),
        RemoteFileOp::Patch => render_file_patch_human(&value),
    }
}

fn truncation_notice(op: RemoteFileOp) -> &'static str {
    match op {
        RemoteFileOp::Read => {
            "output truncated — fetch more with --offset/--limit or raise --max-bytes"
        }
        RemoteFileOp::List => "listing truncated — narrow the path or reduce --depth",
        RemoteFileOp::Glob => "results truncated — tighten the pattern or raise --max-matches",
        RemoteFileOp::Find => {
            "results truncated — tighten the regex/--glob/--path or raise --max-matches"
        }
        _ => "result truncated",
    }
}

fn print_truncation_hint(op: RemoteFileOp, value: &Value) {
    if value.get("truncated").and_then(Value::as_bool) == Some(true) {
        eprintln!(
            "  {} {}",
            "⚠".bright_yellow(),
            truncation_notice(op).bright_yellow()
        );
        // P1: when the server returned a resumable cursor, surface the exact
        // flag to fetch the next page rather than leaving the agent guessing.
        if let Some(nc) = value.get("next_cursor").and_then(Value::as_u64) {
            eprintln!(
                "  {} {}",
                "→".bright_cyan(),
                format!("more results available — re-run with --cursor {nc}").bright_cyan()
            );
        }
    }
}

fn render_file_read_human(value: &Value) {
    let decoded = value
        .get("content_b64")
        .and_then(Value::as_str)
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok());

    match decoded {
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(text) => {
                // Print content verbatim so it round-trips and pipes cleanly.
                print!("{text}");
                if !text.ends_with('\n') {
                    println!();
                }
            }
            Err(e) => {
                let len = e.as_bytes().len();
                eprintln!(
                    "{}",
                    format!(
                        "[binary content, {len} bytes — use --output json + decode content_b64, \
                         or `file hash`]"
                    )
                    .dimmed()
                );
            }
        },
        None => {
            print!("{value}");
            println!();
            return;
        }
    }

    // Footer with sha256 (for optimistic-lock edits) and size, on stderr so it
    // does not pollute piped file content on stdout.
    let sha = value
        .get("file_sha256")
        .and_then(Value::as_str)
        .or_else(|| value.get("sha256").and_then(Value::as_str));
    let total_lines = value.get("total_lines").and_then(Value::as_u64);
    let total_size = value.get("total_size").and_then(Value::as_u64);
    let mtime = value.get("mtime_unix").and_then(Value::as_u64);
    let mut parts: Vec<String> = Vec::new();
    if let Some(n) = total_lines {
        parts.push(format!("{n} lines"));
    }
    if let Some(n) = total_size {
        parts.push(format!("{n} bytes"));
    }
    if let Some(s) = sha {
        parts.push(format!("sha256={s}"));
    }
    if let Some(ts) = mtime {
        parts.push(format!("mtime_unix={ts}"));
    }
    if !parts.is_empty() {
        eprintln!("{}", format!("— {}", parts.join("  ")).dimmed());
    }
    // P1: surface mtime as RFC3339 on a dedicated stderr line so concurrent
    // editors can spot "this file was modified N seconds ago" without diffing
    // the structured JSON output.
    if let Some(mtime) = value.get("mtime_unix").and_then(Value::as_i64) {
        if let Some(rfc) = format_mtime_rfc3339(mtime) {
            eprintln!("{}", format!("— mtime={rfc}").dimmed());
        }
    }
    print_truncation_hint(RemoteFileOp::Read, value);
}

/// Format a Unix timestamp (seconds) as an RFC3339 UTC string. Returns `None`
/// if the timestamp is out of `chrono`'s representable range.
fn format_mtime_rfc3339(mtime_unix: i64) -> Option<String> {
    chrono::DateTime::<chrono::Utc>::from_timestamp(mtime_unix, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn render_file_read_many_human(value: &Value) {
    let files = match value.get("files").and_then(Value::as_array) {
        Some(f) => f,
        None => {
            println!("{value}");
            return;
        }
    };
    for f in files {
        let path = f.get("path").and_then(Value::as_str).unwrap_or("?");
        let ok = f.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !ok {
            let err = f
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("read failed");
            eprintln!("{}", format!("✗ {path}: {err}").red());
            continue;
        }
        let size = f.get("total_size").and_then(Value::as_u64).unwrap_or(0);
        let sha = f
            .get("file_sha256")
            .and_then(Value::as_str)
            .or_else(|| f.get("sha256").and_then(Value::as_str))
            .unwrap_or("");
        println!(
            "{}",
            format!("✓ {path}  ({size} bytes  sha256={sha})").green()
        );
    }
    let ok_count = value.get("ok_count").and_then(Value::as_u64).unwrap_or(0);
    let count = value.get("count").and_then(Value::as_u64).unwrap_or(0);
    eprintln!("{}", format!("— {ok_count}/{count} files read").dimmed());
}

fn render_file_list_human(value: &Value) {
    if let Some(entries) = value.get("entries").and_then(Value::as_array) {
        for e in entries {
            let kind = e.get("type").and_then(Value::as_str).unwrap_or("?");
            let path = e
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| e.get("name").and_then(Value::as_str))
                .unwrap_or("");
            let marker = match kind {
                "dir" => "/",
                "symlink" => "@",
                _ => "",
            };
            if let Some(tgt) = e.get("symlink_target").and_then(Value::as_str) {
                println!("{path}{marker} -> {tgt}");
            } else {
                println!("{path}{marker}");
            }
        }
        eprintln!("{}", format!("— {} entries", entries.len()).dimmed());
    } else {
        print!("{value}");
        println!();
    }
    print_truncation_hint(RemoteFileOp::List, value);
}

fn render_file_stat_human(value: &Value) {
    let kind = value.get("kind").and_then(Value::as_str).unwrap_or("?");
    let size = value.get("size").and_then(Value::as_u64).unwrap_or(0);
    println!("type: {kind}");
    println!("size: {size} bytes");
    if let Some(mode) = value.get("mode").and_then(Value::as_u64) {
        println!("mode: {:o}", mode);
    }
    if let Some(mtime) = value.get("mtime_unix").and_then(Value::as_u64) {
        println!("mtime_unix: {mtime}");
    }
    if let Some(tgt) = value.get("symlink_target").and_then(Value::as_str) {
        println!("symlink_target: {tgt}");
    }
    if let Some(sha) = value.get("sha256").and_then(Value::as_str) {
        println!("sha256: {sha}");
    }
}

fn render_file_glob_human(value: &Value) {
    if let Some(matches) = value.get("matches").and_then(Value::as_array) {
        for m in matches {
            if let Some(p) = m.as_str() {
                println!("{p}");
            }
        }
        eprintln!("{}", format!("— {} matches", matches.len()).dimmed());
    } else {
        print!("{value}");
        println!();
    }
    print_truncation_hint(RemoteFileOp::Glob, value);
}

fn render_file_find_human(value: &Value) {
    if let Some(matches) = value.get("matches").and_then(Value::as_array) {
        for m in matches {
            let path = m.get("path").and_then(Value::as_str).unwrap_or("");
            let line = m.get("line").and_then(Value::as_u64).unwrap_or(0);
            let col = m.get("column").and_then(Value::as_u64).unwrap_or(0);
            let preview = m.get("preview").and_then(Value::as_str).unwrap_or("");
            println!("{path}:{line}:{col}: {preview}");
            if let Some(ctx) = m.get("context").and_then(Value::as_array) {
                for c in ctx {
                    let cl = c.get("line").and_then(Value::as_u64).unwrap_or(0);
                    let content = c.get("content").and_then(Value::as_str).unwrap_or("");
                    println!("  {cl}| {content}");
                }
            }
        }
        eprintln!("{}", format!("— {} matches", matches.len()).dimmed());
    } else {
        print!("{value}");
        println!();
    }
    print_truncation_hint(RemoteFileOp::Find, value);
}

fn render_file_hash_human(value: &Value) {
    let algo = value
        .get("algo")
        .and_then(Value::as_str)
        .unwrap_or("sha256");
    let hex = value.get("hex").and_then(Value::as_str).unwrap_or("");
    println!("{algo}: {hex}");
    if let Some(size) = value.get("size").and_then(Value::as_u64) {
        eprintln!("{}", format!("— {size} bytes").dimmed());
    }
}

fn render_file_outline_human(value: &Value) {
    let lang = value
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if let Some(symbols) = value.get("symbols").and_then(Value::as_array) {
        for s in symbols {
            let kind = s.get("kind").and_then(Value::as_str).unwrap_or("");
            let line = s.get("line").and_then(Value::as_u64).unwrap_or(0);
            let sig = s
                .get("signature")
                .and_then(Value::as_str)
                .or_else(|| s.get("name").and_then(Value::as_str))
                .unwrap_or("");
            println!("{:>5}  {:<10} {}", line, kind, sig);
        }
        let truncated = value
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let note = if truncated {
            format!("— {} symbols ({}, truncated)", symbols.len(), lang)
        } else {
            format!("— {} symbols ({})", symbols.len(), lang)
        };
        eprintln!("{}", note.dimmed());
    } else {
        print!("{value}");
        println!();
    }
}

fn render_file_write_human(op: RemoteFileOp, value: &Value) {
    let verb = if op == RemoteFileOp::Edit {
        "Edited"
    } else {
        "Wrote"
    };
    let path = value.get("path").and_then(Value::as_str).unwrap_or("");
    let bytes = value
        .get("bytes_written")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    println!("{} {} ({} bytes)", verb.green(), path, bytes);
    if let Some(n) = value.get("applied_edits").and_then(Value::as_u64) {
        println!("  {n} edit(s) applied");
    }
    if let Some(sha) = value.get("sha256").and_then(Value::as_str) {
        eprintln!("{}", format!("— sha256={sha}").dimmed());
    }
}

fn render_file_mkdir_human(value: &Value) {
    let path = value.get("path").and_then(Value::as_str).unwrap_or("");
    println!("{} {}", "Created".green(), path);
}

fn render_file_move_human(value: &Value) {
    let from = value.get("from").and_then(Value::as_str).unwrap_or("");
    let to = value.get("to").and_then(Value::as_str).unwrap_or("");
    println!("{} {} -> {}", "Moved".green(), from, to);
}

fn render_file_delete_human(value: &Value) {
    let path = value.get("path").and_then(Value::as_str).unwrap_or("");
    println!("{} {}", "Deleted".green(), path);
}

fn render_file_patch_human(value: &Value) {
    if let Some(files) = value.get("files").and_then(Value::as_array) {
        for f in files {
            let path = f.get("path").and_then(Value::as_str).unwrap_or("");
            let from = f.get("from").and_then(Value::as_str).unwrap_or("");
            let to = f.get("to").and_then(Value::as_str).unwrap_or("");
            if f.get("deleted").and_then(Value::as_bool) == Some(true) {
                println!("{} {}", "deleted".red(), path);
            } else if f.get("renamed").and_then(Value::as_bool) == Some(true) {
                println!("{} {} -> {}", "renamed".green(), from, to);
            } else if f.get("copied").and_then(Value::as_bool) == Some(true) {
                let bytes = f.get("bytes_written").and_then(Value::as_u64).unwrap_or(0);
                println!("{} {} -> {} ({} bytes)", "copied".green(), from, to, bytes);
            } else {
                let bytes = f.get("bytes_written").and_then(Value::as_u64).unwrap_or(0);
                println!("{} {} ({} bytes)", "patched".green(), path, bytes);
            }
        }
        eprintln!("{}", format!("— {} file(s)", files.len()).dimmed());
    } else {
        print!("{value}");
        println!();
    }
}

const CALLER_HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

struct CallerHttpState {
    client: reqwest::Client,
    native_generation: Option<u64>,
}

#[derive(Clone)]
struct CallerRelayClient {
    http: Arc<parking_lot::RwLock<CallerHttpState>>,
    base_url: String,
    relay_headers: HeaderMap,
}

type CallerRelayClientCacheKey = (String, bool, Option<String>);

static CACHED_CALLER_RELAY_CLIENTS: LazyLock<
    parking_lot::Mutex<HashMap<CallerRelayClientCacheKey, CallerRelayClient>>,
> = LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

fn cached_caller_relay_client(
    base_url: &str,
    allow_insecure_http: bool,
) -> bifrost_core::Result<CallerRelayClient> {
    let validated_url = validate_relay_url(base_url, allow_insecure_http)?;
    let headers_env = std::env::var(REMOTE_RELAY_HEADERS_ENV).ok();
    let key = (validated_url.clone(), allow_insecure_http, headers_env);
    let cached = CACHED_CALLER_RELAY_CLIENTS.lock().get(&key).cloned();
    if let Some(existing) = cached {
        let generation = existing.http.read().native_generation;
        if generation.is_none() || generation == cached_native_certificate_generation() {
            return Ok(existing);
        }
    }
    let created = CallerRelayClient::try_new(&validated_url, allow_insecure_http)?;
    CACHED_CALLER_RELAY_CLIENTS
        .lock()
        .insert(key, created.clone());
    Ok(created)
}

fn build_caller_http_client(force_native_certs: bool) -> bifrost_core::Result<CallerHttpState> {
    let (builder, native_generation) =
        remote_relay_client_builder_with_generation(force_native_certs);
    let client = builder
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| BifrostError::Network(format!("failed to build caller http client: {e}")))?;
    Ok(CallerHttpState {
        client,
        native_generation,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeleteGrantOutcome {
    Deleted,
    AlreadyMissing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CallerInfo {
    fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    caller_pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    os_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_ephemeral_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_auth_proof: Option<SshAuthProof>,
}

fn build_caller_info(caller_identity: &CallerPopIdentity, label: Option<String>) -> CallerInfo {
    let hostname = get_hostname();
    let username = get_username();
    let caller_pubkey_b64 = pop::caller_pubkey_b64(&caller_identity.key_pair);
    let caller_fingerprint = caller_pubkey_fingerprint(&caller_pubkey_b64)
        .unwrap_or_else(|_| caller_identity.caller_fingerprint.clone());
    CallerInfo {
        fingerprint: caller_fingerprint,
        caller_pubkey: Some(caller_pubkey_b64),
        display_name: Some(label.clone().unwrap_or_else(|| hostname.clone())),
        user_agent: Some(CALLER_USER_AGENT.to_string()),
        platform: Some(std::env::consts::OS.to_string()),
        hostname: Some(hostname),
        username: Some(username),
        label,
        os_version: get_os_version(),
        arch: Some(std::env::consts::ARCH.to_string()),
        caller_ephemeral_sig: None,
        ssh_auth_proof: None,
    }
}

fn get_os_version() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|o| {
                if o.status.success() {
                    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
                } else {
                    None
                }
            })
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|content| {
                content
                    .lines()
                    .find(|line| line.starts_with("PRETTY_NAME="))
                    .map(|line| {
                        line.trim_start_matches("PRETTY_NAME=")
                            .trim_matches('"')
                            .to_string()
                    })
            })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StartPairingRequest {
    pair_code: String,
    caller_info: CallerInfo,
    caller_pubkey: String,
    caller_ephemeral_pub: String,
    // P0-A: Ed25519 signature (base64) over the caller ephemeral pubkey, made
    // with the caller PoP long-term key. Always populated by this build so the
    // target can enforce ephemeral-key authentication (anti relay-MITM).
    #[serde(skip_serializing_if = "Option::is_none")]
    caller_ephemeral_sig: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StartPairingResponse {
    pairing_id: String,
    watch_token: String,
    client_instance_id: String,
    #[serde(default)]
    approval_sse_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairingWatchResult {
    status: String,
    #[serde(default)]
    claim_token: Option<String>,
    #[serde(default)]
    claim_expires_at: Option<String>,
    #[serde(default)]
    grant_summary: Option<GrantSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshChallengeRequest {
    device_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshChallengeResponse {
    challenge_id: String,
    challenge: String,
    #[serde(default)]
    expires_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshConnectRequest {
    device_code: String,
    challenge_id: String,
    signature: String,
    timestamp: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caller_info: Option<CallerInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caller_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_ephemeral_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_auth_proof: Option<SshAuthProof>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshConnectResponse {
    connect_id: String,
    relay_token: String,
    #[serde(default)]
    expires_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshConnectResult {
    status: String,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    caller_fingerprint: Option<String>,
    #[serde(default)]
    grant_mode: Option<String>,
    #[serde(default)]
    client_instance_id: Option<String>,
    #[serde(default)]
    caller_ephemeral_pub: Option<String>,
    #[serde(default)]
    client_ephemeral_pub: Option<String>,
    #[serde(default)]
    client_long_term_pubkey: Option<String>,
    #[serde(default)]
    client_ephemeral_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_secret_encrypted: Option<String>,
    #[serde(default)]
    grant_session_token: Option<String>,
    #[serde(default)]
    grant_session_expires_at: Option<String>,
    #[serde(default)]
    grant_summary: Option<GrantSummary>,
    #[serde(default)]
    claim_token: Option<String>,
    #[serde(default)]
    claim_expires_at: Option<String>,
}
struct LoadedSshKey {
    key_pair: Ed25519KeyPair,
    device_code: String,
    ssh_key_fingerprint: String,
    source_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GrantInfo {
    #[serde(default)]
    grant_id: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    grant_session_token: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    grant_summary: Option<GrantSummary>,
    #[serde(default)]
    caller_ephemeral_pub: Option<String>,
    #[serde(default)]
    client_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_secret_encrypted: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GrantSummary {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    file_access: Option<String>,
    #[serde(default)]
    computer_use: Option<String>,
    #[serde(default)]
    browser_use: Option<String>,
    #[serde(default)]
    client_ephemeral_pub: Option<String>,
    #[serde(default)]
    client_long_term_pubkey: Option<String>,
    #[serde(default)]
    client_ephemeral_sig: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenCallRequest {
    call_id: String,
    client_instance_id: String,
    command_summary: OpenCallCommandSummary,
    command_kind: CommandKind,
    command_encrypted: EncryptedPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    pty_enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenCallResponse {
    call_id: String,
    relay_token: String,
}

#[derive(Debug)]
#[allow(dead_code)]
pub enum StreamingSubscriptionOutcome {
    /// The call finished with a terminal Done frame.
    Completed {
        exit_code: i32,
        duration_ms: Option<u64>,
        digest_ok: bool,
    },
    /// The executor emitted a Reconnect advisory or we observed a mid-stream
    /// disconnect that can be resumed; caller should reopen a new SSE
    /// subscription with these offsets.
    ReconnectNeeded {
        stdout_offset: u64,
        stderr_offset: u64,
        reason: String,
    },
    /// The SSE stream closed or errored without a terminal frame; caller
    /// should decide whether to resume or surface as a hard failure.
    Disconnected { reason: String },
    /// The executor emitted an Error frame; treat as a non-resumable failure.
    ErrorFrame { code: String, message: String },
    /// The status channel reported the call was cancelled.
    Cancelled,
}

#[derive(Debug, Clone, Default)]
struct CallResult {
    exit_code: i32,
    stdout: Option<String>,
    stderr: Option<String>,
    duration_ms: Option<u64>,
    cancelled: bool,
}

#[derive(Debug, Clone)]
struct JobTerminalStatus {
    status: String,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RelayApiResponse<T> {
    code: i32,
    #[serde(default)]
    message: Option<String>,
    data: Option<T>,
}

impl CallerRelayClient {
    fn try_new(base_url: &str, allow_insecure_http: bool) -> bifrost_core::Result<Self> {
        let validated_url = validate_relay_url(base_url, allow_insecure_http)?;
        let client = build_caller_http_client(false)?;
        let relay_headers = remote_relay_headers_from_env().unwrap_or_else(|error| {
            warn!(
                env = REMOTE_RELAY_HEADERS_ENV,
                error = %error,
                "ignoring invalid remote relay header configuration"
            );
            HeaderMap::new()
        });

        Ok(Self {
            http: Arc::new(parking_lot::RwLock::new(client)),
            base_url: validated_url,
            relay_headers,
        })
    }

    #[cfg(test)]
    fn new(base_url: &str) -> Self {
        Self::try_new(base_url, false).expect("test relay url must be valid https or loopback http")
    }

    fn current_client(&self) -> reqwest::Client {
        self.http.read().client.clone()
    }

    fn upgrade_to_native_certs(&self) -> bool {
        let mut state = self.http.write();
        if state.native_generation.is_some() {
            return false;
        }
        let Ok(upgraded) = build_caller_http_client(true) else {
            return false;
        };
        *state = upgraded;
        true
    }

    async fn send_with_tls_fallback<F>(
        &self,
        build: F,
    ) -> std::result::Result<reqwest::Response, reqwest::Error>
    where
        F: Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    {
        let client = self.current_client();
        match build(&client).send().await {
            Ok(response) => Ok(response),
            Err(error) if is_unknown_ca_tls_error(&error) && self.upgrade_to_native_certs() => {
                debug!(
                    "retrying remote relay request after lazy-loading native system root certificates"
                );
                let upgraded = self.current_client();
                build(&upgraded).send().await
            }
            Err(error) => Err(error),
        }
    }

    fn post_with_client(&self, client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
        apply_remote_relay_headers(client.post(url), &self.relay_headers)
            .timeout(CALLER_HTTP_REQUEST_TIMEOUT)
    }

    fn sse_get_with_client(&self, client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
        apply_remote_relay_headers(client.get(url), &self.relay_headers)
            .header(ACCEPT_ENCODING, "identity")
            .header(reqwest::header::CACHE_CONTROL, "no-transform")
    }

    async fn delete_grant(
        &self,
        conn: &LocalConnection,
        caller_identity: &CallerPopIdentity,
    ) -> bifrost_core::Result<DeleteGrantOutcome> {
        let token = decrypt_grant_session_token(conn)?;
        let url = format!("{}/v5/remote-invoke/grants/revoke", self.base_url);
        let body = pop::sign_envelope(
            serde_json::json!({
                "client_instance_id": conn.client_instance_id,
            }),
            &caller_identity.key_pair,
        )?;
        let response = self
            .send_with_tls_fallback(|http| {
                self.post_with_client(http, &url)
                    .header("Authorization", format!("Bearer {token}"))
                    .json(&body)
            })
            .await
            .map_err(|e| BifrostError::Network(format!("delete grant failed: {e}")))?;

        let status = response.status();
        if status.is_success() {
            return Ok(DeleteGrantOutcome::Deleted);
        }

        let body = response.text().await.unwrap_or_default();
        if classify_delete_grant_failure(status, &body) == Some(DeleteGrantOutcome::AlreadyMissing)
        {
            return Ok(DeleteGrantOutcome::AlreadyMissing);
        }

        Err(BifrostError::Network(format!(
            "delete grant failed with status {status}: {}",
            truncate(&body, 500)
        )))
    }

    async fn find_reusable_grant(
        &self,
        client_instance_id: &str,
        caller_identity: &CallerPopIdentity,
        saved_connection: Option<&LocalConnection>,
    ) -> bifrost_core::Result<Option<GrantInfo>> {
        let pending_transport = if saved_connection.is_some() {
            None
        } else {
            Some(PendingCallerTransport::generate()?)
        };
        let caller_ephemeral_pub = saved_connection
            .and_then(|conn| conn.caller_ephemeral_pub.clone())
            .or_else(|| pending_transport.as_ref().map(|t| t.caller_ephemeral_pub.clone()))
            .ok_or_else(|| {
                BifrostError::Config(
                    "saved connection is missing caller_ephemeral_pub; reconnect to refresh authorization"
                        .to_string(),
                )
            })?;
        let url = format!("{}/v5/remote-invoke/grants/lookup", self.base_url);
        let body = pop::sign_envelope(
            serde_json::json!({
                "client_instance_id": client_instance_id,
                "caller_ephemeral_pub": caller_ephemeral_pub,
            }),
            &caller_identity.key_pair,
        )?;

        let response = self
            .send_with_tls_fallback(|http| self.post_with_client(http, &url).json(&body))
            .await
            .map_err(|e| BifrostError::Network(format!("find reusable grant failed: {e}")))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            let body = response.text().await.unwrap_or_default();
            if body.contains("grant_not_found") {
                return Ok(None);
            }
            return Err(BifrostError::Network(format!(
                "find_reusable_grant failed with status 404: {}",
                truncate(&body, 500)
            )));
        }

        let data: Value = self
            .parse_response_data(response, "find_reusable_grant")
            .await?;
        if data.is_null() {
            return Ok(None);
        }
        let session: GrantInfo = serde_json::from_value(data)
            .map_err(|e| BifrostError::Network(format!("parse grant session failed: {e}")))?;
        let client_ephemeral_pub = session
            .grant_summary
            .as_ref()
            .and_then(|summary| summary.client_ephemeral_pub.as_deref())
            .or(session.client_ephemeral_pub.as_deref())
            .ok_or_else(|| {
                BifrostError::Network(
                    "find_reusable_grant response missing client_ephemeral_pub".to_string(),
                )
            })?;
        let transport = if let Some(conn) = saved_connection {
            let saved_client_pub = conn.client_ephemeral_pub.as_deref().ok_or_else(|| {
                BifrostError::Config(
                    "saved connection is missing client_ephemeral_pub; reconnect to refresh authorization"
                        .to_string(),
                )
            })?;
            if saved_client_pub != client_ephemeral_pub {
                return Err(BifrostError::Config(
                    "relay grant client_ephemeral_pub does not match saved encrypted transport context; reconnect required"
                        .to_string(),
                ));
            }
            StoredTransportContext {
                caller_ephemeral_pub: conn.caller_ephemeral_pub.clone().ok_or_else(|| {
                    BifrostError::Config(
                        "saved connection is missing caller_ephemeral_pub; reconnect to refresh authorization"
                            .to_string(),
                    )
                })?,
                client_ephemeral_pub: saved_client_pub.to_string(),
                shared_secret_encrypted: conn.shared_secret_encrypted.clone().ok_or_else(|| {
                    BifrostError::Config(
                        "saved connection is missing encrypted transport secret; reconnect to refresh authorization"
                            .to_string(),
                    )
                })?,
            }
        } else {
            pending_transport
                .expect("pending transport exists without saved connection")
                .finalize(client_ephemeral_pub)?
        };
        let grant = GrantInfo {
            grant_id: saved_connection
                .map(|conn| conn.grant_id.clone())
                .unwrap_or_default(),
            status: "active".to_string(),
            grant_session_token: session.grant_session_token,
            expires_at: session.expires_at,
            grant_summary: session.grant_summary,
            caller_ephemeral_pub: Some(transport.caller_ephemeral_pub),
            client_ephemeral_pub: Some(transport.client_ephemeral_pub),
            shared_secret_encrypted: Some(transport.shared_secret_encrypted),
        };
        Ok(Some(grant))
    }

    async fn start_pairing(
        &self,
        req: &StartPairingRequest,
    ) -> bifrost_core::Result<StartPairingResponse> {
        let url = format!("{}/v5/remote-invoke/pairings/start", self.base_url);
        let response = self
            .send_with_tls_fallback(|http| self.post_with_client(http, &url).json(req))
            .await
            .map_err(|e| BifrostError::Network(format!("start pairing failed: {e}")))?;

        self.parse_response_typed(response, "start_pairing").await
    }

    async fn watch_pairing(
        &self,
        pairing_id: &str,
        watch_token: &str,
    ) -> bifrost_core::Result<PairingWatchResult> {
        // F-06: Pass watch_token exclusively via Authorization Bearer header so it
        // never leaks into relay/proxy URL access logs or Referer headers.
        let url = format!(
            "{}/v5/remote-invoke/pairings/{}/watch",
            self.base_url, pairing_id,
        );

        let response = self
            .send_with_tls_fallback(|http| {
                self.sse_get_with_client(http, &url)
                    .header("Authorization", format!("Bearer {watch_token}"))
            })
            .await
            .map_err(|e| BifrostError::Network(format!("watch pairing failed: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "watch pairing returned {status}: {body}"
            )));
        }

        let mut stream = response.bytes_stream();
        let timeout = tokio::time::sleep(Duration::from_secs(PAIRING_WATCH_TIMEOUT_SECS));
        tokio::pin!(timeout);

        let mut event_name = String::new();
        let mut data_buf = String::new();
        let mut partial_line = String::new();

        loop {
            tokio::select! {
                _ = &mut timeout => {
                    return Err(BifrostError::Config("pairing approval timed out".to_string()));
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            let text = String::from_utf8_lossy(&bytes);
                            partial_line.push_str(&text);

                            while let Some(pos) = partial_line.find('\n') {
                                let line = partial_line[..pos].trim_end_matches('\r').to_string();
                                partial_line = partial_line[pos + 1..].to_string();

                                if line.is_empty() {
                                    if !event_name.is_empty() && !data_buf.is_empty() {
                                        debug!(event = %event_name, "pairing SSE event");
                                        match event_name.as_str() {
                                            "decision" | "approved" | "rejected" | "status" => {
                                                if let Ok(v) = serde_json::from_str::<Value>(&data_buf) {
                                                    let status = v.get("status")
                                                        .or_else(|| v.get("decision"))
                                                        .or_else(|| v.get("type"))
                                                        .and_then(|s| s.as_str())
                                                        .unwrap_or(&event_name)
                                                        .to_string();
                                                    let claim_token = v.get("claim_token")
                                                        .and_then(|g| g.as_str())
                                                        .map(|s| s.to_string());
                                                    let claim_expires_at = v.get("claim_expires_at")
                                                        .and_then(|g| g.as_str())
                                                        .map(|s| s.to_string());
                                                    let grant_summary = v.get("grant_summary")
                                                        .cloned()
                                                        .and_then(|summary| serde_json::from_value(summary).ok());

                                                    if status == "approved" || status == "rejected" || status == "expired" || status == "cancelled" {
                                                        return Ok(PairingWatchResult {
                                                            status,
                                                            claim_token,
                                                            claim_expires_at,
                                                            grant_summary,
                                                        });
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    event_name.clear();
                                    data_buf.clear();
                                } else if let Some(ev) = line.strip_prefix("event:") {
                                    event_name = ev.trim().to_string();
                                } else if let Some(d) = line.strip_prefix("data:") {
                                    if !data_buf.is_empty() {
                                        data_buf.push('\n');
                                    }
                                    data_buf.push_str(d.trim());
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return Err(BifrostError::Network(format!("pairing watch SSE error: {e}")));
                        }
                        None => {
                            return Err(BifrostError::Network("pairing watch stream closed unexpectedly".to_string()));
                        }
                    }
                }
            }
        }
    }

    async fn claim_grant(
        &self,
        client_instance_id: &str,
        pair_code: &str,
        claim_token: &str,
        pending_transport: PendingCallerTransport,
        caller_identity: &CallerPopIdentity,
    ) -> bifrost_core::Result<GrantInfo> {
        let url = format!("{}/v5/remote-invoke/grants/claim", self.base_url);
        let body = pop::sign_envelope(
            serde_json::json!({
                "client_instance_id": client_instance_id,
                "pair_code": pair_code,
                "claim_token": claim_token,
                "caller_ephemeral_pub": pending_transport.caller_ephemeral_pub.clone(),
            }),
            &caller_identity.key_pair,
        )?;
        let response = self
            .send_with_tls_fallback(|http| self.post_with_client(http, &url).json(&body))
            .await
            .map_err(|e| BifrostError::Network(format!("claim grant failed: {e}")))?;
        let data: Value = self.parse_response_data(response, "claim_grant").await?;
        let session: GrantInfo = serde_json::from_value(data)
            .map_err(|e| BifrostError::Network(format!("parse grant claim failed: {e}")))?;
        let client_ephemeral_pub = session
            .grant_summary
            .as_ref()
            .and_then(|summary| summary.client_ephemeral_pub.as_deref())
            .ok_or_else(|| {
                BifrostError::Network(
                    "claim_grant response missing client_ephemeral_pub".to_string(),
                )
            })?;
        let transport = pending_transport.finalize(client_ephemeral_pub)?;
        Ok(GrantInfo {
            grant_id: String::new(),
            status: "active".to_string(),
            grant_session_token: session.grant_session_token,
            expires_at: session.expires_at,
            grant_summary: session.grant_summary,
            caller_ephemeral_pub: Some(transport.caller_ephemeral_pub),
            client_ephemeral_pub: Some(transport.client_ephemeral_pub),
            shared_secret_encrypted: Some(transport.shared_secret_encrypted),
        })
    }

    async fn redeem_ssh_claim(
        &self,
        client_instance_id: &str,
        claim_token: &str,
        pending_transport: PendingCallerTransport,
        caller_identity: &CallerPopIdentity,
    ) -> bifrost_core::Result<GrantInfo> {
        let url = format!("{}/v5/remote-invoke/grants/ssh-claim", self.base_url);
        let body = pop::sign_envelope(
            serde_json::json!({
                "client_instance_id": client_instance_id,
                "claim_token": claim_token,
                "caller_ephemeral_pub": pending_transport.caller_ephemeral_pub.clone(),
            }),
            &caller_identity.key_pair,
        )?;
        let response = self
            .send_with_tls_fallback(|http| self.post_with_client(http, &url).json(&body))
            .await
            .map_err(|e| BifrostError::Network(format!("redeem ssh claim failed: {e}")))?;
        let data: Value = self
            .parse_response_data(response, "redeem_ssh_claim")
            .await?;
        let session: GrantInfo = serde_json::from_value(data)
            .map_err(|e| BifrostError::Network(format!("parse ssh claim response failed: {e}")))?;
        let client_ephemeral_pub = session
            .grant_summary
            .as_ref()
            .and_then(|summary| summary.client_ephemeral_pub.as_deref())
            .ok_or_else(|| {
                BifrostError::Network(
                    "redeem_ssh_claim response missing client_ephemeral_pub".to_string(),
                )
            })?;
        let transport = pending_transport.finalize(client_ephemeral_pub)?;
        Ok(GrantInfo {
            grant_id: String::new(),
            status: "active".to_string(),
            grant_session_token: session.grant_session_token,
            expires_at: session.expires_at,
            grant_summary: session.grant_summary,
            caller_ephemeral_pub: Some(transport.caller_ephemeral_pub),
            client_ephemeral_pub: Some(transport.client_ephemeral_pub),
            shared_secret_encrypted: Some(transport.shared_secret_encrypted),
        })
    }

    async fn open_call(
        &self,
        req: &OpenCallRequest,
        grant_session_token: &str,
        caller_identity: &CallerPopIdentity,
    ) -> bifrost_core::Result<OpenCallResponse> {
        let url = format!("{}/v5/remote-invoke/calls/open", self.base_url);
        let body = pop::sign_envelope(
            serde_json::to_value(req).map_err(|e| {
                BifrostError::Config(format!("serialize open_call body failed: {e}"))
            })?,
            &caller_identity.key_pair,
        )?;
        let response = self
            .send_with_tls_fallback(|http| {
                self.post_with_client(http, &url)
                    .header("Authorization", format!("Bearer {grant_session_token}"))
                    .json(&body)
            })
            .await
            .map_err(|e| BifrostError::Network(format!("open call failed: {e}")))?;

        self.parse_response_typed(response, "open_call").await
    }

    async fn cancel_call(&self, call_id: &str, relay_token: &str) -> bifrost_core::Result<()> {
        let url = format!(
            "{}/v4/remote-invoke/calls/{}/cancel",
            self.base_url, call_id
        );
        let response = self
            .send_with_tls_fallback(|http| {
                self.post_with_client(http, &url)
                    .header("Authorization", format!("Bearer {relay_token}"))
            })
            .await
            .map_err(|e| BifrostError::Network(format!("cancel call failed: {e}")))?;

        let _ = self.parse_response_data(response, "cancel_call").await?;
        Ok(())
    }

    async fn post_call_input(
        &self,
        call_id: &str,
        relay_token: &str,
        envelope_json: String,
    ) -> bifrost_core::Result<()> {
        let url = format!("{}/v4/remote-invoke/calls/{}/input", self.base_url, call_id);
        let response = self
            .send_with_tls_fallback(|http| {
                self.post_with_client(http, &url)
                    .header("Authorization", format!("Bearer {relay_token}"))
                    .json(&serde_json::json!({ "envelope_json": envelope_json }))
            })
            .await
            .map_err(|e| BifrostError::Network(format!("post call input failed: {e}")))?;

        let _ = self
            .parse_response_data(response, "post_call_input")
            .await?;
        Ok(())
    }

    async fn request_ssh_challenge(
        &self,
        device_code: &str,
    ) -> bifrost_core::Result<SshChallengeResponse> {
        let url = format!("{}/v4/remote-invoke/ssh/challenge", self.base_url);
        let response = self
            .send_with_tls_fallback(|http| {
                self.post_with_client(http, &url)
                    .json(&SshChallengeRequest {
                        device_code: device_code.to_string(),
                    })
            })
            .await
            .map_err(|e| BifrostError::Network(format!("ssh challenge failed: {e}")))?;

        self.parse_response_typed(response, "ssh_challenge").await
    }

    async fn ssh_connect(
        &self,
        req: &SshConnectRequest,
    ) -> bifrost_core::Result<SshConnectResponse> {
        let url = format!("{}/v4/remote-invoke/ssh/connect", self.base_url);
        let response = self
            .send_with_tls_fallback(|http| self.post_with_client(http, &url).json(req))
            .await
            .map_err(|e| BifrostError::Network(format!("ssh connect failed: {e}")))?;

        self.parse_response_typed(response, "ssh_connect").await
    }

    async fn watch_ssh_connect_result(
        &self,
        connect_id: &str,
        relay_token: &str,
    ) -> bifrost_core::Result<SshConnectResult> {
        let url = format!(
            "{}/v4/remote-invoke/calls/{}/events",
            self.base_url, connect_id
        );

        let response = self
            .send_with_tls_fallback(|http| {
                self.sse_get_with_client(http, &url)
                    .header("Authorization", format!("Bearer {relay_token}"))
            })
            .await
            .map_err(|e| BifrostError::Network(format!("watch ssh connect failed: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "watch_ssh_connect_result returned {status}: {body}"
            )));
        }

        let mut stream = response.bytes_stream();
        let timeout = tokio::time::sleep(Duration::from_secs(SSH_CONNECT_TIMEOUT_SECS));
        tokio::pin!(timeout);

        let mut event_name = String::new();
        let mut data_buf = String::new();
        let mut partial_line = String::new();

        loop {
            tokio::select! {
                _ = &mut timeout => {
                    return Err(BifrostError::Config("ssh connect approval timed out".to_string()));
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            let text = String::from_utf8_lossy(&bytes);
                            partial_line.push_str(&text);

                            while let Some(pos) = partial_line.find('\n') {
                                let line = partial_line[..pos].trim_end_matches('\r').to_string();
                                partial_line = partial_line[pos + 1..].to_string();

                                if line.is_empty() {
                                    if event_name == "ssh_connect_result" && !data_buf.is_empty() {
                                        return serde_json::from_str(&data_buf).map_err(|e| {
                                            BifrostError::Network(format!(
                                                "parse ssh_connect_result failed: {e}"
                                            ))
                                        });
                                    }
                                    event_name.clear();
                                    data_buf.clear();
                                } else if let Some(ev) = line.strip_prefix("event:") {
                                    event_name = ev.trim().to_string();
                                } else if let Some(d) = line.strip_prefix("data:") {
                                    if !data_buf.is_empty() {
                                        data_buf.push('\n');
                                    }
                                    data_buf.push_str(d.trim());
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return Err(BifrostError::Network(format!("ssh connect SSE error: {e}")));
                        }
                        None => {
                            return Err(BifrostError::Network(
                                "ssh connect stream closed unexpectedly".to_string(),
                            ));
                        }
                    }
                }
            }
        }
    }

    async fn subscribe_call_events(
        &self,
        call_id: &str,
        relay_token: &str,
        transport: &OpenCallTransportContext,
        render_mode: &RemoteRenderMode,
        timeout_secs: u64,
    ) -> bifrost_core::Result<CallResult> {
        let url = format!(
            "{}/v4/remote-invoke/calls/{}/events",
            self.base_url, call_id
        );

        let response = self
            .send_with_tls_fallback(|http| {
                self.sse_get_with_client(http, &url)
                    .header("Authorization", format!("Bearer {relay_token}"))
            })
            .await
            .map_err(|e| BifrostError::Network(format!("subscribe call events failed: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "call events returned {status}: {body}"
            )));
        }

        let mut stream = response.bytes_stream();
        // PR #5a: idle deadline resets on each frame; see pulse() below.
        let idle = Duration::from_secs(timeout_secs);
        let mut timeout = Box::pin(tokio::time::sleep(idle));

        let mut event_name = String::new();
        let mut data_buf = String::new();
        let mut partial_line = String::new();
        let mut stdout_parts: Vec<String> = Vec::new();
        let mut next_expected_seq: u64 = 1;
        let mut pending_frames: BTreeMap<u64, String> = BTreeMap::new();
        let mut stdout_hasher = DigestContext::new(&SHA256);
        let mut received_frame_count: u64 = 0;
        let mut authenticated_exit: Option<EncryptedExitPayload> = None;
        let mut exit_received = false;
        let mut search_renderer = RemoteSearchRenderer::from_render_mode(render_mode);
        let has_search_renderer = search_renderer.is_some();
        let stream_stdout = should_stream_remote_render(render_mode);
        const MAX_PENDING_STDOUT_REORDER_FRAMES: usize = 2048;

        let finalize_if_complete = |exit: &EncryptedExitPayload,
                                    received_count: u64,
                                    pending: &BTreeMap<u64, String>,
                                    hasher: &DigestContext,
                                    stdout_parts: &[String]|
         -> bifrost_core::Result<Option<CallResult>> {
            let total_frames = exit.total_frames.ok_or_else(|| {
                BifrostError::Config(
                    "encrypted exit payload missing total_frames; refusing unverified stream"
                        .to_string(),
                )
            })?;
            let expected_sha256 = exit.stdout_sha256.as_deref().ok_or_else(|| {
                BifrostError::Config(
                    "encrypted exit payload missing stdout_sha256; refusing unverified stream"
                        .to_string(),
                )
            })?;
            if received_count > total_frames || pending.keys().any(|&seq| seq > total_frames) {
                return Err(BifrostError::Config(format!(
                    "encrypted stdout frame count/seq exceeded authenticated total_frames ({total_frames})"
                )));
            }
            if received_count < total_frames || !pending.is_empty() {
                return Ok(None);
            }
            let actual_digest = hasher.clone().finish();
            let actual_sha256 = hex_lower(actual_digest.as_ref());
            if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
                return Err(BifrostError::Config(format!(
                    "encrypted stdout SHA-256 mismatch (expected {expected_sha256}, got {actual_sha256}); possible truncation or tampering"
                )));
            }
            let stdout = if !stream_stdout && !has_search_renderer {
                Some(stdout_parts.join(""))
            } else {
                None
            };
            Ok(Some(CallResult {
                exit_code: exit.exit_code,
                stdout,
                stderr: exit.stderr.clone().filter(|s| !s.is_empty()),
                duration_ms: exit.duration_ms,
                cancelled: false,
            }))
        };

        loop {
            tokio::select! {
                _ = &mut timeout => {
                    if let Some(exit) = authenticated_exit.as_ref() {
                        if let Some(completed) = finalize_if_complete(
                            exit,
                            received_frame_count,
                            &pending_frames,
                            &stdout_hasher,
                            &stdout_parts,
                        )? {
                            return Ok(completed);
                        }
                        return Err(BifrostError::Config(format!(
                            "encrypted stdout stream truncated: received {} of {} expected frames before grace timeout",
                            received_frame_count,
                            exit.total_frames.unwrap_or(0)
                        )));
                    }
                    warn!("call events timed out before authenticated exit");
                    return Err(BifrostError::Config(remote_call_idle_timeout_message(timeout_secs)));
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            let text = String::from_utf8_lossy(&bytes);
                            partial_line.push_str(&text);
                            if should_reset_idle_deadline_on_chunk(exit_received) {
                                timeout.as_mut().reset(tokio::time::Instant::now() + idle);
                            }

                            while let Some(pos) = partial_line.find('\n') {
                                let line = partial_line[..pos].trim_end_matches('\r').to_string();
                                partial_line = partial_line[pos + 1..].to_string();

                                if line.is_empty() {
                                    if !event_name.is_empty() && !data_buf.is_empty() {
                                        debug!(event = %event_name, "call event");
                                        match event_name.as_str() {
                                            "frame" => {
                                                let v = serde_json::from_str::<Value>(&data_buf).map_err(|e| {
                                                    BifrostError::Config(format!("invalid frame SSE event JSON: {e}"))
                                                })?;
                                                let envelope_json = v
                                                    .get("envelope_json")
                                                    .and_then(|e| e.as_str())
                                                    .ok_or_else(|| {
                                                        BifrostError::Config(
                                                            "frame event missing envelope_json; refusing plaintext fallback".to_string(),
                                                        )
                                                    })?;
                                                let envelope = serde_json::from_str::<Value>(envelope_json).map_err(|e| {
                                                    BifrostError::Config(format!("invalid frame envelope_json: {e}"))
                                                })?;
                                                let (seq, chunk) = decrypt_frame_chunk(transport, call_id, &envelope)?;
                                                if seq < next_expected_seq || pending_frames.contains_key(&seq) {
                                                    debug!(seq = seq, "skipping already-authenticated duplicate frame");
                                                } else {
                                                    if pending_frames.len() >= MAX_PENDING_STDOUT_REORDER_FRAMES {
                                                        return Err(BifrostError::Config(
                                                            "stdout reorder buffer overflow while waiting for missing sequence number".to_string(),
                                                        ));
                                                    }
                                                    pending_frames.insert(seq, chunk);
                                                    while let Some(ordered_chunk) = pending_frames.remove(&next_expected_seq) {
                                                        stdout_hasher.update(ordered_chunk.as_bytes());
                                                        received_frame_count = received_frame_count.saturating_add(1);
                                                        next_expected_seq = next_expected_seq.saturating_add(1);
                                                        if !ordered_chunk.is_empty() {
                                                            if let Some(renderer) = search_renderer.as_mut() {
                                                                renderer.consume_chunk(&ordered_chunk)?;
                                                            } else if stream_stdout {
                                                                print!("{ordered_chunk}");
                                                                std::io::stdout().flush().ok();
                                                            } else {
                                                                stdout_parts.push(ordered_chunk);
                                                            }
                                                        }
                                                    }
                                                }
                                                if let Some(exit) = authenticated_exit.as_ref() {
                                                    if let Some(completed) = finalize_if_complete(
                                                        exit,
                                                        received_frame_count,
                                                        &pending_frames,
                                                        &stdout_hasher,
                                                        &stdout_parts,
                                                    )? {
                                                        return Ok(completed);
                                                    }
                                                    debug!("late frame after exit; ignoring grace extension");
                                                }
                                            }
                                            "exit" => {
                                                let v = serde_json::from_str::<Value>(&data_buf).map_err(|e| {
                                                    BifrostError::Config(format!("invalid exit SSE event JSON: {e}"))
                                                })?;
                                                let exit_payload = v
                                                    .get("exit_encrypted")
                                                    .cloned()
                                                    .filter(|value| !value.is_null())
                                                    .map(serde_json::from_value::<EncryptedPayload>)
                                                    .transpose()
                                                    .map_err(|e| {
                                                        BifrostError::Config(format!("invalid exit_encrypted payload: {e}"))
                                                    })?;
                                                let Some(exit_payload) = exit_payload else {
                                                    // F-04 Fail-Closed: NEVER accept an unencrypted exit event
                                                    // as a trusted command result. Surface as a transport error.
                                                    let relay_stderr = v
                                                        .get("stderr")
                                                        .and_then(|s| s.as_str())
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                        .unwrap_or("missing exit_encrypted");
                                                    return Err(BifrostError::Network(format!(
                                                        "unauthenticated exit event from relay (refusing plaintext fallback): {relay_stderr}"
                                                    )));
                                                };
                                                let decrypted = decrypt_exit_payload(transport, call_id, &exit_payload)?;
                                                if let Some(completed) = finalize_if_complete(
                                                    &decrypted,
                                                    received_frame_count,
                                                    &pending_frames,
                                                    &stdout_hasher,
                                                    &stdout_parts,
                                                )? {
                                                    return Ok(completed);
                                                }
                                                authenticated_exit = Some(decrypted);
                                                if !exit_received {
                                                    debug!("exit received before all frames arrived, waiting up to 3s for delayed frames");
                                                    exit_received = true;
                                                    timeout = Box::pin(tokio::time::sleep(Duration::from_secs(3)));
                                                }
                                            }
                                            "error" => {
                                                if exit_received {
                                                    debug!("ignoring post-exit error event");
                                                } else {
                                                    let msg = serde_json::from_str::<Value>(&data_buf)
                                                        .ok()
                                                        .and_then(|v| {
                                                            v.get("message")
                                                                .or_else(|| v.get("error"))
                                                                .and_then(|m| m.as_str())
                                                                .map(str::to_string)
                                                        })
                                                        .unwrap_or_else(|| "unknown relay error".to_string());
                                                    error!(error = %msg, "call error from relay");
                                                    return Err(BifrostError::Network(format!(
                                                        "relay call error: {msg}"
                                                    )));
                                                }
                                            }
                                            "status" => {
                                                if exit_received {
                                                    debug!("ignoring post-exit status event");
                                                } else if let Ok(v) = serde_json::from_str::<Value>(&data_buf) {
                                                    if let Some(status) = parse_call_terminal_status(&v) {
                                                        if status == "cancelled" {
                                                            let stdout = if !stream_stdout && search_renderer.is_none() {
                                                                Some(stdout_parts.join(""))
                                                            } else {
                                                                None
                                                            };
                                                            return Ok(CallResult {
                                                                exit_code: 130,
                                                                stdout,
                                                                stderr: Some("remote call cancelled by caller".to_string()),
                                                                duration_ms: None,
                                                                cancelled: true,
                                                            });
                                                        }
                                                    }
                                                }
                                            }
                                            _ => {
                                                debug!(event = %event_name, "unhandled call event");
                                            }
                                        }
                                    }
                                    event_name.clear();
                                    data_buf.clear();
                                } else if let Some(ev) = line.strip_prefix("event:") {
                                    event_name = ev.trim().to_string();
                                } else if let Some(d) = line.strip_prefix("data:") {
                                    if !data_buf.is_empty() {
                                        data_buf.push('\n');
                                    }
                                    data_buf.push_str(d.trim());
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return Err(BifrostError::Network(format!("call events SSE error: {e}")));
                        }
                        None => {
                            debug!("call events stream closed");
                            if let Some(exit) = authenticated_exit.as_ref() {
                                if let Some(completed) = finalize_if_complete(
                                    exit,
                                    received_frame_count,
                                    &pending_frames,
                                    &stdout_hasher,
                                    &stdout_parts,
                                )? {
                                    return Ok(completed);
                                }
                                return Err(BifrostError::Config(format!(
                                    "encrypted stdout stream closed early: received {} of {} expected frames",
                                    received_frame_count,
                                    exit.total_frames.unwrap_or(0)
                                )));
                            }
                            return Err(BifrostError::Network(
                                "call events stream closed before receiving authenticated exit_encrypted".to_string(),
                            ));
                        }
                    }
                }
            }
        }
    }

    async fn subscribe_call_events_streaming<W: std::io::Write, E: std::io::Write>(
        &self,
        call_id: &str,
        relay_token: &str,
        transport: &OpenCallTransportContext,
        state: &mut CallerStreamState<W, E>,
        resume_from: Option<(u64, u64)>,
        timeout_secs: u64,
    ) -> bifrost_core::Result<StreamingSubscriptionOutcome> {
        if let Some((so, se)) = resume_from {
            state.set_heads(so, se);
        }

        let url = format!(
            "{}/v4/remote-invoke/calls/{}/events",
            self.base_url, call_id
        );
        let response = self
            .send_with_tls_fallback(|http| {
                self.sse_get_with_client(http, &url)
                    .header("Authorization", format!("Bearer {relay_token}"))
            })
            .await
            .map_err(|e| {
                BifrostError::Network(format!("subscribe streaming events failed: {e}"))
            })?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "streaming events returned {status}: {body}"
            )));
        }

        let mut stream = response.bytes_stream();
        let idle = Duration::from_secs(timeout_secs);
        let mut timeout = Box::pin(tokio::time::sleep(idle));

        let mut event_name = String::new();
        let mut data_buf = String::new();
        let mut partial_line = String::new();

        loop {
            tokio::select! {
                _ = &mut timeout => {
                    warn!("streaming events idle timeout");
                    eprintln!(
                        "  {} {}",
                        "→".bright_yellow(),
                        remote_call_idle_timeout_message(timeout_secs).bright_yellow()
                    );
                    return Ok(StreamingSubscriptionOutcome::Disconnected {
                        reason: "idle_timeout".to_string(),
                    });
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            let text = String::from_utf8_lossy(&bytes);
                            partial_line.push_str(&text);
                            timeout.as_mut().reset(tokio::time::Instant::now() + idle);

                            while let Some(pos) = partial_line.find('\n') {
                                let line = partial_line[..pos].trim_end_matches('\r').to_string();
                                partial_line = partial_line[pos + 1..].to_string();

                                if line.is_empty() {
                                    if !event_name.is_empty() && !data_buf.is_empty() {
                                        if event_name == "stream_frame" {
                                            // F-02 Fail-Closed: every stream_frame MUST be an E2EE v3
                                            // AEAD EncryptedEnvelope. Plaintext StreamFrame JSON is rejected.
                                            let frame = decrypt_stream_frame_envelope(transport, call_id, &data_buf)?;
                                            match state.feed(&frame).map_err(|e| BifrostError::Config(format!("stream ingest error: {e:?}")))? {
                                                StreamDecision::Continue => {}
                                                StreamDecision::ReconnectAt { stdout_offset, stderr_offset, reason } => {
                                                    return Ok(StreamingSubscriptionOutcome::ReconnectNeeded {
                                                        stdout_offset,
                                                        stderr_offset,
                                                        reason,
                                                    });
                                                }
                                                StreamDecision::Done { exit_code, duration_ms, digest_ok, .. } => {
                                                    return Ok(StreamingSubscriptionOutcome::Completed {
                                                        exit_code,
                                                        duration_ms: Some(duration_ms),
                                                        digest_ok,
                                                    });
                                                }
                                                StreamDecision::Error { code, message } => {
                                                    return Ok(StreamingSubscriptionOutcome::ErrorFrame { code, message });
                                                }
                                            }
                                        } else if event_name == "status" {
                                            if let Ok(v) = serde_json::from_str::<Value>(&data_buf) {
                                                if let Some(status) = parse_call_terminal_status(&v) {
                                                    if status == "cancelled" {
                                                        return Ok(StreamingSubscriptionOutcome::Cancelled);
                                                    }
                                                }
                                            }
                                        } else if event_name == "exit" {
                                            // F-04 Fail-Closed: require authenticated `exit_encrypted` on streaming path too.
                                            let v = serde_json::from_str::<Value>(&data_buf).map_err(|e| {
                                                BifrostError::Config(format!("invalid exit SSE event JSON: {e}"))
                                            })?;
                                            let exit_payload = v
                                                .get("exit_encrypted")
                                                .cloned()
                                                .filter(|value| !value.is_null())
                                                .map(serde_json::from_value::<EncryptedPayload>)
                                                .transpose()
                                                .map_err(|e| {
                                                    BifrostError::Config(format!("invalid exit_encrypted payload: {e}"))
                                                })?;
                                            let Some(exit_payload) = exit_payload else {
                                                let relay_stderr = v
                                                    .get("stderr")
                                                    .and_then(|s| s.as_str())
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .unwrap_or("missing exit_encrypted");
                                                return Err(BifrostError::Network(format!(
                                                    "unauthenticated exit event on streaming channel (refusing plaintext fallback): {relay_stderr}"
                                                )));
                                            };
                                            let decrypted = decrypt_exit_payload(transport, call_id, &exit_payload)?;
                                            if let Some(ref stderr_text) = decrypted.stderr {
                                                let _ = state.write_exit_stderr(stderr_text);
                                            }
                                            let digest_ok = if !state.digest_verification_enabled() {
                                                true
                                            } else if let Some(expected_stdout_sha) =
                                                decrypted.stdout_sha256.as_deref()
                                            {
                                                let actual_stdout_sha = state.stdout_sha256_hex();
                                                let matched = actual_stdout_sha
                                                    .eq_ignore_ascii_case(expected_stdout_sha);
                                                if !matched {
                                                    warn!(
                                                        expected = %expected_stdout_sha,
                                                        actual = %actual_stdout_sha,
                                                        "streaming exit_encrypted stdout SHA-256 mismatch"
                                                    );
                                                }
                                                matched
                                            } else {
                                                warn!("streaming subscribe ended on exit_encrypted without stdout_sha256; digest not verified");
                                                false
                                            };
                                            return Ok(StreamingSubscriptionOutcome::Completed {
                                                exit_code: decrypted.exit_code,
                                                duration_ms: decrypted.duration_ms,
                                                digest_ok,
                                            });
                                        }
                                    }
                                    event_name.clear();
                                    data_buf.clear();
                                } else if let Some(ev) = line.strip_prefix("event:") {
                                    event_name = ev.trim().to_string();
                                } else if let Some(d) = line.strip_prefix("data:") {
                                    if !data_buf.is_empty() { data_buf.push('\n'); }
                                    data_buf.push_str(d.trim());
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return Ok(StreamingSubscriptionOutcome::Disconnected {
                                reason: format!("sse error: {e}"),
                            });
                        }
                        None => {
                            return Ok(StreamingSubscriptionOutcome::Disconnected {
                                reason: "sse stream closed".to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    async fn poll_call_terminal_status(
        &self,
        call_id: &str,
        relay_token: &str,
        wait: Duration,
    ) -> bifrost_core::Result<Option<JobTerminalStatus>> {
        let url = format!(
            "{}/v4/remote-invoke/calls/{}/status",
            self.base_url, call_id
        );
        let deadline = tokio::time::Instant::now() + wait;

        loop {
            let response = self
                .send_with_tls_fallback(|http| {
                    self.sse_get_with_client(http, &url)
                        .timeout(CALLER_HTTP_REQUEST_TIMEOUT)
                        .header("Authorization", format!("Bearer {relay_token}"))
                })
                .await
                .map_err(|e| BifrostError::Network(format!("poll job status failed: {e}")))?;
            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                return Err(BifrostError::Network(format!(
                    "job status returned {status}: {}",
                    truncate(&body, 500)
                )));
            }

            let body: Value = response
                .json()
                .await
                .map_err(|e| BifrostError::Network(format!("decode job status response: {e}")))?;
            if let Some(status) = job_terminal_status_from_call_payload(&body) {
                return Ok(Some(status));
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(std::cmp::min(
                Duration::from_millis(200),
                deadline.saturating_duration_since(now),
            ))
            .await;
        }
    }

    async fn settle_cancelled_call(
        &self,
        call_id: &str,
        relay_token: &str,
        transport: &OpenCallTransportContext,
        render_mode: &RemoteRenderMode,
        cancel_requested: bool,
    ) -> bifrost_core::Result<CallResult> {
        if !cancel_requested {
            return self
                .subscribe_call_events(
                    call_id,
                    relay_token,
                    transport,
                    render_mode,
                    CALL_EVENT_TIMEOUT_SECS,
                )
                .await;
        }

        for (attempt, delay_ms) in std::iter::once(0)
            .chain(CANCEL_SETTLE_RETRY_DELAYS_MS)
            .enumerate()
        {
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }

            match self
                .subscribe_call_events(
                    call_id,
                    relay_token,
                    transport,
                    render_mode,
                    CANCEL_SETTLE_TIMEOUT_SECS,
                )
                .await
            {
                Ok(result) if result.cancelled => return Ok(result),
                Ok(result) if is_ambiguous_cancel_settle_result(&result) => {
                    warn!(
                        call_id = %call_id,
                        attempt = attempt,
                        "cancel settle timed out without terminal event, synthesizing cancelled result"
                    );
                    return Ok(synthesized_cancelled_result());
                }
                Ok(result) => return Ok(result),
                Err(err) if is_retryable_cancel_settle_error(&err) => {
                    warn!(
                        call_id = %call_id,
                        attempt = attempt,
                        error = %err,
                        "cancel settle hit retryable relay throttling, retrying"
                    );
                }
                Err(err) => {
                    warn!(
                        call_id = %call_id,
                        attempt = attempt,
                        error = %err,
                        "cancel settle failed after relay accepted cancel, synthesizing cancelled result"
                    );
                    return Ok(synthesized_cancelled_result());
                }
            }
        }

        warn!(
            call_id = %call_id,
            "cancel settle exhausted retries, synthesizing cancelled result"
        );
        Ok(synthesized_cancelled_result())
    }

    async fn parse_response_data(
        &self,
        response: reqwest::Response,
        operation: &str,
    ) -> bifrost_core::Result<Value> {
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| BifrostError::Network(format!("{operation} response read failed: {e}")))?;

        if !status.is_success() {
            return Err(BifrostError::Network(format!(
                "{operation} failed with status {status}: {}",
                truncate(&body, 500)
            )));
        }

        let envelope: RelayApiResponse<Value> = serde_json::from_str(&body).map_err(|e| {
            BifrostError::Network(format!(
                "{operation} invalid JSON: {e} body={}",
                truncate(&body, 500)
            ))
        })?;

        if envelope.code != 0 {
            let msg = envelope.message.unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "{operation} error code {}: {msg}",
                envelope.code
            )));
        }

        Ok(envelope.data.unwrap_or(Value::Null))
    }

    async fn parse_response_typed<T: serde::de::DeserializeOwned>(
        &self,
        response: reqwest::Response,
        operation: &str,
    ) -> bifrost_core::Result<T> {
        let data = self.parse_response_data(response, operation).await?;
        serde_json::from_value(data)
            .map_err(|e| BifrostError::Network(format!("{operation} parse failed: {e}")))
    }
}

fn load_ssh_key(
    spec: &str,
    device_code_override: Option<&str>,
) -> bifrost_core::Result<LoadedSshKey> {
    let (raw, source_label, file_path) = read_ssh_key_source(spec)?;
    if let Some(path) = file_path.as_deref() {
        warn_if_ssh_key_permissions_are_too_open(path);
    }

    let (pkcs8, embedded_device_code) = parse_ssh_private_key_bytes(&raw)?;
    let key_pair = Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| BifrostError::Config("parse ed25519 private key failed".to_string()))?;
    let public_key_der = ed25519_public_key_to_spki_der(key_pair.public_key().as_ref());
    let device_code = device_code_override
        .map(ToOwned::to_owned)
        .or(embedded_device_code)
        .unwrap_or_else(|| derive_device_code(&public_key_der));
    let ssh_key_fingerprint = sha256_hex(&public_key_der);

    Ok(LoadedSshKey {
        key_pair,
        device_code,
        ssh_key_fingerprint,
        source_label,
    })
}

fn read_ssh_key_source(spec: &str) -> bifrost_core::Result<(Vec<u8>, String, Option<PathBuf>)> {
    if let Some(env_name) = spec.strip_prefix("env:") {
        if env_name != DEFAULT_REMOTE_SSH_KEY_ENV_VAR {
            return Err(BifrostError::Config(format!(
                "remote SSH key env source only supports `{DEFAULT_REMOTE_SSH_KEY_ENV_SPEC}`; pass `--ssh-key` without a value or pass a key file path"
            )));
        }
        let value = std::env::var(env_name).map_err(|_| {
            BifrostError::Config(format!(
                "{DEFAULT_REMOTE_SSH_KEY_ENV_VAR} is not set; pass `--ssh-key <path>` or set {DEFAULT_REMOTE_SSH_KEY_ENV_VAR}"
            ))
        })?;
        if value.trim().is_empty() {
            return Err(BifrostError::Config(format!(
                "{DEFAULT_REMOTE_SSH_KEY_ENV_VAR} is empty; pass `--ssh-key <path>` or set a non-empty {DEFAULT_REMOTE_SSH_KEY_ENV_VAR}"
            )));
        }
        let value = normalize_env_ssh_key_value(value);
        return Ok((
            value.into_bytes(),
            DEFAULT_REMOTE_SSH_KEY_ENV_SPEC.to_string(),
            None,
        ));
    }

    if spec == "-" {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf).map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "read ssh key from stdin: {e}"
            )))
        })?;
        return Ok((buf, "stdin".to_string(), None));
    }

    let path = PathBuf::from(spec);
    let bytes = std::fs::read(&path).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "read ssh key {}: {e}",
            path.display()
        )))
    })?;
    Ok((bytes, path.display().to_string(), Some(path)))
}

fn normalize_env_ssh_key_value(value: String) -> String {
    if value.contains("\\n") && !value.contains('\n') {
        value.replace("\\n", "\n")
    } else {
        value
    }
}

fn parse_ssh_private_key_bytes(raw: &[u8]) -> bifrost_core::Result<(Vec<u8>, Option<String>)> {
    if let Ok(text) = std::str::from_utf8(raw) {
        if let Some((pkcs8, device_code)) = parse_bifrost_key_file(text)? {
            return Ok((pkcs8, Some(device_code)));
        }
        if let Some(pkcs8) = parse_pem_block(text, PKCS8_KEY_BEGIN, PKCS8_KEY_END)? {
            return Ok((pkcs8, None));
        }
    }

    Ok((raw.to_vec(), None))
}

fn parse_bifrost_key_file(text: &str) -> bifrost_core::Result<Option<(Vec<u8>, String)>> {
    let Some(body) = text
        .split_once(BIFROST_KEY_BEGIN)
        .and_then(|(_, rest)| rest.split_once(BIFROST_KEY_END).map(|(body, _)| body))
    else {
        return Ok(None);
    };

    let mut device_code = None;
    let mut base64_lines = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("Device-Code:") {
            device_code = Some(value.trim().to_string());
            continue;
        }
        base64_lines.push(trimmed);
    }

    let device_code = device_code.ok_or_else(|| {
        BifrostError::Config("Bifrost SSH key file is missing `Device-Code:` header".to_string())
    })?;
    let pkcs8 = base64::engine::general_purpose::STANDARD
        .decode(base64_lines.join(""))
        .map_err(|e| BifrostError::Config(format!("decode Bifrost SSH key file failed: {e}")))?;
    Ok(Some((pkcs8, device_code)))
}

fn parse_pem_block(
    text: &str,
    begin_marker: &str,
    end_marker: &str,
) -> bifrost_core::Result<Option<Vec<u8>>> {
    let Some(body) = text
        .split_once(begin_marker)
        .and_then(|(_, rest)| rest.split_once(end_marker).map(|(body, _)| body))
    else {
        return Ok(None);
    };

    let encoded: String = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| BifrostError::Config(format!("decode PEM private key failed: {e}")))?;
    Ok(Some(decoded))
}

fn build_ssh_connect_signature_payload(
    challenge: &str,
    challenge_id: &str,
    device_code: &str,
    timestamp: u64,
) -> String {
    format!(
        "{{\"challenge\":{},\"challenge_id\":{},\"device_code\":{},\"timestamp\":{timestamp}}}",
        serde_json::to_string(challenge).unwrap_or_else(|_| "\"\"".to_string()),
        serde_json::to_string(challenge_id).unwrap_or_else(|_| "\"\"".to_string()),
        serde_json::to_string(device_code).unwrap_or_else(|_| "\"\"".to_string()),
    )
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn ed25519_public_key_to_spki_der(public_key: &[u8]) -> Vec<u8> {
    const ED25519_SPKI_PREFIX: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];

    let mut der = Vec::with_capacity(ED25519_SPKI_PREFIX.len() + public_key.len());
    der.extend_from_slice(&ED25519_SPKI_PREFIX);
    der.extend_from_slice(public_key);
    der
}

fn derive_device_code(public_key_der: &[u8]) -> String {
    let digest = digest(&SHA256, public_key_der);
    let prefix = &digest.as_ref()[..8];
    let mut out = String::from("BF-");
    for byte in prefix {
        out.push_str(&format!("{byte:02X}"));
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = digest(&SHA256, data);
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex_lower(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for byte in data {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn warn_if_ssh_key_permissions_are_too_open(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        if let Ok(metadata) = std::fs::metadata(path) {
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                eprintln!(
                    "{}",
                    format!(
                        "Warning: SSH key file {} has permissions {:o}; consider chmod 600.",
                        path.display(),
                        mode
                    )
                    .bright_yellow()
                );
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn parse_call_terminal_status(payload: &Value) -> Option<&str> {
    payload
        .get("status")
        .and_then(|status| status.as_str())
        .filter(|status| matches!(*status, "cancelled" | "completed" | "failed" | "timeout"))
}

fn job_terminal_status_from_call_payload(payload: &Value) -> Option<JobTerminalStatus> {
    let call = payload.get("data").unwrap_or(payload);
    let status = call.get("status").and_then(Value::as_str)?;
    match status {
        "completed" => Some(JobTerminalStatus {
            status: "exited".to_string(),
            exit_code: call
                .get("exit_code")
                .and_then(Value::as_i64)
                .filter(|code| *code >= 0)
                .map(|code| code as i32),
            duration_ms: call.get("duration_ms").and_then(Value::as_u64),
        }),
        "cancelled" | "failed" | "timeout" => Some(JobTerminalStatus {
            status: status.to_string(),
            exit_code: call
                .get("exit_code")
                .and_then(Value::as_i64)
                .filter(|code| *code >= 0)
                .map(|code| code as i32),
            duration_ms: call.get("duration_ms").and_then(Value::as_u64),
        }),
        _ => None,
    }
}

/// PR #5e-2: pure helper that converts a [`StreamingSubscriptionOutcome`]
/// into the next dispatch step taken by [`run_streaming_dispatch`].
#[derive(Debug)]
enum StreamingDispatchStep {
    Complete(CallResult),
    Reconnect((u64, u64), String),
    DisconnectResume((u64, u64), String),
    Error(String),
    Cancelled,
}

/// Hint shown to operators when a streaming dispatch completes with an exit
/// code that almost certainly means "the child was killed by a signal", so the
/// user has a chance to recognize that the failure was external rather than
/// caused by their command. Returns `None` for non-signal exits.
///
/// Kept as a pure helper so it can be unit-tested without spinning up the
/// streaming dispatch loop.
fn streaming_completion_hint(exit_code: i32) -> Option<&'static str> {
    match exit_code {
        143 => Some(
            "hint: exit 143 = SIGTERM (128+15). The remote child was terminated by a signal \
             before it could exit normally. Common causes: caller / shell-wrapper sent SIGTERM, \
             the host's OOM killer, or the policy's max_wall_clock_ms cap. \
             If you expect a long-running task, pass a larger --timeout-ms and confirm the \
             remote policy's max_wall_clock_ms is generous enough.",
        ),
        137 => Some(
            "hint: exit 137 = SIGKILL (128+9). The remote child was force-killed. This is \
             usually the OS OOM killer or a hard wall-clock cap. Check `dmesg` / Console.app on \
             the remote and consider lowering memory pressure or raising the policy ceiling.",
        ),
        _ => None,
    }
}

fn streaming_result_from_outcome(
    outcome: StreamingSubscriptionOutcome,
    verify: bool,
    current_heads: (u64, u64),
    reconnected: bool,
) -> StreamingDispatchStep {
    match outcome {
        StreamingSubscriptionOutcome::Completed {
            exit_code,
            duration_ms,
            digest_ok,
        } => {
            if verify && !digest_ok {
                // Root cause: once the dispatcher has reconnected mid-stream,
                // the running SHA-256 in `CallerStreamState` no longer
                // necessarily lines up with the executor's digest -- the server
                // may resume from a slightly different offset, replay bytes the
                // hasher has already consumed, or compute its digest only over
                // the post-resume tail. Failing the whole call here turns every
                // network blip on a long task into a hard error, which is worse
                // than the integrity signal is worth. Downgrade to a warning so
                // the run still completes; callers that need strict integrity
                // can pass `--no-verify-digest` to silence the warning entirely
                // or can re-run without reconnects.
                if reconnected {
                    warn!(
                        exit_code,
                        stdout_head = current_heads.0,
                        stderr_head = current_heads.1,
                        "stream digest mismatch after reconnect; digest check downgraded to warning"
                    );
                    eprintln!(
                        "warning: stream digest could not be verified after reconnect \
                         (exit_code={exit_code}); continuing"
                    );
                    return StreamingDispatchStep::Complete(CallResult {
                        exit_code,
                        stdout: None,
                        stderr: None,
                        duration_ms,
                        cancelled: false,
                    });
                }
                StreamingDispatchStep::Error(
                    "stream digest mismatch; output may be incomplete. Re-run with `remote exec --detach` and follow with `remote job watch`, or retry with --no-verify-digest only after separately validating the remote log/output.".to_string(),
                )
            } else {
                StreamingDispatchStep::Complete(CallResult {
                    exit_code,
                    stdout: None,
                    stderr: None,
                    duration_ms,
                    cancelled: false,
                })
            }
        }
        StreamingSubscriptionOutcome::ReconnectNeeded {
            stdout_offset,
            stderr_offset,
            reason,
        } => StreamingDispatchStep::Reconnect((stdout_offset, stderr_offset), reason),
        StreamingSubscriptionOutcome::Disconnected { reason } => {
            StreamingDispatchStep::DisconnectResume(current_heads, reason)
        }
        StreamingSubscriptionOutcome::ErrorFrame { code, message } => {
            StreamingDispatchStep::Error(format!("remote error frame {code}: {message}"))
        }
        StreamingSubscriptionOutcome::Cancelled => StreamingDispatchStep::Cancelled,
    }
}

/// PR #5e-2: route a call through [`CallerRelayClient::subscribe_call_events_streaming`]
/// with an outer reconnect-with-offset loop. stdout is written to either the
/// caller-provided `--output-file` or to this process's stdout. stderr is
/// always forwarded to this process's stderr.
#[derive(Clone, Default)]
struct SharedVecWriter(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for SharedVecWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn run_streaming_dispatch_capture(
    caller: &CallerRelayClient,
    call_id: &str,
    relay_token: &str,
    transport: &OpenCallTransportContext,
    verify_digest: bool,
) -> bifrost_core::Result<CallResult> {
    let stdout_buf = SharedVecWriter::default();
    let stderr_buf = SharedVecWriter::default();
    let mut result = run_streaming_dispatch_to_sinks(
        caller,
        call_id,
        relay_token,
        transport,
        Box::new(stdout_buf.clone()),
        Box::new(stderr_buf.clone()),
        verify_digest,
        false,
        false,
    )
    .await?;
    let captured_out = String::from_utf8_lossy(&stdout_buf.0.lock()).into_owned();
    let captured_err = String::from_utf8_lossy(&stderr_buf.0.lock()).into_owned();
    if result.stdout.as_deref().unwrap_or("").is_empty() && !captured_out.is_empty() {
        result.stdout = Some(captured_out);
    }
    if result.stderr.as_deref().unwrap_or("").is_empty() && !captured_err.is_empty() {
        result.stderr = Some(captured_err);
    }
    Ok(result)
}

async fn run_streaming_dispatch(
    caller: &CallerRelayClient,
    call_id: &str,
    relay_token: &str,
    transport: &OpenCallTransportContext,
    prefs: &StreamingPrefs,
) -> bifrost_core::Result<CallResult> {
    let stdout_sink: Box<dyn std::io::Write + Send> = match prefs.output_file.as_ref() {
        // PR review fix: use the shared append-mode BufWriter sink so resume
        // semantics are preserved. File::create truncates the output file on
        // every reconnect, defeating --resume-call-id.
        Some(path) => Box::new(
            crate::commands::caller_stream_frame::open_stdout_file_sink(path).map_err(|e| {
                BifrostError::Network(format!("open --output-file {}: {}", path.display(), e))
            })?,
        ),
        None => Box::new(std::io::stdout()),
    };
    let stderr_sink: Box<dyn std::io::Write + Send> = Box::new(std::io::stderr());
    let verify_digest = !prefs.no_verify_digest;
    run_streaming_dispatch_to_sinks(
        caller,
        call_id,
        relay_token,
        transport,
        stdout_sink,
        stderr_sink,
        verify_digest,
        prefs.output_file.is_none(),
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_streaming_dispatch_to_sinks(
    caller: &CallerRelayClient,
    call_id: &str,
    relay_token: &str,
    transport: &OpenCallTransportContext,
    stdout_sink: Box<dyn std::io::Write + Send>,
    stderr_sink: Box<dyn std::io::Write + Send>,
    verify_digest: bool,
    live_stdout: bool,
    emit_hints: bool,
) -> bifrost_core::Result<CallResult> {
    let mut state = CallerStreamState::new(stdout_sink, stderr_sink, verify_digest)
        .with_live_stdout(live_stdout);

    let max_reconnects: u32 = 16;
    let mut attempt: u32 = 0;
    let mut resume_from: Option<(u64, u64)> = None;
    // Tracks whether we have entered Reconnect / DisconnectResume at least once.
    // A reconnected stream cannot reliably re-verify its rolling SHA-256, so the
    // dispatcher tells `streaming_result_from_outcome` to downgrade a final
    // digest mismatch to a warning instead of failing the whole run.
    let mut reconnected = false;
    // Heads observed at the previous DisconnectResume. When a subsequent
    // disconnect resumes from the exact same offsets we made zero forward
    // progress -- the usual signature of an already-finished job whose relay
    // keeps the SSE channel open (or closes it without a terminal frame). In
    // that case we probe the terminal-status endpoint instead of spinning in
    // the reconnect loop until the idle timeout fires (the `remote job logs`
    // on a finished job hang).
    let mut last_disconnect_heads: Option<(u64, u64)> = None;

    loop {
        let outcome = caller
            .subscribe_call_events_streaming(
                call_id,
                relay_token,
                transport,
                &mut state,
                resume_from,
                CALL_EVENT_TIMEOUT_SECS,
            )
            .await?;

        let current_heads = (state.stdout_head(), state.stderr_head());
        match streaming_result_from_outcome(outcome, verify_digest, current_heads, reconnected) {
            StreamingDispatchStep::Complete(result) => {
                // Phase 5 (review C9): flush buffered sinks (e.g. the
                // BufWriter<File> used for --output-file) before returning
                // success. A flush failure here surfaces as a Network error
                // rather than a silent data loss.
                if let Err(e) = state.finish() {
                    return Err(BifrostError::Network(format!(
                        "flush output sinks on completion: {e}"
                    )));
                }
                // Friendly diagnostic for the SIGTERM/SIGKILL exit codes that
                // routinely confuse callers running long tasks (see
                // `streaming_completion_hint`). We only emit a hint -- the
                // exit_code itself is propagated verbatim so scripts continue
                // to observe the real status.
                if emit_hints {
                    if let Some(hint) = streaming_completion_hint(result.exit_code) {
                        eprintln!("{hint}");
                    }
                }
                return Ok(result);
            }
            StreamingDispatchStep::Reconnect(offsets, reason) => {
                warn!(
                    call_id = %call_id,
                    reason = %reason,
                    stdout_offset = offsets.0,
                    stderr_offset = offsets.1,
                    "streaming dispatch reconnect requested"
                );
                attempt += 1;
                if attempt > max_reconnects {
                    return Err(BifrostError::Network(
                        "exceeded max reconnect attempts".to_string(),
                    ));
                }
                resume_from = Some(offsets);
                reconnected = true;
            }
            StreamingDispatchStep::DisconnectResume(offsets, reason) => {
                warn!(
                    call_id = %call_id,
                    reason = %reason,
                    stdout_head = offsets.0,
                    stderr_head = offsets.1,
                    "streaming dispatch disconnected, resuming"
                );
                // No forward progress since the last disconnect: the job is
                // almost certainly finished and the relay simply has nothing
                // more to send. Confirm via the terminal-status endpoint so we
                // can return immediately instead of reconnecting until the idle
                // timeout. A probe failure (e.g. a relay without the status
                // route) is non-fatal -- we fall through to the normal resume.
                if last_disconnect_heads == Some(offsets) {
                    match caller
                        .poll_call_terminal_status(call_id, relay_token, Duration::from_secs(2))
                        .await
                    {
                        Ok(Some(status)) => {
                            if status.status == "cancelled" {
                                if let Err(e) = state.finish() {
                                    return Err(BifrostError::Network(format!(
                                        "flush output sinks on completion: {e}"
                                    )));
                                }
                                return Ok(CallResult {
                                    exit_code: 130,
                                    stdout: None,
                                    stderr: Some("remote call cancelled by caller".to_string()),
                                    duration_ms: status.duration_ms,
                                    cancelled: true,
                                });
                            }
                            if verify_digest {
                                // F-04 Fail-Closed: never trust an unauthenticated
                                // plaintext relay `/status` response as a verified
                                // command completion unless `--no-verify-digest` was
                                // explicitly passed by the operator.
                                return Err(BifrostError::Network(
                                    "remote call ended without receiving an authenticated encrypted Done/exit_encrypted frame; refusing unauthenticated relay terminal status (re-run or pass --no-verify-digest only when inspecting an already-finished job)".to_string(),
                                ));
                            }
                            if let Err(e) = state.finish() {
                                return Err(BifrostError::Network(format!(
                                    "flush output sinks on completion: {e}"
                                )));
                            }
                            let exit_code = status.exit_code.unwrap_or(0);
                            if emit_hints {
                                if let Some(hint) = streaming_completion_hint(exit_code) {
                                    eprintln!("{hint}");
                                }
                            }
                            return Ok(CallResult {
                                exit_code,
                                stdout: None,
                                stderr: None,
                                duration_ms: status.duration_ms,
                                cancelled: false,
                            });
                        }
                        Ok(None) => {
                            // Still running: fall through and keep streaming.
                        }
                        Err(e) => {
                            warn!(
                                call_id = %call_id,
                                error = %e,
                                "terminal status probe failed during disconnect; continuing reconnect"
                            );
                        }
                    }
                }
                last_disconnect_heads = Some(offsets);
                attempt += 1;
                if attempt > max_reconnects {
                    return Err(BifrostError::Network(
                        "exceeded max reconnect attempts".to_string(),
                    ));
                }
                resume_from = Some(offsets);
                reconnected = true;
            }
            StreamingDispatchStep::Error(message) => {
                return Err(BifrostError::Network(message));
            }
            StreamingDispatchStep::Cancelled => return Ok(synthesized_cancelled_result()),
        }
    }
}

fn synthesized_cancelled_result() -> CallResult {
    CallResult {
        exit_code: 130,
        stdout: None,
        stderr: Some("remote call cancelled by caller".to_string()),
        duration_ms: None,
        cancelled: true,
    }
}

fn is_retryable_cancel_settle_error(err: &BifrostError) -> bool {
    match err {
        BifrostError::Network(message) => {
            message.contains("call events returned 429")
                || message.contains("cancel_call failed with status 429")
                || message.contains("too many requests, retry after")
        }
        _ => false,
    }
}

fn is_ambiguous_cancel_settle_result(result: &CallResult) -> bool {
    !result.cancelled
        && result.exit_code == 0
        && result.stderr.is_none()
        && result.duration_ms.is_none()
        && result.stdout.is_none()
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max).collect();
        format!("{t}...(truncated)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{RemoteCommandExecArgs, RemoteSearchArgs, RemoteTrafficListArgs};
    use std::sync::{Mutex, OnceLock};

    fn init_test_data_dir() {
        static TEST_DATA_DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
        let dir = TEST_DATA_DIR.get_or_init(|| tempfile::tempdir().expect("create temp dir"));
        bifrost_storage::set_data_dir(dir.path().to_path_buf());
    }

    fn with_test_data_dir_lock<T>(f: impl FnOnce() -> T) -> T {
        let _async_guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.blocking_lock();
        let _guard = REMOTE_TEST_DATA_DIR_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f()
    }

    fn with_remote_ssh_key_env<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().expect("lock env");
        let old = std::env::var(DEFAULT_REMOTE_SSH_KEY_ENV_VAR).ok();
        match value {
            Some(value) => unsafe {
                std::env::set_var(DEFAULT_REMOTE_SSH_KEY_ENV_VAR, value);
            },
            None => unsafe {
                std::env::remove_var(DEFAULT_REMOTE_SSH_KEY_ENV_VAR);
            },
        }
        let result = f();
        match old {
            Some(value) => unsafe {
                std::env::set_var(DEFAULT_REMOTE_SSH_KEY_ENV_VAR, value);
            },
            None => unsafe {
                std::env::remove_var(DEFAULT_REMOTE_SSH_KEY_ENV_VAR);
            },
        }
        result
    }

    #[test]
    fn shared_controller_preserves_concurrent_changes() {
        // Keep the process-wide environment isolated from unrelated tests.
        if std::env::var_os("BIFROST_TEST_SHARED_CHILD").is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("shared_controller_preserves_concurrent_changes")
                .env("BIFROST_TEST_SHARED_CHILD", "1")
                .env("BIFROST_REMOTE_DIR", tmp.path())
                .env("BIFROST_DATA_DIR", tmp.path().join("local"))
                .status()
                .unwrap();
            assert!(result.success());
            assert!(tmp.path().join(CALLER_IDENTITY_FILE).exists());
            assert!(tmp.path().join("remote-device.key").exists());
            assert!(tmp.path().join(CONNECTIONS_KEY_FILE).exists());
            assert!(!tmp.path().join("local").exists());
            return;
        }
        let ids = (0..4)
            .map(|_| {
                std::thread::spawn(|| load_or_create_caller_identity().unwrap().caller_fingerprint)
            })
            .collect::<Vec<_>>();
        let fingerprints = ids
            .into_iter()
            .map(|id| id.join().unwrap())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(fingerprints.len(), 1);
        assert_eq!(
            load_or_create_connections_key().unwrap(),
            load_or_create_connections_key().unwrap()
        );
        assert!(remote_jobs_path().ends_with(Path::new("local").join(REMOTE_JOBS_FILE)));
        let old = sample_local_connection("a", "https://relay-a");
        let mut snapshot = vec![old.clone()];
        let other = sample_local_connection("b", "https://relay-a");
        save_connections(&[old.clone(), other.clone()]).unwrap();
        let mut changed = old.clone();
        changed.connected_at += 1;
        assert!(persist_connection_if_changed(&mut snapshot, &changed).unwrap());
        assert_eq!(
            load_connections().unwrap(),
            [changed.clone(), other.clone()]
        );
        assert!(!remove_saved_connections(&[&old]).unwrap());
        let mut stale = vec![old];
        assert!(!persist_connection_if_changed(&mut stale, &changed).unwrap());
        assert!(remove_saved_connections(&[&changed]).unwrap());
        assert_eq!(load_connections().unwrap(), [other]);
        std::fs::write(connections_path(), "bad-json").unwrap();
        assert!(load_connections().is_err());
        let key = controller_dir().join("remote-device.key");
        let backup = key.with_extension("bak");
        std::fs::rename(&key, &backup).unwrap();
        assert!(load_or_create_caller_identity().is_err());
        assert!(!key.exists());
        std::fs::rename(backup, key).unwrap();
    }

    #[test]
    fn shared_controller_auto_inits_missing_dir_and_falls_back_on_invalid_dir() {
        if let Some(mode) = std::env::var_os("BIFROST_TEST_SHARED_FALLBACK_MODE") {
            let identity = load_or_create_caller_identity().unwrap();
            assert!(is_valid_caller_fingerprint(&identity.caller_fingerprint));
            let key = load_or_create_connections_key().unwrap();
            assert_eq!(key.len(), 32);
            let mode_str = mode.to_string_lossy();
            let guard = lock_controller().unwrap();
            assert_eq!(guard.is_some(), mode_str == "auto");
            drop(guard);
            let conn = sample_local_connection(&mode_str, "https://relay-fallback-test");
            save_connections(std::slice::from_ref(&conn)).unwrap();
            let mut snapshot = vec![conn.clone()];
            let mut updated = conn;
            updated.connected_at += 1;
            assert!(persist_connection_if_changed(&mut snapshot, &updated).unwrap());
            assert_eq!(load_connections().unwrap(), vec![updated]);
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();

        // 1. Missing BIFROST_REMOTE_DIR -> auto-created with 0700 and used for controller files.
        let missing_remote = tmp.path().join("auto-init-parent").join("controller");
        let local_a = tmp.path().join("local-a");
        let out_a = std::process::Command::new(&exe)
            .arg("--exact")
            .arg("--nocapture")
            .arg("commands::remote::tests::shared_controller_auto_inits_missing_dir_and_falls_back_on_invalid_dir")
            .env("BIFROST_TEST_SHARED_FALLBACK_MODE", "auto")
            .env("BIFROST_REMOTE_DIR", &missing_remote)
            .env("BIFROST_DATA_DIR", &local_a)
            .output()
            .unwrap();
        assert!(
            out_a.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out_a.stderr)
        );
        assert!(missing_remote.join(CALLER_IDENTITY_FILE).exists());
        assert!(missing_remote.join("remote-device.key").exists());
        assert!(missing_remote.join(CONNECTIONS_KEY_FILE).exists());
        assert!(missing_remote.join(CONNECTIONS_FILE).exists());
        assert!(!local_a.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::symlink_metadata(&missing_remote)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }

        // 2. Invalid BIFROST_REMOTE_DIR (regular file) -> warns on stderr and falls back to BIFROST_DATA_DIR.
        let invalid_remote = tmp.path().join("occupied-file");
        std::fs::write(&invalid_remote, b"file").unwrap();
        let local_b = tmp.path().join("local-b");
        let out_b = std::process::Command::new(&exe)
            .arg("--exact")
            .arg("--nocapture")
            .arg("commands::remote::tests::shared_controller_auto_inits_missing_dir_and_falls_back_on_invalid_dir")
            .env("BIFROST_TEST_SHARED_FALLBACK_MODE", "fallback")
            .env("BIFROST_REMOTE_DIR", &invalid_remote)
            .env("BIFROST_DATA_DIR", &local_b)
            .output()
            .unwrap();
        assert!(
            out_b.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out_b.stderr)
        );
        let stderr_b = String::from_utf8_lossy(&out_b.stderr);
        assert!(
            stderr_b.contains("Warning: BIFROST_REMOTE_DIR"),
            "expected stderr warning, got: {stderr_b}"
        );
        assert!(local_b.join(CALLER_IDENTITY_FILE).exists());
        assert!(local_b.join("remote-device.key").exists());
        assert!(local_b.join(CONNECTIONS_KEY_FILE).exists());
        assert!(local_b.join(CONNECTIONS_FILE).exists());
    }

    fn sample_local_connection(client_id: &str, relay_url: &str) -> LocalConnection {
        LocalConnection {
            client_instance_id: client_id.to_string(),
            device_name: "device".to_string(),
            platform: "macos".to_string(),
            relay_url: relay_url.to_string(),
            grant_id: format!("grant-{client_id}"),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "fp-1".to_string(),
            connected_at: 1,
            auth_method: Some("pair_code".to_string()),
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
            caller_ephemeral_pub: Some("caller-epk".to_string()),
            client_ephemeral_pub: Some("client-epk".to_string()),
            shared_secret_encrypted: None,
            grant_session_token: None,
            grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
            caller_long_term_fp: None,
            peer_binding_fp: None,
            client_long_term_fp: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        }
    }

    #[test]
    fn test_random_caller_fingerprint_has_expected_shape() {
        let fingerprint = generate_random_caller_fingerprint().expect("generate caller id");

        assert!(is_valid_caller_fingerprint(&fingerprint));
        assert_eq!(fingerprint.len(), "caller-".len() + 32);
    }

    #[test]
    fn test_load_or_create_caller_fingerprint_persists_per_data_dir() {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join(CALLER_IDENTITY_FILE);

        let first = load_or_create_caller_fingerprint_at(&path).expect("create caller id");
        write_caller_identity_file(&path, &first, None).unwrap();
        let second = load_or_create_caller_fingerprint_at(&path).expect("reload caller id");
        let updated: CallerIdentityFile =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(updated.caller_pubkey_b64.is_some());

        assert_eq!(first, second);
        assert!(is_valid_caller_fingerprint(&first));
    }

    #[test]
    fn test_load_or_create_caller_fingerprint_differs_across_data_dirs() {
        let first_dir = tempfile::tempdir().expect("first tempdir");
        let second_dir = tempfile::tempdir().expect("second tempdir");

        let first =
            load_or_create_caller_fingerprint_at(&first_dir.path().join(CALLER_IDENTITY_FILE))
                .expect("create first caller id");
        let second =
            load_or_create_caller_fingerprint_at(&second_dir.path().join(CALLER_IDENTITY_FILE))
                .expect("create second caller id");

        assert_ne!(first, second);
        assert!(is_valid_caller_fingerprint(&first));
        assert!(is_valid_caller_fingerprint(&second));
    }

    fn decrypt_remote_command_for_test(
        payload: &EncryptedPayload,
        transport: &OpenCallTransportContext,
        command_kind: CommandKind,
    ) -> admin_types::RemoteCommand {
        admin_types::decrypt_open_call_command_v3(
            payload,
            &transport.shared_secret,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.client_instance_id,
            command_kind.to_admin_kind(),
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            now_millis(),
        )
        .expect("decrypt v3 command")
        .command
    }

    #[test]
    fn test_build_remote_command_for_search_uses_streaming_command() {
        let built = build_remote_command(&RemoteCommands::Traffic {
            action: RemoteTrafficCommands::Search(Box::new(RemoteSearchArgs {
                keyword: Some("nextoncall".to_string()),
                limit: 11,
                format: "compact".to_string(),
                no_color: true,
                url: true,
                headers: false,
                body: false,
                req_header: false,
                res_header: false,
                req_body: false,
                res_body: false,
                status: Some("2xx".to_string()),
                method: Some("GET".to_string()),
                host: Some("api.example.com".to_string()),
                path: Some("/v1".to_string()),
                listener_port: Some(50831),
                protocol: Some("HTTPS".to_string()),
                content_type: Some("json".to_string()),
                domain: Some("example.com".to_string()),
                max_scan: Some(12),
                max_results: Some(7),
                req_json: Vec::new(),
                res_json: Vec::new(),
                req_header_eq: Vec::new(),
                res_header_eq: Vec::new(),
                since: None,
                until: None,
                latest: None,
            })),
        });

        assert_eq!(built.kind, CommandKind::QueryReadonly);
        assert_eq!(built.label, "search.stream");
        assert_eq!(built.command.as_deref(), Some("search.stream"));
        let raw_args = built.args_json.as_deref().expect("args_json should exist");
        let args: SearchArgs = serde_json::from_str(raw_args).expect("search args json");
        assert_eq!(args.max_results, Some(7));
        assert_eq!(args.max_scan, Some(12));
        match &built.render {
            RemoteRenderMode::Search {
                format,
                no_color,
                keyword,
                max_scan,
                max_results,
            } => {
                assert_eq!(*format, OutputFormat::Compact);
                assert!(*no_color);
                assert_eq!(keyword, "nextoncall");
                assert_eq!(*max_scan, Some(12));
                assert_eq!(*max_results, Some(7));
            }
            other => panic!("unexpected render mode: {:?}", other),
        }
        match built.query.expect("query should exist") {
            CanonicalQueryCommand::Search(args) => {
                assert_eq!(args.keyword, "nextoncall");
                assert_eq!(args.limit, Some(11));
                assert_eq!(args.max_results, Some(7));
                assert_eq!(args.max_scan, Some(12));
                assert!(args.scope.url);
                assert!(!args.scope.all);
                assert_eq!(args.filters.status_ranges, vec!["2xx"]);
                assert_eq!(args.filters.protocols, vec!["https"]);
                assert_eq!(args.filters.content_types, vec!["json"]);
                assert_eq!(args.filters.domains, vec!["example.com"]);
                assert!(args.filters.conditions.iter().any(|condition| {
                    condition.field == "method"
                        && condition.operator == "equals"
                        && condition.value == "GET"
                }));
                assert!(args.filters.conditions.iter().any(|condition| {
                    condition.field == "host" && condition.value == "api.example.com"
                }));
                assert!(args
                    .filters
                    .conditions
                    .iter()
                    .any(|condition| { condition.field == "path" && condition.value == "/v1" }));
                assert!(args.filters.conditions.iter().any(|condition| {
                    condition.field == "listener_port"
                        && condition.operator == "equals"
                        && condition.value == "50831"
                }));
            }
            other => panic!("unexpected query: {:?}", other),
        }
    }

    #[test]
    fn test_build_remote_command_for_traffic_search_uses_streaming_command() {
        let built = build_remote_command(&RemoteCommands::Traffic {
            action: RemoteTrafficCommands::Search(Box::new(RemoteSearchArgs {
                keyword: Some("token".to_string()),
                limit: 5,
                format: "table".to_string(),
                no_color: false,
                url: false,
                headers: true,
                body: false,
                req_header: false,
                res_header: true,
                req_body: false,
                res_body: false,
                status: None,
                method: None,
                host: None,
                path: None,
                listener_port: None,
                protocol: None,
                content_type: None,
                domain: None,
                max_scan: Some(9),
                max_results: Some(3),
                req_json: Vec::new(),
                res_json: Vec::new(),
                req_header_eq: Vec::new(),
                res_header_eq: Vec::new(),
                since: None,
                until: None,
                latest: None,
            })),
        });

        assert_eq!(built.kind, CommandKind::QueryReadonly);
        assert_eq!(built.label, "search.stream");
        assert_eq!(built.command.as_deref(), Some("search.stream"));
        let raw_args = built.args_json.as_deref().expect("args_json should exist");
        let args: SearchArgs = serde_json::from_str(raw_args).expect("traffic search args json");
        assert_eq!(args.max_results, Some(3));
        assert_eq!(args.max_scan, Some(9));
        match &built.render {
            RemoteRenderMode::Search {
                format,
                no_color,
                keyword,
                max_scan,
                max_results,
            } => {
                assert_eq!(*format, OutputFormat::Table);
                assert!(!*no_color);
                assert_eq!(keyword, "token");
                assert_eq!(*max_scan, Some(9));
                assert_eq!(*max_results, Some(3));
            }
            other => panic!("unexpected render mode: {:?}", other),
        }
        match built.query.expect("query should exist") {
            CanonicalQueryCommand::Search(args) => {
                assert_eq!(args.keyword, "token");
                assert_eq!(args.limit, Some(5));
                assert_eq!(args.max_results, Some(3));
                assert_eq!(args.max_scan, Some(9));
                assert!(args.scope.request_headers);
                assert!(args.scope.response_headers);
                assert!(!args.scope.all);
            }
            other => panic!("unexpected query: {:?}", other),
        }
    }

    #[test]
    fn test_build_remote_command_for_search_supports_filter_only_query() {
        let built = build_remote_command(&RemoteCommands::Traffic {
            action: RemoteTrafficCommands::Search(Box::new(RemoteSearchArgs {
                keyword: None,
                limit: 9,
                format: "json".to_string(),
                no_color: false,
                url: false,
                headers: false,
                body: false,
                req_header: false,
                res_header: false,
                req_body: false,
                res_body: false,
                status: Some("5xx".to_string()),
                method: None,
                host: Some("api.example.com".to_string()),
                path: None,
                listener_port: Some(50831),
                protocol: None,
                content_type: None,
                domain: None,
                max_scan: Some(20),
                max_results: Some(9),
                req_json: Vec::new(),
                res_json: Vec::new(),
                req_header_eq: Vec::new(),
                res_header_eq: Vec::new(),
                since: None,
                until: None,
                latest: None,
            })),
        });

        match built.query.expect("query should exist") {
            CanonicalQueryCommand::Search(args) => {
                assert!(args.keyword.is_empty());
                assert_eq!(args.filters.status_ranges, vec!["5xx"]);
                assert!(args
                    .filters
                    .conditions
                    .iter()
                    .any(|condition| condition.field == "host"
                        && condition.value == "api.example.com"));
                assert!(args
                    .filters
                    .conditions
                    .iter()
                    .any(|condition| condition.field == "listener_port"
                        && condition.operator == "equals"
                        && condition.value == "50831"));
            }
            other => panic!("unexpected query: {:?}", other),
        }
    }

    #[test]
    fn test_build_remote_command_for_traffic_list_includes_all_filters() {
        let built = build_remote_command(&RemoteCommands::Traffic {
            action: RemoteTrafficCommands::List(Box::new(RemoteTrafficListArgs {
                limit: 7,
                cursor: Some(123),
                direction: "forward".to_string(),
                method: Some("POST".to_string()),
                status: Some(201),
                status_min: Some(200),
                status_max: Some(299),
                protocol: Some("https".to_string()),
                host: Some("api.example.com".to_string()),
                url: Some("/v1/chat".to_string()),
                path: Some("/v1".to_string()),
                content_type: Some("application/json".to_string()),
                client_ip: Some("127.0.0.1".to_string()),
                client_app: Some("curl".to_string()),
                listener_port: Some(50831),
                has_rule_hit: Some(true),
                is_websocket: Some(false),
                is_sse: Some(true),
                is_tunnel: Some(false),
                format: "compact".to_string(),
                no_color: true,
            })),
        });

        assert_eq!(built.kind, CommandKind::QueryReadonly);
        assert_eq!(built.label, "traffic.list");
        assert_eq!(built.command.as_deref(), Some("traffic.list"));
        let raw_args = built.args_json.as_deref().expect("args_json should exist");
        let json: serde_json::Value = serde_json::from_str(raw_args).expect("traffic list json");
        assert_eq!(json.get("limit").and_then(|v| v.as_u64()), Some(7));
        assert_eq!(json.get("cursor").and_then(|v| v.as_u64()), Some(123));
        assert_eq!(
            json.get("direction").and_then(|v| v.as_str()),
            Some("forward")
        );
        assert_eq!(json.get("method").and_then(|v| v.as_str()), Some("POST"));
        assert_eq!(json.get("status_min").and_then(|v| v.as_u64()), Some(200));
        assert_eq!(json.get("status_max").and_then(|v| v.as_u64()), Some(299));
        assert_eq!(
            json.get("client_app").and_then(|v| v.as_str()),
            Some("curl")
        );
        assert_eq!(
            json.get("listener_port").and_then(|v| v.as_u64()),
            Some(50831)
        );
        match &built.render {
            RemoteRenderMode::TrafficList { format, no_color } => {
                assert_eq!(*format, OutputFormat::Compact);
                assert!(*no_color);
            }
            other => panic!("unexpected render mode: {:?}", other),
        }
        match built.query.expect("query should exist") {
            CanonicalQueryCommand::TrafficList(args) => {
                assert_eq!(args.limit, Some(7));
                assert_eq!(args.cursor, Some(123));
                assert_eq!(args.direction, TrafficListDirection::Forward);
                assert_eq!(args.method.as_deref(), Some("POST"));
                assert_eq!(args.status, Some(201));
                assert_eq!(args.status_min, Some(200));
                assert_eq!(args.status_max, Some(299));
                assert_eq!(args.protocol.as_deref(), Some("https"));
                assert_eq!(args.host.as_deref(), Some("api.example.com"));
                assert_eq!(args.url.as_deref(), Some("/v1/chat"));
                assert_eq!(args.path.as_deref(), Some("/v1"));
                assert_eq!(args.content_type.as_deref(), Some("application/json"));
                assert_eq!(args.client_ip.as_deref(), Some("127.0.0.1"));
                assert_eq!(args.client_app.as_deref(), Some("curl"));
                assert_eq!(args.listener_port, Some(50831));
                assert_eq!(args.has_rule_hit, Some(true));
                assert_eq!(args.is_websocket, Some(false));
                assert_eq!(args.is_sse, Some(true));
                assert_eq!(args.is_tunnel, Some(false));
            }
            other => panic!("unexpected query: {:?}", other),
        }
    }

    #[test]
    fn test_build_remote_command_for_traffic_get_includes_body_flags() {
        let built = build_remote_command(&RemoteCommands::Traffic {
            action: RemoteTrafficCommands::Get {
                id: "REQ-69e304e7-000033".to_string(),
                request_body: true,
                response_body: false,
                format: "table".to_string(),
                no_color: true,
            },
        });

        assert_eq!(built.kind, CommandKind::QueryReadonly);
        assert_eq!(built.label, "traffic.get");
        assert_eq!(built.command.as_deref(), Some("traffic.get"));
        let raw_args = built.args_json.as_deref().expect("args_json should exist");
        let json: serde_json::Value = serde_json::from_str(raw_args).expect("traffic get json");
        assert_eq!(
            json.get("id").and_then(|v| v.as_str()),
            Some("REQ-69e304e7-000033")
        );
        assert_eq!(
            json.get("request_body").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            json.get("response_body").and_then(|v| v.as_bool()),
            Some(false)
        );
        match &built.render {
            RemoteRenderMode::TrafficGet { format, no_color } => {
                assert_eq!(*format, OutputFormat::Table);
                assert!(*no_color);
            }
            other => panic!("unexpected render mode: {:?}", other),
        }
        match built.query.expect("query should exist") {
            CanonicalQueryCommand::TrafficGet(args) => {
                assert_eq!(args.id, "REQ-69e304e7-000033");
                assert!(args.request_body);
                assert!(!args.response_body);
            }
            other => panic!("unexpected query: {:?}", other),
        }
    }

    #[test]
    fn test_build_remote_command_for_shell_exec_shell_text_uses_shell_exec_kind() {
        let built = build_remote_command(&RemoteCommands::Exec(Box::new(RemoteCommandExecArgs {
            cwd: Some("/srv/api".to_string()),
            env: vec![
                ("NODE_ENV".to_string(), "production".to_string()),
                ("REGION".to_string(), "sg".to_string()),
            ],
            timeout_ms: Some(600_000),
            detach: false,
            login: false,
            shell_text: Some("printf hello".to_string()),
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: None,
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        })));

        assert_eq!(built.kind, CommandKind::ShellExec);
        assert_eq!(built.label, "shell.exec");
        assert_eq!(built.command.as_deref(), Some("printf hello"));
        assert!(built.args_json.is_none());
        assert!(built.query.is_none());
        let shell_exec = built.shell_exec.expect("shell_exec payload should exist");
        assert_eq!(shell_exec.exec_mode, "shell_text");
        assert_eq!(shell_exec.command_text.as_deref(), Some("printf hello"));
        assert_eq!(shell_exec.cwd.as_deref(), Some("/srv/api"));
        assert_eq!(shell_exec.timeout_ms, Some(600_000));
        assert_eq!(
            shell_exec.env.as_ref().and_then(|env| env.get("NODE_ENV")),
            Some(&"production".to_string())
        );
    }

    #[test]
    fn test_build_remote_command_shell_exec_login_flag_reaches_payload() {
        let built = build_remote_command(&RemoteCommands::Exec(Box::new(RemoteCommandExecArgs {
            cwd: Some("/srv/api".to_string()),
            env: vec![],
            timeout_ms: Some(900_000),
            detach: true,
            login: true,
            shell_text: Some("cargo test".to_string()),
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: None,
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        })));

        let shell_exec = built.shell_exec.expect("shell_exec payload should exist");
        assert!(shell_exec.login);
        assert_eq!(shell_exec.timeout_ms, Some(900_000));
    }

    #[test]
    fn test_build_remote_command_for_shell_exec_argv_uses_program_preview() {
        let built = build_remote_command(&RemoteCommands::Exec(Box::new(RemoteCommandExecArgs {
            cwd: None,
            env: vec![("A".to_string(), "1".to_string())],
            timeout_ms: Some(5_000),
            detach: false,
            login: false,
            shell_text: None,
            argv: vec![
                "/bin/echo".to_string(),
                "hello".to_string(),
                "--flag".to_string(),
            ],
            stream: false,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: None,
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        })));

        assert_eq!(built.kind, CommandKind::ShellExec);
        assert_eq!(built.command.as_deref(), Some("/bin/echo"));
        let shell_exec = built.shell_exec.expect("shell_exec payload should exist");
        assert_eq!(shell_exec.exec_mode, "argv_exec");
        assert_eq!(
            shell_exec.argv,
            Some(vec![
                "/bin/echo".to_string(),
                "hello".to_string(),
                "--flag".to_string()
            ])
        );
        assert_eq!(shell_exec.timeout_ms, Some(5_000));
    }

    #[test]
    fn test_build_remote_command_populates_streaming_prefs_from_exec_args() {
        let built = build_remote_command(&RemoteCommands::Exec(Box::new(RemoteCommandExecArgs {
            cwd: None,
            env: vec![],
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: Some("yes".to_string()),
            argv: Vec::new(),
            stream: true,
            output_file: Some("/tmp/out.bin".to_string()),
            resume_call_id: Some("ab12cd34".to_string()),
            resume_relay_token: Some("tok-xyz".to_string()),
            no_verify_digest: true,
            stdin: false,
            pty: false,
            interactive: false,
        })));

        let prefs = built
            .streaming_prefs
            .expect("streaming_prefs should be populated for shell.exec");
        assert!(prefs.stream);
        assert_eq!(
            prefs.output_file,
            Some(std::path::PathBuf::from("/tmp/out.bin"))
        );
        assert_eq!(prefs.resume_call_id.as_deref(), Some("ab12cd34"));
        assert_eq!(prefs.resume_relay_token.as_deref(), Some("tok-xyz"));
        assert!(prefs.no_verify_digest);
        assert!(prefs.is_streaming());
    }

    #[test]
    fn test_build_remote_command_interactive_disables_digest_verification() {
        let built = build_remote_command(&RemoteCommands::Exec(Box::new(RemoteCommandExecArgs {
            cwd: None,
            env: vec![],
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: Some("python3 -i".to_string()),
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: None,
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: true,
        })));

        let prefs = built
            .streaming_prefs
            .expect("interactive shell.exec should have streaming prefs");
        let shell_exec = built
            .shell_exec
            .expect("interactive shell.exec should have payload");

        assert!(prefs.stream);
        assert!(prefs.stdin);
        assert!(prefs.interactive);
        assert!(prefs.no_verify_digest);
        assert_eq!(shell_exec.stdin_mode.as_deref(), Some("stream"));
        assert_eq!(shell_exec.output_mode.as_deref(), Some("pty_merged"));
        assert_eq!(shell_exec.pty.as_ref().map(|pty| pty.enabled), Some(true));
        assert!(shell_exec
            .pty
            .as_ref()
            .and_then(|pty| pty.rows)
            .is_some_and(|rows| rows > 0));
        assert!(shell_exec
            .pty
            .as_ref()
            .and_then(|pty| pty.cols)
            .is_some_and(|cols| cols > 0));
    }

    #[test]
    fn test_remote_stdin_forwarder_owns_raw_mode_guard() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let forwarder = RemoteStdinForwarder {
            handle: runtime.spawn(async {}),
            _raw_mode: RawModeGuard::enable(false),
        };
        forwarder.abort();
    }

    #[allow(clippy::field_reassign_with_default)]
    #[test]
    fn test_streaming_prefs_is_streaming_implied_by_output_or_resume() {
        let mut p = StreamingPrefs::default();
        assert!(!p.is_streaming());
        p.output_file = Some(std::path::PathBuf::from("/tmp/x"));
        assert!(p.is_streaming());
        let mut p2 = StreamingPrefs::default();
        p2.resume_call_id = Some("abc".to_string());
        assert!(p2.is_streaming());
        let mut p3 = StreamingPrefs::default();
        p3.stream = true;
        assert!(p3.is_streaming());
    }

    #[test]
    fn test_streaming_prefs_resume_requires_token() {
        let prefs = StreamingPrefs {
            stream: false,
            output_file: None,
            resume_call_id: Some("abc".to_string()),
            resume_relay_token: None,
            no_verify_digest: false,
            interactive: false,
            stdin: false,
        };
        let err = validate_streaming_prefs(&prefs).expect_err("should reject missing token");
        assert!(err.contains("--resume-call-id"), "got: {err}");
        assert!(err.contains("--resume-relay-token"), "got: {err}");
    }

    #[test]
    fn test_streaming_prefs_resume_token_without_call_id_rejected() {
        let prefs = StreamingPrefs {
            stream: false,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: Some("tok".to_string()),
            no_verify_digest: false,
            interactive: false,
            stdin: false,
        };
        let err = validate_streaming_prefs(&prefs).expect_err("should reject lone token");
        assert!(err.contains("--resume-relay-token"), "got: {err}");
    }

    #[test]
    fn test_streaming_prefs_resume_with_token_ok() {
        let prefs = StreamingPrefs {
            stream: false,
            output_file: None,
            resume_call_id: Some("abc".to_string()),
            resume_relay_token: Some("tok".to_string()),
            no_verify_digest: false,
            interactive: false,
            stdin: false,
        };
        assert!(validate_streaming_prefs(&prefs).is_ok());
    }

    #[test]
    fn test_streaming_prefs_resume_both_none_ok() {
        let prefs = StreamingPrefs::default();
        assert!(validate_streaming_prefs(&prefs).is_ok());
    }

    #[test]
    fn test_build_remote_command_populates_resume_fields() {
        let built = build_remote_command(&RemoteCommands::Exec(Box::new(RemoteCommandExecArgs {
            cwd: None,
            env: vec![],
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: Some("tail -f /var/log/x".to_string()),
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: Some("resume-xyz".to_string()),
            resume_relay_token: Some("relay-tok-42".to_string()),
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        })));

        let prefs = built
            .streaming_prefs
            .expect("streaming_prefs should be populated");
        assert_eq!(prefs.resume_call_id.as_deref(), Some("resume-xyz"));
        assert_eq!(prefs.resume_relay_token.as_deref(), Some("relay-tok-42"));
        assert!(prefs.is_streaming());
        assert!(validate_streaming_prefs(&prefs).is_ok());
    }

    #[test]
    fn test_build_remote_file_scratch_dir_uses_policy_checked_mkdir() {
        let built = build_remote_command(&RemoteCommands::File {
            action: Box::new(RemoteFileCommands::ScratchDir {
                cwd: Some("/repo".to_string()),
                name: ".bifrost-tmp".to_string(),
                output: "json".to_string(),
            }),
        });

        assert_eq!(built.kind, CommandKind::File);
        assert_eq!(built.command.as_deref(), Some("file.mkdir"));
        let args: Value = serde_json::from_str(built.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            args.get("path").and_then(Value::as_str),
            Some(".bifrost-tmp")
        );
        assert_eq!(args.get("cwd").and_then(Value::as_str), Some("/repo"));
        assert_eq!(args.get("parents").and_then(Value::as_bool), Some(true));
    }

    #[test]
    fn test_build_remote_command_non_shell_exec_has_no_streaming_prefs() {
        let built = build_remote_command(&RemoteCommands::Conn {
            action: RemoteConnCommands::Status,
        });
        assert!(built.streaming_prefs.is_none());
    }

    #[test]
    fn test_should_print_remote_progress_banner_for_terminal_output() {
        assert!(should_print_remote_progress_banner(true));
    }

    #[test]
    fn test_should_print_remote_progress_banner_skips_non_terminal_output() {
        assert!(!should_print_remote_progress_banner(false));
    }

    #[test]
    fn test_should_stream_remote_command_marks_search_variants_only() {
        let search = BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "search.stream".to_string(),
            command: None,
            args_json: None,
            query: Some(CanonicalQueryCommand::Search(SearchArgs::default())),
            shell_exec: None,
            render: RemoteRenderMode::Search {
                format: OutputFormat::Table,
                no_color: false,
                keyword: String::new(),
                max_scan: None,
                max_results: None,
            },
            streaming_prefs: None,
        };
        let status = BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "status".to_string(),
            command: Some("status".to_string()),
            args_json: None,
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };
        let get = BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "traffic.get".to_string(),
            command: None,
            args_json: None,
            query: Some(CanonicalQueryCommand::TrafficGet(TrafficGetArgs {
                id: "REQ-1".to_string(),
                request_body: false,
                response_body: false,
                ..Default::default()
            })),
            shell_exec: None,
            render: RemoteRenderMode::TrafficGet {
                format: OutputFormat::JsonPretty,
                no_color: false,
            },
            streaming_prefs: None,
        };
        assert!(should_stream_remote_command(&search));
        assert!(!should_stream_remote_command(&status));
        assert!(!should_stream_remote_command(&get));
    }

    #[test]
    fn test_retryable_start_pairing_overload_matches_503_overload_protect() {
        let err = BifrostError::Network(
            "start_pairing failed with status 503 Service Unavailable: overload-protect triggered"
                .to_string(),
        );

        assert!(is_retryable_start_pairing_overload(&err));
    }

    #[test]
    fn test_retryable_start_pairing_overload_rejects_non_overload_errors() {
        let invalid_code = BifrostError::Network(
            "start_pairing failed with status 400 Bad Request: pair_code_expired".to_string(),
        );
        let unrelated_503 = BifrostError::Network(
            "watch_pairing failed with status 503 Service Unavailable: upstream maintenance"
                .to_string(),
        );

        assert!(!is_retryable_start_pairing_overload(&invalid_code));
        assert!(!is_retryable_start_pairing_overload(&unrelated_503));
    }

    #[test]
    fn test_classify_delete_grant_failure_treats_404_as_already_missing() {
        let outcome = classify_delete_grant_failure(
            reqwest::StatusCode::NOT_FOUND,
            "{\"code\":404,\"message\":\"grant_not_found\"}",
        );

        assert_eq!(outcome, Some(DeleteGrantOutcome::AlreadyMissing));
    }

    #[test]
    fn test_classify_delete_grant_failure_rejects_other_errors() {
        let outcome = classify_delete_grant_failure(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "{\"code\":500,\"message\":\"relay_internal_error\"}",
        );

        assert_eq!(outcome, None);
    }

    #[test]
    fn test_start_pairing_overload_error_is_actionable() {
        let err = start_pairing_overload_error();
        let BifrostError::Network(message) = err else {
            panic!("expected network error");
        };

        assert!(message.contains("pairing service is temporarily busy"));
        assert!(message.contains("bifrost remote conn up <pair-code>"));
    }

    #[test]
    fn test_parse_call_terminal_status_accepts_cancelled() {
        let payload = serde_json::json!({
            "call_id": "call-1",
            "status": "cancelled"
        });

        assert_eq!(parse_call_terminal_status(&payload), Some("cancelled"));
    }

    #[test]
    fn test_parse_call_terminal_status_rejects_streaming() {
        let payload = serde_json::json!({
            "call_id": "call-1",
            "status": "streaming"
        });

        assert_eq!(parse_call_terminal_status(&payload), None);
    }

    #[test]
    fn job_terminal_status_from_call_payload_maps_completed_to_exited() {
        let payload = serde_json::json!({
            "code": 0,
            "data": {
                "call_id": "call-1",
                "status": "completed",
                "exit_code": 7,
                "duration_ms": 1234
            }
        });

        let status = job_terminal_status_from_call_payload(&payload).expect("terminal status");
        assert_eq!(status.status, "exited");
        assert_eq!(status.exit_code, Some(7));
        assert_eq!(status.duration_ms, Some(1234));
    }

    #[test]
    fn job_terminal_status_from_call_payload_rejects_streaming() {
        let payload = serde_json::json!({
            "code": 0,
            "data": {
                "call_id": "call-1",
                "status": "streaming",
                "exit_code": -1
            }
        });

        assert!(job_terminal_status_from_call_payload(&payload).is_none());
    }

    #[test]
    fn test_retryable_cancel_settle_error_matches_429_call_events() {
        let err = BifrostError::Network(
            "call events returned 429 Too Many Requests: {\"code\":-1,\"message\":\"too many requests, retry after 15s\"}".to_string(),
        );

        assert!(is_retryable_cancel_settle_error(&err));
    }

    #[test]
    fn test_ambiguous_cancel_settle_result_requires_synthesis() {
        let result = CallResult::default();

        assert!(is_ambiguous_cancel_settle_result(&result));
    }

    #[test]
    fn test_build_ssh_connect_signature_payload_matches_relay_shape() {
        let payload = build_ssh_connect_signature_payload(
            "challenge-value",
            "challenge-id",
            "BF-0123456789ABCDEF",
            1700000000000,
        );

        assert_eq!(
            payload,
            "{\"challenge\":\"challenge-value\",\"challenge_id\":\"challenge-id\",\"device_code\":\"BF-0123456789ABCDEF\",\"timestamp\":1700000000000}"
        );
    }

    #[test]
    fn test_parse_bifrost_key_file_extracts_pkcs8_and_device_code() {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate pkcs8");
        let rendered = format!(
            "{BIFROST_KEY_BEGIN}\nDevice-Code: BF-0123456789ABCDEF\n{}\n{BIFROST_KEY_END}\n",
            base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref())
        );

        let (parsed_pkcs8, device_code) = parse_bifrost_key_file(&rendered)
            .expect("parse should succeed")
            .expect("bifrost key should be detected");

        assert_eq!(device_code, "BF-0123456789ABCDEF");
        assert_eq!(parsed_pkcs8, pkcs8.as_ref());
    }

    #[test]
    fn test_load_ssh_key_reads_default_environment_source() {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate pkcs8");
        let rendered = format!(
            "{BIFROST_KEY_BEGIN}\nDevice-Code: BF-0123456789ABCDEF\n{}\n{BIFROST_KEY_END}\n",
            base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref())
        );

        with_remote_ssh_key_env(Some(&rendered), || {
            let loaded = load_ssh_key(DEFAULT_REMOTE_SSH_KEY_ENV_SPEC, None)
                .expect("env source should load");

            assert_eq!(loaded.device_code, "BF-0123456789ABCDEF");
            assert_eq!(loaded.source_label, DEFAULT_REMOTE_SSH_KEY_ENV_SPEC);
        });
    }

    #[test]
    fn test_read_ssh_key_env_source_restores_escaped_newlines() {
        let escaped = format!(
            "{BIFROST_KEY_BEGIN}\\nDevice-Code: BF-0123456789ABCDEF\\nabc\\n{BIFROST_KEY_END}\\n"
        );

        with_remote_ssh_key_env(Some(&escaped), || {
            let (raw, source_label, file_path) =
                read_ssh_key_source(DEFAULT_REMOTE_SSH_KEY_ENV_SPEC).expect("env should read");
            let text = String::from_utf8(raw).expect("env source is utf8");

            assert_eq!(source_label, DEFAULT_REMOTE_SSH_KEY_ENV_SPEC);
            assert!(file_path.is_none());
            assert!(text.contains('\n'));
            assert!(!text.contains("\\n"));
        });
    }

    #[test]
    fn test_read_ssh_key_env_source_requires_fixed_name() {
        let err = read_ssh_key_source("env:OTHER_REMOTE_SSH_KEY")
            .expect_err("arbitrary env var names should be rejected");

        assert!(format!("{err}").contains(DEFAULT_REMOTE_SSH_KEY_ENV_SPEC));
    }

    #[test]
    fn test_read_ssh_key_env_source_reports_missing_fixed_env() {
        with_remote_ssh_key_env(None, || {
            let err = read_ssh_key_source(DEFAULT_REMOTE_SSH_KEY_ENV_SPEC)
                .expect_err("missing env should fail");

            assert!(format!("{err}").contains("BIFROST_REMOTE_SSH_KEY is not set"));
        });
    }

    #[test]
    fn test_read_ssh_key_env_source_rejects_empty_value() {
        with_remote_ssh_key_env(Some(" \n\t"), || {
            let err = read_ssh_key_source(DEFAULT_REMOTE_SSH_KEY_ENV_SPEC)
                .expect_err("empty env should fail");

            assert!(format!("{err}").contains("BIFROST_REMOTE_SSH_KEY is empty"));
        });
    }

    #[test]
    fn test_encrypt_local_secret_roundtrip() {
        with_test_data_dir_lock(|| {
            init_test_data_dir();
            let plaintext = b"shared-secret-test";

            let encrypted = encrypt_local_secret(plaintext).expect("encrypt local secret");
            let decrypted = decrypt_local_secret(&encrypted).expect("decrypt local secret");

            assert_eq!(decrypted, plaintext);
        });
    }

    #[test]
    fn test_encrypt_remote_command_uses_encrypted_only_payload_and_random_nonce() {
        let transport = OpenCallTransportContext {
            client_instance_id: "client-123".to_string(),
            caller_ephemeral_pub: "caller-epk".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            shared_secret: b"01234567890123456789012345678901".to_vec(),
            caller_long_term_fp: "sha256:caller-fp".to_string(),
            peer_binding_fp: String::new(),
            caller_call_nonce: "call-nonce-000000000123".to_string(),
        };
        let command = BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "status".to_string(),
            command: Some("status".to_string()),
            args_json: None,
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };

        let payload1 =
            encrypt_remote_command("call-nonce-000000000123", &command, "grant-123", &transport)
                .expect("encrypt command 1");
        let payload2 =
            encrypt_remote_command("call-nonce-000000000124", &command, "grant-123", &transport)
                .expect("encrypt command 2");

        assert_eq!(payload1.version, E2EE_PROTOCOL_VERSION);
        assert_eq!(
            payload1.aad.as_ref().unwrap().call_id,
            "call-nonce-000000000123"
        );
        // F-01: two open_call encryptions MUST use distinct non-zero random nonces.
        assert_ne!(payload1.nonce, payload2.nonce);
        let decoded_nonce = base64::engine::general_purpose::STANDARD
            .decode(&payload1.nonce)
            .expect("decode nonce");
        assert_eq!(decoded_nonce.len(), 12);
        assert_ne!(decoded_nonce, vec![0u8; 12]);

        let decrypted =
            decrypt_remote_command_for_test(&payload1, &transport, CommandKind::QueryReadonly);
        assert_eq!(decrypted.kind, admin_types::CommandKind::QueryReadonly);
        assert_eq!(decrypted.command, "status");
        assert_eq!(decrypted.args_json, None);
        assert_eq!(decrypted.query, None);
    }

    #[test]
    fn test_encrypt_remote_command_includes_shell_exec_fields() {
        let transport = OpenCallTransportContext {
            client_instance_id: "client-shell".to_string(),
            caller_ephemeral_pub: "caller-epk".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            shared_secret: b"01234567890123456789012345678901".to_vec(),
            caller_long_term_fp: "sha256:caller-fp".to_string(),
            peer_binding_fp: String::new(),
            caller_call_nonce: "call-shell-nonce-000001".to_string(),
        };

        let shell_exec = ShellExecPayload {
            exec_mode: "argv_exec".to_string(),
            argv: Some(vec![
                "./deploy.sh".to_string(),
                "--env".to_string(),
                "prod".to_string(),
            ]),
            command_text: None,
            cwd: Some("/srv/api".to_string()),
            env: Some(BTreeMap::from([(
                "NODE_ENV".to_string(),
                "production".to_string(),
            )])),
            timeout_ms: Some(600_000),
            login: false,
            stdin_mode: None,
            pty: None,
            output_mode: None,
        };
        let command = BuiltRemoteCommand {
            kind: CommandKind::ShellExec,
            label: "shell.exec".to_string(),
            command: Some("./deploy.sh".to_string()),
            args_json: None,
            query: None,
            shell_exec: Some(shell_exec),
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };

        let payload =
            encrypt_remote_command("call-shell-nonce-000001", &command, "grant-123", &transport)
                .expect("encrypt command");

        let decrypted =
            decrypt_remote_command_for_test(&payload, &transport, CommandKind::ShellExec);
        assert_eq!(decrypted.kind, admin_types::CommandKind::ShellExec);
        assert_eq!(decrypted.command, "./deploy.sh");
        assert_eq!(
            decrypted.exec_mode,
            Some(admin_types::ShellExecMode::ArgvExec)
        );
        assert_eq!(
            decrypted.argv,
            Some(vec![
                "./deploy.sh".to_string(),
                "--env".to_string(),
                "prod".to_string()
            ])
        );
        assert_eq!(decrypted.cwd.as_deref(), Some("/srv/api"));
        assert_eq!(decrypted.timeout_ms, Some(600_000));
        assert_eq!(
            decrypted.env.as_ref().and_then(|env| env.get("NODE_ENV")),
            Some(&"production".to_string())
        );
    }

    #[test]
    fn test_open_call_request_serialization_omits_plaintext_command_fields() {
        let request = OpenCallRequest {
            call_id: "call-1".to_string(),
            client_instance_id: "client-1".to_string(),
            command_summary: OpenCallCommandSummary {
                command_preview: "traffic.get".to_string(),
                masked_args_json: None,
            },
            command_kind: CommandKind::QueryReadonly,
            command_encrypted: EncryptedPayload {
                version: E2EE_PROTOCOL_VERSION,
                nonce: "nonce".to_string(),
                ciphertext: "ciphertext".to_string(),
                tag: "tag".to_string(),
                aad: None,
            },
            pty_enabled: None,
        };

        let json = serde_json::to_value(&request).expect("serialize request");
        assert_eq!(json["command_kind"], "query.readonly");
        assert!(json.get("command_encrypted").is_some());
        assert!(json.get("grant_id").is_none());
        assert!(json.get("caller_fingerprint").is_none());
        assert!(json.get("command").is_none());
        assert_eq!(json["command_summary"]["command_preview"], "traffic.get");
        assert!(json["command_summary"].get("masked_args_json").is_none());
    }

    #[test]
    fn test_build_open_call_command_summary_strips_plaintext_args_json() {
        // F-02: args_json must NEVER be sent in plaintext command_summary.masked_args_json.
        let command = BuiltRemoteCommand {
            kind: CommandKind::File,
            label: "upload commit /etc/secret.key".to_string(),
            command: Some("file.upload_small".to_string()),
            args_json: Some(r#"{"path":"/etc/secret.key","chunk_b64":"c2VjcmV0"}"#.to_string()),
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };

        let summary = build_open_call_command_summary(&command);
        assert_eq!(summary.command_preview, "file.upload_small");
        assert!(summary.masked_args_json.is_none());
    }

    #[test]
    fn test_merge_transport_context_requires_encrypted_context() {
        let conn = LocalConnection {
            client_instance_id: "client-1".to_string(),
            device_name: "device".to_string(),
            platform: "macos".to_string(),
            relay_url: "https://relay".to_string(),
            grant_id: "grant-1".to_string(),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "fp-1".to_string(),
            connected_at: 1,
            auth_method: Some("pair_code".to_string()),
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
            caller_ephemeral_pub: Some("caller-epk".to_string()),
            client_ephemeral_pub: Some("client-epk".to_string()),
            shared_secret_encrypted: None,
            grant_session_token: None,
            grant_session_expires_at: None,
            caller_long_term_fp: None,
            peer_binding_fp: None,
            client_long_term_fp: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        };
        let grant = GrantInfo {
            grant_id: "grant-1".to_string(),
            status: "active".to_string(),
            grant_session_token: None,
            expires_at: None,
            grant_summary: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            shared_secret_encrypted: None,
        };

        let err = merge_transport_context(&conn, &grant).expect_err("should require shared secret");
        assert!(err
            .to_string()
            .contains("saved connection is missing encrypted transport secret"));
    }

    #[test]
    fn test_reconcile_reusable_grant_updates_saved_grant_when_transport_matches() {
        with_test_data_dir_lock(|| {
            init_test_data_dir();
            let mut conn = LocalConnection {
                client_instance_id: "client-1".to_string(),
                device_name: "device".to_string(),
                platform: "macos".to_string(),
                relay_url: "https://relay".to_string(),
                grant_id: "saved-grant".to_string(),
                grant_mode: "permanent".to_string(),
                caller_fingerprint: "fp-1".to_string(),
                connected_at: 1,
                auth_method: Some("pair_code".to_string()),
                ssh_key_fingerprint: None,
                ssh_key_source: None,
                device_code: None,
                transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                caller_ephemeral_pub: Some("saved-caller-epk".to_string()),
                client_ephemeral_pub: Some("saved-client-epk".to_string()),
                shared_secret_encrypted: Some("secret".to_string()),
                grant_session_token: Some(
                    encrypt_grant_session_token("session-token").expect("encrypt grant session"),
                ),
                grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
                caller_long_term_fp: None,
                peer_binding_fp: None,
                client_long_term_fp: None,
                grant_scope: None,
                file_access: None,
                computer_use: None,
                browser_use: None,
            };
            let relay_grant = GrantInfo {
                grant_id: "relay-grant".to_string(),
                status: "active".to_string(),
                grant_session_token: Some("session-new".to_string()),
                expires_at: None,
                grant_summary: None,
                caller_ephemeral_pub: Some("saved-caller-epk".to_string()),
                client_ephemeral_pub: Some("saved-client-epk".to_string()),
                shared_secret_encrypted: None,
            };

            let preferred = reconcile_reusable_grant_for_transport(&mut conn, relay_grant)
                .expect("matching transport should reconcile");

            assert_eq!(preferred.grant_id, "relay-grant");
            assert_eq!(conn.grant_id, "relay-grant");
            assert_ne!(conn.grant_session_token.as_deref(), Some("session-new"));
            assert_eq!(
                decrypt_grant_session_token(&conn).expect("decrypt saved grant session"),
                "session-new"
            );
        });
    }

    #[test]
    fn test_reconcile_reusable_grant_rejects_transport_mismatch() {
        with_test_data_dir_lock(|| {
            init_test_data_dir();
            let mut conn = LocalConnection {
                client_instance_id: "client-1".to_string(),
                device_name: "device".to_string(),
                platform: "macos".to_string(),
                relay_url: "https://relay".to_string(),
                grant_id: "saved-grant".to_string(),
                grant_mode: "permanent".to_string(),
                caller_fingerprint: "fp-1".to_string(),
                connected_at: 1,
                auth_method: Some("pair_code".to_string()),
                ssh_key_fingerprint: None,
                ssh_key_source: None,
                device_code: None,
                transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                caller_ephemeral_pub: Some("saved-caller-epk".to_string()),
                client_ephemeral_pub: Some("saved-client-epk".to_string()),
                shared_secret_encrypted: Some("secret".to_string()),
                grant_session_token: Some(
                    encrypt_grant_session_token("session-token").expect("encrypt grant session"),
                ),
                grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
                caller_long_term_fp: None,
                peer_binding_fp: None,
                client_long_term_fp: None,
                grant_scope: None,
                file_access: None,
                computer_use: None,
                browser_use: None,
            };
            let relay_grant = GrantInfo {
                grant_id: "relay-grant".to_string(),
                status: "active".to_string(),
                grant_session_token: None,
                expires_at: None,
                grant_summary: None,
                caller_ephemeral_pub: Some("relay-caller-epk".to_string()),
                client_ephemeral_pub: Some("saved-client-epk".to_string()),
                shared_secret_encrypted: None,
            };

            let err = reconcile_reusable_grant_for_transport(&mut conn, relay_grant)
                .expect_err("mismatched transport should require reconnect");
            assert!(err.to_string().contains(
                "saved connection transport no longer matches relay reusable authorization"
            ));
        });
    }

    #[test]
    fn test_upsert_local_connection_replaces_duplicate_client_entries() {
        with_test_data_dir_lock(|| {
            init_test_data_dir();
            let mut connections = vec![
                LocalConnection {
                    client_instance_id: "client-1".to_string(),
                    device_name: "old".to_string(),
                    platform: "macos".to_string(),
                    relay_url: "https://relay".to_string(),
                    grant_id: "grant-old".to_string(),
                    grant_mode: "permanent".to_string(),
                    caller_fingerprint: "fp-1".to_string(),
                    connected_at: 1,
                    auth_method: Some("pair_code".to_string()),
                    ssh_key_fingerprint: None,
                    ssh_key_source: None,
                    device_code: None,
                    transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                    caller_ephemeral_pub: Some("old-caller".to_string()),
                    client_ephemeral_pub: Some("old-client".to_string()),
                    shared_secret_encrypted: Some("secret-1".to_string()),
                    grant_session_token: Some(
                        encrypt_grant_session_token("session-old").expect("encrypt grant session"),
                    ),
                    grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
                    caller_long_term_fp: None,
                    peer_binding_fp: None,
                    client_long_term_fp: None,
                    grant_scope: None,
                    file_access: None,
                    computer_use: None,
                    browser_use: None,
                },
                LocalConnection {
                    client_instance_id: "client-2".to_string(),
                    device_name: "other".to_string(),
                    platform: "linux".to_string(),
                    relay_url: "https://relay".to_string(),
                    grant_id: "grant-other".to_string(),
                    grant_mode: "permanent".to_string(),
                    caller_fingerprint: "fp-2".to_string(),
                    connected_at: 2,
                    auth_method: Some("pair_code".to_string()),
                    ssh_key_fingerprint: None,
                    ssh_key_source: None,
                    device_code: None,
                    transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                    caller_ephemeral_pub: Some("other-caller".to_string()),
                    client_ephemeral_pub: Some("other-client".to_string()),
                    shared_secret_encrypted: Some("secret-2".to_string()),
                    grant_session_token: Some(
                        encrypt_grant_session_token("session-other")
                            .expect("encrypt grant session"),
                    ),
                    grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
                    caller_long_term_fp: None,
                    peer_binding_fp: None,
                    client_long_term_fp: None,
                    grant_scope: None,
                    file_access: None,
                    computer_use: None,
                    browser_use: None,
                },
            ];

            upsert_local_connection(
                &mut connections,
                LocalConnection {
                    client_instance_id: "client-1".to_string(),
                    device_name: "new".to_string(),
                    platform: "macos".to_string(),
                    relay_url: "https://relay".to_string(),
                    grant_id: "grant-new".to_string(),
                    grant_mode: "permanent".to_string(),
                    caller_fingerprint: "fp-1".to_string(),
                    connected_at: 3,
                    auth_method: Some("pair_code".to_string()),
                    ssh_key_fingerprint: None,
                    ssh_key_source: None,
                    device_code: None,
                    transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
                    caller_ephemeral_pub: Some("new-caller".to_string()),
                    client_ephemeral_pub: Some("new-client".to_string()),
                    shared_secret_encrypted: Some("secret-3".to_string()),
                    grant_session_token: Some(
                        encrypt_grant_session_token("session-new").expect("encrypt grant session"),
                    ),
                    grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
                    caller_long_term_fp: None,
                    peer_binding_fp: None,
                    client_long_term_fp: None,
                    grant_scope: None,
                    file_access: None,
                    computer_use: None,
                    browser_use: None,
                },
            );

            assert_eq!(connections.len(), 2);
            let replaced = connections
                .iter()
                .find(|conn| conn.client_instance_id == "client-1")
                .expect("replaced connection should remain");
            assert_eq!(replaced.device_name, "new");
            assert_eq!(replaced.grant_id, "grant-new");
        });
    }

    #[test]
    fn test_is_grant_scope_mismatch_error_detects_open_call_403() {
        let err = BifrostError::Network(
            "open_call failed with status 403 Forbidden: {\"code\":403,\"message\":\"grant_scope_mismatch\",\"data\":null}".to_string(),
        );

        assert!(is_grant_scope_mismatch_error(&err));
    }

    #[test]
    fn test_is_stale_remote_grant_error_detects_open_call_403() {
        let stale_messages = [
            "grant_not_active",
            "grant_revoked",
            "grant_missing_shared_secret",
            "grant_not_found",
            "grant_session_token_invalid",
        ];

        for message in stale_messages {
            let status = if message == "grant_session_token_invalid" {
                "401 Unauthorized"
            } else {
                "403 Forbidden"
            };
            let err = BifrostError::Network(format!(
                "open_call failed with status {status}: {{\"code\":-1,\"message\":\"{message}\"}}"
            ));
            assert!(
                is_stale_remote_grant_error(&err),
                "expected stale grant classification for {message}"
            );
        }
    }

    #[test]
    fn test_is_stale_remote_grant_error_rejects_scope_mismatch() {
        let err = BifrostError::Network(
            "open_call failed with status 403 Forbidden: {\"code\":403,\"message\":\"grant_scope_mismatch\",\"data\":null}".to_string(),
        );

        assert!(!is_stale_remote_grant_error(&err));
    }

    #[test]
    fn test_is_grant_session_token_invalid_error_detects_open_call_401() {
        let err = BifrostError::Network(
            "open_call failed with status 401 Unauthorized: {\"code\":-1,\"message\":\"grant_session_token_invalid\"}".to_string(),
        );

        assert!(is_grant_session_token_invalid_error(&err));
    }

    #[test]
    fn test_is_grant_session_token_invalid_error_rejects_other_401() {
        let err = BifrostError::Network(
            "open_call failed with status 401 Unauthorized: {\"code\":-1,\"message\":\"caller_pubkey_mismatch\"}".to_string(),
        );

        assert!(!is_grant_session_token_invalid_error(&err));
    }

    #[test]
    fn test_shell_scope_upgrade_error_for_ssh_key_requires_explicit_grant_update() {
        let mut conn = sample_local_connection("client-ssh", "https://relay.example");
        conn.auth_method = Some("ssh_publickey".to_string());
        conn.ssh_key_source = Some("/tmp/test.bifrost".to_string());
        conn.device_code = Some("BF-TEST".to_string());

        let err = shell_scope_upgrade_error(&conn).to_string();

        assert!(err.contains("does not allow shell.exec"));
        assert!(err.contains("bifrost setting grant update --level shell"));
        assert!(!err.contains("fresh SSH authorization"));
    }

    #[test]
    fn test_remove_matching_local_connection_removes_only_same_client_and_relay() {
        let stale = sample_local_connection("client-1", "https://relay-a");
        let mut connections = vec![
            stale.clone(),
            sample_local_connection("client-1", "https://relay-b"),
            sample_local_connection("client-2", "https://relay-a"),
        ];

        assert!(remove_matching_local_connection(&mut connections, &stale));

        assert_eq!(connections.len(), 2);
        assert!(connections.iter().any(
            |conn| conn.client_instance_id == "client-1" && conn.relay_url == "https://relay-b"
        ));
        assert!(connections.iter().any(
            |conn| conn.client_instance_id == "client-2" && conn.relay_url == "https://relay-a"
        ));
    }

    #[test]
    fn test_stale_remote_grant_error_is_actionable_without_shared_secret_text() {
        let conn = sample_local_connection("client-1", "https://relay-a");

        let message = stale_remote_grant_error(&conn).to_string();

        assert!(message.contains("expired") || message.contains("revoked"));
        assert!(message.contains("re-connect"));
        assert!(!message.contains("missing grant shared secret"));
    }

    #[test]
    fn streaming_result_completed_ok() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::Completed {
                exit_code: 0,
                duration_ms: Some(42),
                digest_ok: true,
            },
            true,
            (10, 20),
            false,
        );
        match step {
            StreamingDispatchStep::Complete(r) => {
                assert_eq!(r.exit_code, 0);
                assert_eq!(r.duration_ms, Some(42));
                assert!(!r.cancelled);
                assert!(r.stdout.is_none());
                assert!(r.stderr.is_none());
            }
            other => panic!("expected Complete, got {:?}", other),
        }
    }

    #[test]
    fn streaming_result_completed_digest_mismatch_with_verify_errs() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::Completed {
                exit_code: 0,
                duration_ms: Some(1),
                digest_ok: false,
            },
            true,
            (0, 0),
            false,
        );
        match step {
            StreamingDispatchStep::Error(msg) => assert!(msg.contains("digest")),
            other => panic!("expected Error, got {:?}", other),
        }
    }

    #[test]
    fn streaming_result_completed_digest_mismatch_without_verify_completes() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::Completed {
                exit_code: 7,
                duration_ms: Some(2),
                digest_ok: false,
            },
            false,
            (0, 0),
            false,
        );
        match step {
            StreamingDispatchStep::Complete(r) => assert_eq!(r.exit_code, 7),
            other => panic!("expected Complete, got {:?}", other),
        }
    }

    /// Regression: once the streaming dispatcher has reconnected, the running
    /// SHA-256 in `CallerStreamState` cannot be trusted (see
    /// `streaming_result_from_outcome` doc comment). A digest mismatch after a
    /// reconnect must therefore complete the call (with a warning), not surface
    /// as a hard `Error`, so long-running tasks survive a single network blip.
    #[test]
    fn streaming_result_completed_digest_mismatch_after_reconnect_completes() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::Completed {
                exit_code: 9,
                duration_ms: Some(11),
                digest_ok: false,
            },
            /* verify */ true,
            (12_345, 6_789),
            /* reconnected */ true,
        );
        match step {
            StreamingDispatchStep::Complete(r) => {
                assert_eq!(r.exit_code, 9);
                assert_eq!(r.duration_ms, Some(11));
                assert!(!r.cancelled);
            }
            other => panic!("expected Complete after reconnect, got {:?}", other),
        }
    }

    #[test]
    fn streaming_result_reconnect_propagates_offsets() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::ReconnectNeeded {
                stdout_offset: 123,
                stderr_offset: 456,
                reason: "gap".to_string(),
            },
            true,
            (0, 0),
            false,
        );
        match step {
            StreamingDispatchStep::Reconnect((so, se), reason) => {
                assert_eq!(so, 123);
                assert_eq!(se, 456);
                assert_eq!(reason, "gap");
            }
            other => panic!("expected Reconnect, got {:?}", other),
        }
    }

    #[test]
    fn streaming_result_disconnected_uses_current_heads() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::Disconnected {
                reason: "sse closed".to_string(),
            },
            true,
            (11, 22),
            false,
        );
        match step {
            StreamingDispatchStep::DisconnectResume((so, se), reason) => {
                assert_eq!(so, 11);
                assert_eq!(se, 22);
                assert_eq!(reason, "sse closed");
            }
            other => panic!("expected DisconnectResume, got {:?}", other),
        }
    }

    #[test]
    fn streaming_result_error_frame_maps_to_error() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::ErrorFrame {
                code: "E_FOO".to_string(),
                message: "boom".to_string(),
            },
            true,
            (0, 0),
            false,
        );
        match step {
            StreamingDispatchStep::Error(msg) => {
                assert!(msg.contains("E_FOO"));
                assert!(msg.contains("boom"));
            }
            other => panic!("expected Error, got {:?}", other),
        }
    }

    #[test]
    fn streaming_result_cancelled_maps_to_cancelled() {
        let step = streaming_result_from_outcome(
            StreamingSubscriptionOutcome::Cancelled,
            true,
            (0, 0),
            false,
        );
        match step {
            StreamingDispatchStep::Cancelled => {}
            other => panic!("expected Cancelled, got {:?}", other),
        }
    }

    /// Pure-helper test for the SIGTERM/SIGKILL exit hint surfaced by the
    /// streaming dispatcher when the remote child terminates with a signal.
    /// Keeps the assertion narrow (presence of the exit-code number + the
    /// `--timeout-ms` workaround hint) so future copy edits do not break it.
    #[test]
    fn streaming_completion_hint_explains_signal_exits() {
        let hint_143 = streaming_completion_hint(143).expect("143 should produce a SIGTERM hint");
        assert!(hint_143.contains("143"), "got: {hint_143}");
        assert!(hint_143.contains("SIGTERM"), "got: {hint_143}");
        assert!(hint_143.contains("--timeout-ms"), "got: {hint_143}");

        let hint_137 = streaming_completion_hint(137).expect("137 should produce a SIGKILL hint");
        assert!(hint_137.contains("137"), "got: {hint_137}");
        assert!(hint_137.contains("SIGKILL"), "got: {hint_137}");

        assert!(streaming_completion_hint(0).is_none());
        assert!(streaming_completion_hint(1).is_none());
        assert!(streaming_completion_hint(130).is_none());
    }

    #[test]
    fn validate_remote_command_exec_flags_rejects_resume_with_shell_text() {
        let args = RemoteCommandExecArgs {
            cwd: None,
            env: Vec::new(),
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: Some("echo hi".to_string()),
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: Some("abc".to_string()),
            resume_relay_token: Some("tok".to_string()),
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        };
        let err = validate_remote_command_exec_flags(&args).unwrap_err();
        assert!(
            err.contains("--resume-call-id cannot be combined with --shell-text"),
            "got: {err}"
        );
    }

    #[test]
    fn validate_remote_command_exec_flags_rejects_resume_with_argv() {
        let args = RemoteCommandExecArgs {
            cwd: None,
            env: Vec::new(),
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: None,
            argv: vec!["ls".to_string(), "-la".to_string()],
            stream: false,
            output_file: None,
            resume_call_id: Some("abc".to_string()),
            resume_relay_token: Some("tok".to_string()),
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        };
        let err = validate_remote_command_exec_flags(&args).unwrap_err();
        assert!(
            err.contains("--resume-call-id cannot be combined with a trailing program"),
            "got: {err}"
        );
    }

    #[test]
    fn validate_remote_command_exec_flags_allows_plain_resume() {
        let args = RemoteCommandExecArgs {
            cwd: None,
            env: Vec::new(),
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: None,
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: Some("abc".to_string()),
            resume_relay_token: Some("tok".to_string()),
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        };
        assert!(validate_remote_command_exec_flags(&args).is_ok());
    }

    #[test]
    fn validate_remote_command_exec_flags_allows_fresh_shell_text() {
        let args = RemoteCommandExecArgs {
            cwd: None,
            env: Vec::new(),
            timeout_ms: None,
            detach: false,
            login: false,
            shell_text: Some("echo hi".to_string()),
            argv: Vec::new(),
            stream: false,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: None,
            no_verify_digest: false,
            stdin: false,
            pty: false,
            interactive: false,
        };
        assert!(validate_remote_command_exec_flags(&args).is_ok());
    }

    #[test]
    fn post_exit_guard_prevents_idle_deadline_reset() {
        // Phase 6: once exit has been observed, the idle-deadline reset
        // on incoming SSE chunks MUST be suppressed so the 3s grace is
        // authoritative. A cadence of post-exit frames tighter than the
        // grace must not extend the timer indefinitely.
        assert!(should_reset_idle_deadline_on_chunk(false));
        assert!(!should_reset_idle_deadline_on_chunk(true));
    }

    #[test]
    fn sse_stream_frame_with_forward_gap_bubbles_up_offset_ahead() {
        // Phase 6: integration check that combines the SSE decoder
        // (parse_stream_frame_from_sse_data) with the state machine
        // (CallerStreamState::feed). A relay-shaped
        // {call_id, frame_json: "<Stdout offset=10 ...>"} payload whose
        // offset starts strictly past head must produce
        // StreamIngestError::OffsetAhead, not a silent digest mismatch.
        use crate::commands::caller_stream_frame::{
            parse_stream_frame_from_sse_data, CallerStreamState, StreamIngestError,
        };

        // Build the stringified StreamFrame then wrap it in the relay envelope.
        // Using serde_json::json! avoids fragile manual backslash-escaping.
        let first_inner = serde_json::json!({
            "kind": "stdout",
            "seq": 0u64,
            "offset": 0u64,
            "data_b64": "YWJj", // "abc"
        })
        .to_string();
        let first = serde_json::json!({
            "call_id": "c1",
            "frame_json": first_inner,
        })
        .to_string();

        let mut state = CallerStreamState::new(Vec::new(), Vec::new(), false);
        let f = parse_stream_frame_from_sse_data(&first).expect("parse first");
        state.feed(&f).expect("feed first");
        assert_eq!(state.stdout_head(), 3);

        let gap_inner = serde_json::json!({
            "kind": "stdout",
            "seq": 1u64,
            "offset": 10u64,
            "data_b64": "WFla", // "XYZ"
        })
        .to_string();
        let gap = serde_json::json!({
            "call_id": "c1",
            "frame_json": gap_inner,
        })
        .to_string();
        let f = parse_stream_frame_from_sse_data(&gap).expect("parse gap");
        let err = state.feed(&f).unwrap_err();
        match err {
            StreamIngestError::OffsetAhead {
                kind,
                got,
                expected,
            } => {
                assert_eq!(kind, "stdout");
                assert_eq!(got, 10);
                assert_eq!(expected, 3);
            }
            other => panic!("expected OffsetAhead, got {other:?}"),
        }
    }

    #[test]
    fn sha256_hex_empty_input_matches_known_digest() {
        let hex = sha256_hex(b"");
        assert_eq!(
            hex,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn sha256_hex_abc_matches_known_digest() {
        let hex = sha256_hex(b"abc");
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hex_lower_formats_bytes_as_lowercase_hex() {
        let bytes = [0x00u8, 0x01, 0xAB, 0xCD, 0xFF];
        assert_eq!(hex_lower(&bytes), "0001abcdff".to_string());
    }

    #[test]
    fn ed25519_public_key_to_spki_der_prefix_and_key() {
        let public_key = [0x11u8; 32];
        let der = ed25519_public_key_to_spki_der(&public_key);
        assert_eq!(der.len(), 12 + public_key.len());
        assert_eq!(
            &der[..12],
            &[0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00]
        );
        assert_eq!(&der[12..], &public_key);
    }

    #[test]
    fn derive_device_code_is_deterministic_and_prefixed() {
        let der = vec![0x42u8; 64];
        let code1 = derive_device_code(&der);
        let code2 = derive_device_code(&der);
        assert_eq!(code1, code2);
        assert!(code1.starts_with("BF-"));
        assert_eq!(code1.len(), 3 + 16);
        let suffix = &code1[3..];
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn derive_device_code_varies_with_input() {
        let der1 = vec![0x01u8; 64];
        let der2 = vec![0x02u8; 64];
        let code1 = derive_device_code(&der1);
        let code2 = derive_device_code(&der2);
        assert_ne!(code1, code2);
    }

    #[test]
    fn truncate_returns_original_when_shorter_than_max() {
        let s = "hello";
        assert_eq!(truncate(s, 10), "hello".to_string());
    }

    #[test]
    fn truncate_returns_original_when_equal_to_max() {
        let s = "hello";
        assert_eq!(truncate(s, 5), "hello".to_string());
    }

    #[test]
    fn truncate_appends_suffix_when_truncated() {
        let s = "abcdef";
        let t = truncate(s, 3);
        assert!(t.starts_with("abc"));
        assert!(t.ends_with("...(truncated)"));
    }

    #[test]
    fn synthesized_cancelled_result_has_expected_shape() {
        let r = synthesized_cancelled_result();
        assert_eq!(r.exit_code, 130);
        assert!(r.cancelled);
        assert_eq!(r.stderr.as_deref(), Some("remote call cancelled by caller"));
        assert!(r.stdout.is_none());
    }

    #[test]
    fn retryable_cancel_settle_error_matches_cancel_call_429() {
        let err = BifrostError::Network(
            "cancel_call failed with status 429 Too Many Requests".to_string(),
        );
        assert!(is_retryable_cancel_settle_error(&err));
    }

    #[test]
    fn retryable_cancel_settle_error_matches_too_many_requests_message() {
        let err = BifrostError::Network("too many requests, retry after 10s".to_string());
        assert!(is_retryable_cancel_settle_error(&err));
    }

    #[test]
    fn retryable_cancel_settle_error_rejects_other_network_errors() {
        let err = BifrostError::Network("some other network error".to_string());
        assert!(!is_retryable_cancel_settle_error(&err));
    }

    #[test]
    fn ambiguous_cancel_settle_result_false_when_cancelled_flag_set() {
        let result = CallResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
            duration_ms: None,
            cancelled: true,
        };
        assert!(!is_ambiguous_cancel_settle_result(&result));
    }

    #[test]
    fn ambiguous_cancel_settle_result_false_when_non_zero_exit_code() {
        let result = CallResult {
            exit_code: 1,
            stdout: None,
            stderr: None,
            duration_ms: None,
            cancelled: false,
        };
        assert!(!is_ambiguous_cancel_settle_result(&result));
    }

    #[test]
    fn parse_call_terminal_status_accepts_all_terminal_states() {
        for status in ["cancelled", "completed", "failed", "timeout"] {
            let payload = serde_json::json!({
                "call_id": "c1",
                "status": status,
            });
            assert_eq!(parse_call_terminal_status(&payload), Some(status));
        }
    }

    #[test]
    fn parse_call_terminal_status_missing_or_non_string_yields_none() {
        let payload = serde_json::json!({ "call_id": "c1" });
        assert_eq!(parse_call_terminal_status(&payload), None);

        let payload = serde_json::json!({
            "call_id": "c1",
            "status": 123,
        });
        assert_eq!(parse_call_terminal_status(&payload), None);
    }

    #[test]
    fn render_search_size_formats_units() {
        assert_eq!(render_search_size(0), "0B");
        assert_eq!(render_search_size(999), "999B");
        assert_eq!(render_search_size(1024), "1.0KB");
        assert_eq!(render_search_size(10 * 1024 * 1024), "10.0MB");
    }

    #[test]
    fn render_search_duration_formats_ms_and_seconds() {
        assert_eq!(render_search_duration(0), "...".to_string());
        assert_eq!(render_search_duration(1), "1ms".to_string());
        assert_eq!(render_search_duration(1500), "1.50s".to_string());
    }

    #[test]
    fn render_search_number_formats_k_and_m_suffixes() {
        assert_eq!(render_search_number(42), "42".to_string());
        assert_eq!(render_search_number(1_200), "1.2K".to_string());
        assert_eq!(render_search_number(2_500_000), "2.5M".to_string());
    }

    #[test]
    fn should_stream_remote_render_only_for_raw_mode() {
        let raw = RemoteRenderMode::Raw;
        assert!(should_stream_remote_render(&raw));

        let search = RemoteRenderMode::Search {
            format: OutputFormat::Table,
            no_color: false,
            keyword: String::new(),
            max_scan: None,
            max_results: None,
        };
        assert!(!should_stream_remote_render(&search));

        let traffic = RemoteRenderMode::TrafficList {
            format: OutputFormat::Compact,
            no_color: true,
        };
        assert!(!should_stream_remote_render(&traffic));
    }

    #[cfg(unix)]
    #[test]
    fn warn_if_ssh_key_permissions_are_too_open_does_not_panic() {
        use std::fs::{self, File};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("key");
        File::create(&path).expect("create key");

        // Mode 0o600 should not trigger any warning logic that panics.
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o600);
        fs::set_permissions(&path, perms).unwrap();
        warn_if_ssh_key_permissions_are_too_open(&path);

        // Mode 0o777 should emit a warning but must not panic.
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o777);
        fs::set_permissions(&path, perms).unwrap();
        warn_if_ssh_key_permissions_are_too_open(&path);
    }

    // ---------- remote_file_error_hint coverage for new branches ----------

    #[test]
    fn test_remote_file_error_hint_op_not_permitted() {
        let stderr =
            "[file.op_not_permitted] requested op read_many is not permitted by the active policy";
        let hint = remote_file_error_hint(stderr).expect("hint should be present");
        assert!(
            hint.contains("`remote file read`"),
            "hint should point at the per-file read fallback, got: {hint}"
        );
        assert!(
            hint.contains("read_many"),
            "hint should name the read_many op so callers know what to enable, got: {hint}"
        );
    }

    #[test]
    fn test_remote_file_error_hint_anchor_not_found() {
        let stderr = "[file.anchor_not_found] old_string not found in 'foo.rs'";
        let hint = remote_file_error_hint(stderr).expect("hint should be present");
        assert!(
            hint.contains("Re-`read`") && hint.contains("re-anchor"),
            "hint should tell agent to re-read and re-anchor, got: {hint}"
        );
    }

    #[test]
    fn test_remote_file_error_hint_anchor_not_unique() {
        let stderr = "[file.anchor_not_unique] old_string found 3 time(s) in 'foo.rs', expected 1";
        let hint = remote_file_error_hint(stderr).expect("hint should be present");
        assert!(
            hint.contains("expected_count"),
            "hint should mention expected_count, got: {hint}"
        );
        assert!(
            hint.contains("more specific old_string"),
            "hint should suggest a more specific old_string, got: {hint}"
        );
    }

    #[test]
    fn test_remote_file_error_hint_out_of_scope_mentions_repo_tmp() {
        let stderr = "[file.out_of_scope] path /tmp/foo is outside the granted roots";
        let hint = remote_file_error_hint(stderr).expect("hint should be present");
        assert!(
            hint.contains("scratch-dir"),
            "hint should point ephemeral writes at `remote file scratch-dir`, got: {hint}"
        );
        assert!(
            hint.contains("FileAccessPolicy"),
            "hint should keep the FileAccessPolicy guidance, got: {hint}"
        );
    }

    // ---------- format_mtime_rfc3339 snapshot ----------

    #[test]
    fn test_format_mtime_rfc3339_renders_utc_z() {
        // 2026-06-16T12:34:56Z
        let ts = 1_781_613_296_i64;
        let formatted = format_mtime_rfc3339(ts).expect("timestamp should be representable");
        assert_eq!(formatted, "2026-06-16T12:34:56Z");
    }

    #[test]
    fn test_format_mtime_rfc3339_handles_epoch() {
        let formatted = format_mtime_rfc3339(0).expect("epoch should format");
        assert_eq!(formatted, "1970-01-01T00:00:00Z");
    }
}

#[cfg(test)]
mod coverage_boost {
    use super::*;
    use crate::commands::search::SearchResultItem;
    use bifrost_command::{SearchArgs, TrafficClearArgs};
    use serde_json::{json, Value};
    use std::sync::OnceLock;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn with_connections_lock<T>(f: impl FnOnce() -> T) -> T {
        let _async_guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.blocking_lock();
        let _guard = REMOTE_TEST_DATA_DIR_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f()
    }

    fn init_test_data_dir() {
        static TEST_DATA_DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
        let dir = TEST_DATA_DIR.get_or_init(|| tempfile::tempdir().expect("create temp dir"));
        bifrost_storage::set_data_dir(dir.path().to_path_buf());
    }

    fn sample_local_connection(client_id: &str, relay_url: &str) -> LocalConnection {
        LocalConnection {
            client_instance_id: client_id.to_string(),
            device_name: "device".to_string(),
            platform: "macos".to_string(),
            relay_url: relay_url.to_string(),
            grant_id: format!("grant-{client_id}"),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "fp-1".to_string(),
            connected_at: 1,
            auth_method: Some("pair_code".to_string()),
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
            caller_ephemeral_pub: Some("caller-epk".to_string()),
            client_ephemeral_pub: Some("client-epk".to_string()),
            shared_secret_encrypted: None,
            grant_session_token: None,
            grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
            caller_long_term_fp: None,
            peer_binding_fp: None,
            client_long_term_fp: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        }
    }

    fn sample_authorized_connection(client_id: &str, relay_url: &str) -> LocalConnection {
        let mut conn = sample_local_connection(client_id, relay_url);
        conn.shared_secret_encrypted =
            Some(encrypt_local_secret(b"secret").expect("encrypt shared secret"));
        conn.grant_session_token =
            Some(encrypt_grant_session_token("session-token").expect("encrypt grant session"));
        conn
    }

    fn sample_remote_job(call_id: &str, relay_url: &str, token: &str) -> RemoteJobRecord {
        RemoteJobRecord {
            call_id: call_id.to_string(),
            relay_token_encrypted: encrypt_local_secret(token.as_bytes()).expect("encrypt token"),
            relay_url: relay_url.to_string(),
            client_instance_id: Some("client-1".to_string()),
            device_name: Some("device".to_string()),
            command_preview: Some("cargo test".to_string()),
            status: "running".to_string(),
            exit_code: None,
            call_nonce: Some("job-call-nonce-0000000001".to_string()),
            created_at: 10,
            updated_at: 10,
        }
    }

    // --- Digest helpers ---

    #[test]
    fn sha256_hex_computes_known_digest() {
        let digest = sha256_hex(b"abc");
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    // --- Shell exec env and query args JSON ---

    #[test]
    fn remote_shell_exec_env_empty_returns_none() {
        assert!(remote_shell_exec_env(&[]).is_none());
    }

    #[test]
    fn remote_shell_exec_env_collects_pairs_into_map() {
        let env = remote_shell_exec_env(&[
            ("A".to_string(), "1".to_string()),
            ("B".to_string(), "2".to_string()),
        ])
        .expect("env map should be populated");
        assert_eq!(env.get("A").map(String::as_str), Some("1"));
        assert_eq!(env.get("B").map(String::as_str), Some("2"));
    }

    #[test]
    fn query_args_json_handles_search_variant() {
        let query = CanonicalQueryCommand::Search(SearchArgs {
            keyword: "needle".to_string(),
            limit: Some(10),
            ..SearchArgs::default()
        });

        let json_str = query_args_json(&query).expect("search args_json");
        let v: Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(v.get("keyword").and_then(|k| k.as_str()), Some("needle"));
    }

    #[test]
    fn query_args_json_handles_traffic_list_variant() {
        let args = TrafficListArgs {
            limit: Some(5),
            cursor: Some(42),
            direction: TrafficListDirection::Backward,
            host: Some("example.com".to_string()),
            ..TrafficListArgs::default()
        };
        let query = CanonicalQueryCommand::TrafficList(args.clone());

        let json_str = query_args_json(&query).expect("traffic list args_json");
        let v: Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(v.get("limit").and_then(|k| k.as_u64()), Some(5));
        assert_eq!(v.get("cursor").and_then(|k| k.as_u64()), Some(42));
        assert_eq!(v.get("host").and_then(|k| k.as_str()), Some("example.com"));
    }

    #[test]
    fn query_args_json_handles_traffic_get_variant() {
        let query = CanonicalQueryCommand::TrafficGet(TrafficGetArgs {
            id: "REQ-1".to_string(),
            request_body: true,
            response_body: false,
            ..Default::default()
        });

        let json_str = query_args_json(&query).expect("traffic get args_json");
        let v: Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(v.get("id").and_then(|k| k.as_str()), Some("REQ-1"));
        assert_eq!(v.get("request_body").and_then(|k| k.as_bool()), Some(true));
        assert_eq!(
            v.get("response_body").and_then(|k| k.as_bool()),
            Some(false)
        );
    }

    #[test]
    fn query_args_json_handles_traffic_clear_variant() {
        let query = CanonicalQueryCommand::TrafficClear(TrafficClearArgs {
            ids: Some(vec!["REQ-1".to_string(), "REQ-2".to_string()]),
        });

        let json_str = query_args_json(&query).expect("traffic clear args_json");
        let v: Value = serde_json::from_str(&json_str).expect("valid json");
        let ids = v
            .get("ids")
            .and_then(|ids| ids.as_array())
            .expect("ids array");
        assert_eq!(ids.len(), 2);
    }

    // --- Remote search string helpers ---

    #[test]
    fn truncate_search_str_returns_original_for_short_input() {
        let s = "hello";
        assert_eq!(truncate_search_str(s, 10), "hello".to_string());
    }

    #[test]
    fn truncate_search_str_truncates_and_appends_ellipsis() {
        let s = "abcdef";
        let t = truncate_search_str(s, 4);
        assert!(t.starts_with("a"));
        assert!(t.ends_with("..."));
    }

    #[test]
    fn highlight_remote_search_keyword_no_color_or_empty_keyword_is_passthrough() {
        let s = "Hello World";
        assert_eq!(highlight_remote_search_keyword(s, "", true), s);
        assert_eq!(highlight_remote_search_keyword(s, "world", false), s);
    }

    #[test]
    fn highlight_remote_search_keyword_wraps_matches_in_escape_sequences() {
        let s = "hello hello";
        let highlighted = highlight_remote_search_keyword(s, "he", true);
        assert!(highlighted.contains("\x1b[1;33m"));
        assert!(highlighted.contains("\x1b[0m"));
        assert!(highlighted.to_lowercase().contains("he"));
    }

    // --- Remote search SSE decoder & renderer ---

    #[test]
    fn remote_search_sse_decoder_parses_result_progress_done_error() {
        let mut decoder = RemoteSearchSseDecoder::default();

        let result_payload = json!({
            "record": {
                "id": "REQ-1",
                "seq": 1u64,
                "ts": 123u64,
                "m": "GET",
                "h": "example.com",
                "p": "/",
                "s": 200u16,
                "ct": null,
                "req_ct": null,
                "req_sz": 10usize,
                "res_sz": 20usize,
                "dur": 30u64,
                "proto": "HTTP/1.1",
                "cip": "127.0.0.1",
                "capp": "curl",
                "flags": 0u32,
                "fc": 0usize,
                "st": "ok",
                "et": null,
            },
            "matches": [],
        });

        let progress_payload = json!({
            "total_searched": 10usize,
            "total_matched": 2usize,
            "next_cursor": null,
            "has_more_hint": false,
            "iterations": 1usize,
        });

        let done_payload = json!({
            "total_searched": 10usize,
            "total_matched": 2usize,
            "next_cursor": 5u64,
            "has_more": true,
            "search_id": "sid",
        });

        let error_payload = json!({ "message": "boom" });

        let sse = format!(
            "event: result\n\
             data: {}\n\
             \n\
             event: progress\n\
             data: {}\n\
             \n\
             event: done\n\
             data: {}\n\
             \n\
             event: error\n\
             data: {}\n\
             \n",
            result_payload, progress_payload, done_payload, error_payload,
        );

        let events = decoder
            .push_chunk(&sse)
            .expect("decoder should produce events");
        assert_eq!(events.len(), 4);
    }

    #[test]
    fn remote_search_sse_decoder_handles_partial_chunks() {
        let mut decoder = RemoteSearchSseDecoder::default();
        let progress_payload = json!({
            "total_searched": 1usize,
            "total_matched": 0usize,
            "next_cursor": null,
            "has_more_hint": false,
            "iterations": 0usize,
        })
        .to_string();

        let part1 = format!("event: progress\ndata: {}", progress_payload);
        let part2 = "\n\n";

        let ev1 = decoder.push_chunk(&part1).expect("no error");
        assert!(ev1.is_empty());
        let ev2 = decoder.push_chunk(part2).expect("no error");
        assert_eq!(ev2.len(), 1);
    }

    #[test]
    fn remote_search_renderer_table_accumulates_results_and_done_state() {
        let render_mode = RemoteRenderMode::Search {
            format: OutputFormat::Table,
            no_color: true,
            keyword: "needle".to_string(),
            max_scan: Some(50),
            max_results: Some(3),
        };
        let mut renderer = RemoteSearchRenderer::from_render_mode(&render_mode)
            .expect("renderer should be constructed");

        let item: SearchResultItem = serde_json::from_value(json!({
            "record": {
                "id": "REQ-1",
                "seq": 1u64,
                "ts": 123u64,
                "m": "GET",
                "h": "example.com",
                "p": "/v1",
                "s": 200u16,
                "ct": null,
                "req_ct": null,
                "req_sz": 10usize,
                "res_sz": 20usize,
                "dur": 30u64,
                "proto": "HTTP/1.1",
                "cip": "127.0.0.1",
                "capp": "curl",
                "flags": 0u32,
                "fc": 0usize,
                "st": "ok",
                "et": null,
            },
            "matches": [{
                "field": "host",
                "preview": "example.com",
                "offset": 0usize,
            }],
        }))
        .expect("decode search result");

        renderer
            .render_event(RemoteSearchEvent::Result(Box::new(item)))
            .expect("render result");

        renderer
            .render_event(RemoteSearchEvent::Progress(RemoteSearchProgressPayload {
                total_searched: 5,
                total_matched: 1,
                next_cursor: None,
                has_more_hint: false,
                iterations: 1,
            }))
            .expect("render progress");

        renderer
            .render_event(RemoteSearchEvent::Done(RemoteSearchDonePayload {
                total_searched: 10,
                total_matched: 2,
                next_cursor: Some(5),
                has_more: true,
                search_id: "sid".to_string(),
            }))
            .expect("render done");

        assert_eq!(renderer.total_searched, 10);
        assert_eq!(renderer.total_matched, 2);
        assert!(renderer.has_more);
    }

    #[test]
    fn remote_search_renderer_json_collects_results() {
        let render_mode = RemoteRenderMode::Search {
            format: OutputFormat::Json,
            no_color: true,
            keyword: String::new(),
            max_scan: None,
            max_results: None,
        };
        let mut renderer = RemoteSearchRenderer::from_render_mode(&render_mode)
            .expect("renderer should be constructed");

        let item: SearchResultItem = serde_json::from_value(json!({
            "record": {
                "id": "REQ-2",
                "seq": 2u64,
                "ts": 1u64,
                "m": "POST",
                "h": "example.com",
                "p": "/v2",
                "s": 201u16,
                "ct": null,
                "req_ct": null,
                "req_sz": 5usize,
                "res_sz": 15usize,
                "dur": 5u64,
                "proto": "HTTP/2",
                "cip": "127.0.0.1",
                "capp": null,
                "flags": 0u32,
                "fc": 0usize,
                "st": "ok",
                "et": null,
            },
            "matches": [],
        }))
        .expect("decode search result");

        renderer
            .render_event(RemoteSearchEvent::Result(Box::new(item)))
            .expect("render result");
        renderer
            .render_event(RemoteSearchEvent::Done(RemoteSearchDonePayload {
                total_searched: 1,
                total_matched: 1,
                next_cursor: None,
                has_more: false,
                search_id: "s".to_string(),
            }))
            .expect("render done");

        assert_eq!(renderer.json_results.len(), 1);
        assert_eq!(renderer.total_matched, 1);
        assert_eq!(renderer.total_searched, 1);
    }

    #[test]
    fn remote_search_renderer_from_render_mode_non_search_returns_none() {
        let render_mode = RemoteRenderMode::Raw;
        assert!(RemoteSearchRenderer::from_render_mode(&render_mode).is_none());
    }

    // --- Connection file helpers and resolver ---

    #[test]
    fn load_connections_missing_file_returns_empty_vec() {
        with_connections_lock(|| {
            init_test_data_dir();
            let path = connections_path();
            let _ = std::fs::remove_file(&path);
            let loaded = load_connections().expect("load should succeed");
            assert!(loaded.is_empty());
        });
    }

    #[test]
    fn save_and_load_connections_roundtrip() {
        with_connections_lock(|| {
            init_test_data_dir();
            let connections = vec![sample_local_connection("client-1", "https://relay-a")];
            save_connections(&connections).expect("save");
            let _loaded = load_connections().expect("load");
        });
    }

    #[test]
    fn load_remote_jobs_missing_file_returns_empty_vec() {
        with_connections_lock(|| {
            init_test_data_dir();
            let _ = std::fs::remove_file(remote_jobs_path());
            let loaded = load_remote_jobs().expect("load remote jobs");
            assert!(loaded.is_empty());
        });
    }

    #[test]
    fn remember_remote_job_persists_encrypted_token_and_resolves_by_call_id() {
        with_connections_lock(|| {
            init_test_data_dir();
            let _ = std::fs::remove_file(remote_jobs_path());
            remember_remote_job(sample_remote_job("call-1", "https://relay-a", "tok-1"))
                .expect("remember job");

            let jobs = load_remote_jobs().expect("load remote jobs");
            assert_eq!(jobs.len(), 1);
            assert_ne!(jobs[0].relay_token_encrypted, "tok-1");

            let (token, relay_url) = resolve_remote_job("call-1").expect("resolve job");
            assert_eq!(token, "tok-1");
            assert_eq!(relay_url, "https://relay-a");
        });
    }

    #[test]
    fn resolve_remote_job_without_cache_returns_actionable_error() {
        with_connections_lock(|| {
            init_test_data_dir();
            let _ = std::fs::remove_file(remote_jobs_path());
            let err = resolve_remote_job("missing-call").expect_err("resolve should fail");
            let msg = err.to_string();
            assert!(msg.contains("no local remote job cache"));
            assert!(msg.contains("bifrost remote job list"));
        });
    }

    #[test]
    fn update_remote_job_status_persists_exit_code() {
        with_connections_lock(|| {
            init_test_data_dir();
            let path = remote_jobs_path();
            let _ = std::fs::remove_file(&path);
            remember_remote_job_at(
                &path,
                sample_remote_job("call-2", "https://relay-a", "tok-2"),
            )
            .expect("remember job");

            update_remote_job_status_at(&path, "call-2", "exited", Some(7)).expect("update status");

            let jobs = load_remote_jobs_from_path(&path).expect("load remote jobs");
            let job = jobs
                .iter()
                .find(|job| job.call_id == "call-2")
                .expect("updated job");
            assert_eq!(job.status, "exited");
            assert_eq!(job.exit_code, Some(7));
            assert!(job.updated_at >= job.created_at);
        });
    }

    #[test]
    fn remove_stale_local_connection_persists_changes() {
        with_connections_lock(|| {
            init_test_data_dir();
            let mut connections = vec![
                sample_local_connection("client-1", "https://relay-a"),
                sample_local_connection("client-2", "https://relay-a"),
            ];
            save_connections(&connections).expect("save initial");
            let stale = connections[0].clone();
            let removed =
                remove_stale_local_connection(&mut connections, &stale).expect("remove stale");
            assert!(removed);
            assert_eq!(connections.len(), 1);
            assert_eq!(connections[0].client_instance_id, "client-2");
        });
    }

    #[test]
    fn resolve_local_connection_errors_when_no_saved_connections() {
        let err = resolve_local_connection(&[], None).expect_err("should fail");
        assert!(err
            .to_string()
            .contains("no saved connection, please run `bifrost remote conn up"));
    }

    #[test]
    fn resolve_local_connection_single_connection_without_client_id() {
        let conn = sample_local_connection("client-1", "https://relay-a");
        let resolved =
            resolve_local_connection(std::slice::from_ref(&conn), None).expect("resolve");
        assert_eq!(resolved.client_instance_id, conn.client_instance_id);
    }

    #[test]
    fn resolve_local_connection_explicit_full_client_id_matches() {
        let conn = sample_local_connection("client-full", "https://relay-a");
        let resolved = resolve_local_connection(std::slice::from_ref(&conn), Some("client-full"))
            .expect("resolve");
        assert_eq!(resolved.client_instance_id, "client-full");
    }

    #[test]
    fn resolve_local_connection_explicit_device_label_prefix_matches() {
        let mut conn = sample_local_connection("client-full", "https://relay-a");
        conn.device_name = "devbox-mac".to_string();
        let resolved =
            resolve_local_connection(std::slice::from_ref(&conn), Some("devbox")).expect("resolve");
        assert_eq!(resolved.client_instance_id, "client-full");
    }

    #[test]
    fn resolve_local_connection_multiple_noninteractive_lists_choices() {
        let conn_a = sample_local_connection("client-aaaaaaaa", "https://relay-a");
        let mut conn_b = sample_local_connection("client-bbbbbbbb", "https://relay-a");
        conn_b.device_name = "macbook".to_string();
        let err = resolve_local_connection_with_terminal(&[conn_a, conn_b], None, false)
            .expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains("multiple saved connections"));
        assert!(msg.contains("--client-id client-aaaa"));
        assert!(msg.contains("--client-id client-bbbb"));
        assert!(msg.contains(DEFAULT_REMOTE_CLIENT_ID_ENV_VAR));
        assert!(msg.contains("bifrost remote --client-id"));
    }

    #[test]
    fn resolve_local_connection_explicit_prefix_with_no_match_errors() {
        let conn = sample_local_connection("client-1", "https://relay-a");
        let err =
            resolve_local_connection(&[conn], Some("does-not-exist")).expect_err("should fail");
        assert!(err.to_string().contains("no saved connection matching"));
    }

    #[test]
    fn idle_timeout_message_mentions_seconds_and_job_watch() {
        let msg = remote_call_idle_timeout_message(CALL_EVENT_TIMEOUT_SECS);
        assert!(msg.contains("300s"));
        assert!(msg.contains("idle timeout"));
        assert!(msg.contains("remote exec --detach"));
        assert!(msg.contains("remote job watch"));
    }

    // --- Shell scope upgrade error variants ---

    #[test]
    fn shell_scope_upgrade_error_for_ssh_key_mentions_ssh_prompt() {
        let mut conn = sample_local_connection("client-1", "https://relay-a");
        conn.auth_method = Some("ssh_publickey".to_string());
        conn.ssh_key_source = Some("env".to_string());
        conn.device_code = Some("BF-0123".to_string());

        let msg = shell_scope_upgrade_error(&conn).to_string();
        assert!(msg.contains("does not allow shell.exec"));
        assert!(msg.contains("--level shell"));
    }

    #[test]
    fn shell_scope_upgrade_error_readonly_suggests_pair_code() {
        let conn = sample_local_connection("client-1", "https://relay-a");
        let msg = shell_scope_upgrade_error(&conn).to_string();
        assert!(msg.contains("read-only"));
        assert!(msg.contains("bifrost remote conn up <pair-code>"));
    }

    // --- Env SSH key normalization and key parsing helpers ---

    #[test]
    fn normalize_env_ssh_key_value_passthrough_for_real_newlines() {
        let input = format!("{BIFROST_KEY_BEGIN}\nline1\n{BIFROST_KEY_END}\n");
        let normalized = normalize_env_ssh_key_value(input.clone());
        assert_eq!(normalized, input);
    }

    #[test]
    fn normalize_env_ssh_key_value_unescapes_backslash_n_sequences() {
        let encoded = format!("{BIFROST_KEY_BEGIN}\\nline1\\n{BIFROST_KEY_END}\\n");
        let normalized = normalize_env_ssh_key_value(encoded);
        assert!(normalized.contains('\n'));
        assert!(!normalized.contains("\\n"));
    }

    #[test]
    fn parse_bifrost_key_file_returns_none_for_non_bifrost_file() {
        let text = "no magic header here";
        let parsed = parse_bifrost_key_file(text).expect("parse ok");
        assert!(parsed.is_none());
    }

    #[test]
    fn parse_bifrost_key_file_requires_device_code_header() {
        let pkcs8_b64 = base64::engine::general_purpose::STANDARD.encode(b"dummy-pkcs8-data");
        let text = format!("{BIFROST_KEY_BEGIN}\n{}\n{BIFROST_KEY_END}\n", pkcs8_b64);
        let err = parse_bifrost_key_file(&text).expect_err("missing Device-Code should error");
        assert!(err
            .to_string()
            .contains("Bifrost SSH key file is missing `Device-Code:` header"));
    }

    #[test]
    fn parse_pem_block_decodes_base64_body() {
        let pkcs8_bytes = vec![1u8, 2, 3, 4];
        let encoded = base64::engine::general_purpose::STANDARD.encode(&pkcs8_bytes);
        let text = format!("{PKCS8_KEY_BEGIN}\n{}\n{PKCS8_KEY_END}\n", encoded);
        let decoded = parse_pem_block(&text, PKCS8_KEY_BEGIN, PKCS8_KEY_END)
            .expect("no error")
            .expect("pem block found");
        assert_eq!(decoded, pkcs8_bytes);
    }

    #[test]
    fn parse_pem_block_missing_markers_returns_none() {
        let text = "-----BEGIN OTHER-----\nABC\n-----END OTHER-----";
        let decoded = parse_pem_block(text, PKCS8_KEY_BEGIN, PKCS8_KEY_END).expect("no error");
        assert!(decoded.is_none());
    }

    #[test]
    fn parse_ssh_private_key_bytes_binary_passes_through() {
        let raw = [0u8, 1, 2, 3];
        let (pkcs8, device_code) = parse_ssh_private_key_bytes(&raw).expect("parse");
        assert_eq!(pkcs8, raw);
        assert!(device_code.is_none());
    }

    #[test]
    fn parse_ssh_private_key_bytes_prefers_bifrost_format() {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("pkcs8");
        let rendered = format!(
            "{BIFROST_KEY_BEGIN}\nDevice-Code: BF-0000000000000000\n{}\n{BIFROST_KEY_END}\n",
            base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref())
        );
        let (parsed_pkcs8, device_code) =
            parse_ssh_private_key_bytes(rendered.as_bytes()).expect("parse");
        assert_eq!(parsed_pkcs8, pkcs8.as_ref());
        assert_eq!(device_code.as_deref(), Some("BF-0000000000000000"));
    }

    #[test]
    fn load_ssh_key_respects_device_code_override() {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("pkcs8");
        let rendered = format!(
            "{BIFROST_KEY_BEGIN}\nDevice-Code: BF-AAAAAAAAAAAAAAAA\n{}\n{BIFROST_KEY_END}\n",
            base64::engine::general_purpose::STANDARD.encode(pkcs8.as_ref())
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("key");
        std::fs::write(&path, rendered).expect("write key");

        let loaded =
            load_ssh_key(path.to_str().unwrap(), Some("BF-OVERRIDE-1234")).expect("load ssh key");
        assert_eq!(loaded.device_code, "BF-OVERRIDE-1234");
    }

    #[test]
    fn read_ssh_key_source_reads_from_file_spec() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("k");
        std::fs::write(&path, "key-content").expect("write key");

        let (raw, label, file_path) = read_ssh_key_source(path.to_str().unwrap()).expect("read");
        assert_eq!(raw, b"key-content");
        assert!(label.contains("k"));
        assert_eq!(file_path.as_deref(), Some(path.as_path()));
    }

    // --- Encrypted frame and exit payload helpers ---

    fn test_transport_v3(call_nonce: &str) -> OpenCallTransportContext {
        OpenCallTransportContext {
            client_instance_id: "client-test-1".to_string(),
            caller_ephemeral_pub: "caller-epk".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            shared_secret: b"01234567890123456789012345678901".to_vec(),
            caller_long_term_fp: "sha256:caller-fp".to_string(),
            peer_binding_fp: String::new(),
            caller_call_nonce: call_nonce.to_string(),
        }
    }

    fn encrypt_test_stdout_envelope(
        transport: &OpenCallTransportContext,
        call_id: &str,
        seq: u64,
        chunk: &str,
    ) -> Value {
        let subkey = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStdout,
        )
        .expect("stdout subkey");
        let aad = build_call_frame_aad_v3(call_id, seq, FrameDirection::ClientToCaller, "stdout");
        let payload = encrypt_call_payload_v3(&json!({ "chunk": chunk }), &subkey, &aad)
            .expect("encrypt stdout");
        serde_json::to_value(AdminEncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
        .expect("serialize envelope")
    }

    fn encrypt_test_exit_payload(
        transport: &OpenCallTransportContext,
        call_id: &str,
        exit: &EncryptedExitPayload,
    ) -> EncryptedPayload {
        let subkey = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit subkey");
        let aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        encrypt_call_payload_v3(exit, &subkey, &aad).expect("encrypt exit")
    }

    #[test]
    fn encrypt_caller_input_frame_roundtrip_decrypts_payload() {
        let transport = test_transport_v3("call-nonce-input-000001");
        let call_id = "call-1";
        let seq = 5u64;
        let plaintext = b"hello-input";

        let envelope_json = encrypt_caller_input_frame(&transport, call_id, seq, plaintext)
            .expect("encrypt input frame");
        let envelope: AdminEncryptedEnvelope =
            serde_json::from_str(&envelope_json).expect("parse envelope");
        let payload = EncryptedPayload {
            version: envelope.version,
            nonce: envelope.nonce,
            ciphertext: envelope.ciphertext,
            tag: envelope.tag,
            aad: envelope.aad,
        };

        let subkey = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::CallerToClientStdin,
        )
        .expect("derive stdin subkey");
        let expected_aad =
            build_call_frame_aad_v3(call_id, seq, FrameDirection::CallerToClient, "stdin");
        let frame: CallerInputFramePayload =
            decrypt_call_payload_v3(&payload, &subkey, &expected_aad).expect("decrypt payload");
        assert_eq!(
            frame.data_b64,
            base64::engine::general_purpose::STANDARD.encode(plaintext)
        );
    }

    #[test]
    fn decrypt_frame_chunk_rejects_outer_seq_tamper_and_plaintext_downgrade() {
        let transport = test_transport_v3("call-nonce-frame-000001");
        let call_id = "call-frame-counter";
        let mut envelope = encrypt_test_stdout_envelope(&transport, call_id, 1, "hello");
        // Positive check.
        assert_eq!(
            decrypt_frame_chunk(&transport, call_id, &envelope).expect("valid frame"),
            (1, "hello".to_string())
        );
        // F-08: tampering outer seq MUST fail counter nonce / AAD check.
        envelope["seq"] = json!(2u64);
        let err = decrypt_frame_chunk(&transport, call_id, &envelope)
            .expect_err("outer seq tamper must be rejected");
        assert!(err.to_string().contains("counter nonce"));

        // F-04: empty nonce/tag plaintext backdoor MUST be rejected fail-closed.
        let plaintext_attempt = json!({
            "version": E2EE_PROTOCOL_VERSION,
            "call_id": call_id,
            "seq": 1u64,
            "direction": "client_to_caller",
            "nonce": "",
            "ciphertext": "forged-plaintext",
            "tag": "",
        });
        assert!(decrypt_frame_chunk(&transport, call_id, &plaintext_attempt).is_err());
    }

    #[test]
    fn decrypt_exit_payload_v3_roundtrip_and_rejects_tampered_aad() {
        let transport = test_transport_v3("call-nonce-exit-000001");
        let call_id = "call-exit";
        let exit = EncryptedExitPayload {
            exit_code: 7,
            duration_ms: Some(42),
            stderr: Some("boom".to_string()),
            total_frames: Some(0),
            stdout_sha256: Some(sha256_hex(b"")),
            stderr_sha256: Some(sha256_hex(b"boom")),
            stdout_digest: None,
            stderr_digest: None,
        };
        let payload = encrypt_test_exit_payload(&transport, call_id, &exit);

        let decrypted =
            decrypt_exit_payload(&transport, call_id, &payload).expect("decrypt exit payload");
        assert_eq!(decrypted.exit_code, 7);
        assert_eq!(decrypted.duration_ms, Some(42));
        assert_eq!(decrypted.stderr.as_deref(), Some("boom"));
        assert_eq!(decrypted.total_frames, Some(0));

        // Wrong call_id MUST fail AAD verification.
        assert!(decrypt_exit_payload(&transport, "other-call-id", &payload).is_err());
    }

    #[test]
    fn decrypt_exit_payload_rejects_wrong_counter_nonce_seq() {
        let transport = test_transport_v3("call-nonce-exit-000002");
        let call_id = "call-exit-counter";
        let subkey = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit subkey");
        let wrong_aad = build_call_frame_aad_v3(call_id, 1, FrameDirection::ClientToCaller, "exit");
        let payload = encrypt_call_payload_v3(
            &EncryptedExitPayload {
                exit_code: 0,
                duration_ms: Some(1),
                stderr: None,
                total_frames: Some(0),
                stdout_sha256: Some(sha256_hex(b"")),
                stderr_sha256: None,
                stdout_digest: None,
                stderr_digest: None,
            },
            &subkey,
            &wrong_aad,
        )
        .expect("encrypt exit with seq 1");

        let err = decrypt_exit_payload(&transport, call_id, &payload)
            .expect_err("exit must reserve seq 0 counter nonce");
        assert!(err.to_string().contains("counter nonce"));
    }

    // --- Hostname / username / os version helpers ---

    #[test]
    fn get_hostname_returns_non_empty_string() {
        let hostname = get_hostname();
        assert!(!hostname.is_empty());
    }

    #[test]
    fn get_username_returns_non_empty_string() {
        let username = get_username();
        assert!(!username.is_empty());
    }

    #[test]
    fn get_os_version_smoke_test() {
        let version = get_os_version();
        if let Some(v) = version {
            assert!(!v.is_empty());
        }
    }

    // --- HTTP helpers using wiremock ---

    fn test_caller_identity() -> CallerPopIdentity {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate pkcs8");
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("key pair");
        CallerPopIdentity {
            caller_fingerprint: "caller-test".to_string(),
            key_pair,
        }
    }

    fn test_x25519_pub_b64() -> String {
        let rng = SystemRandom::new();
        let private_key =
            agreement::EphemeralPrivateKey::generate(&X25519, &rng).expect("x25519 private");
        base64::engine::general_purpose::STANDARD.encode(
            private_key
                .compute_public_key()
                .expect("x25519 public")
                .as_ref(),
        )
    }

    #[tokio::test]
    async fn shared_controller_disconnect_preserves_pairings_added_after_request() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        let relay = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/revoke"))
            .respond_with(ResponseTemplate::new(204))
            .expect(3)
            .mount(&relay)
            .await;
        let caller = CallerRelayClient::new(&relay.uri());
        init_test_data_dir();
        let identity = test_caller_identity();
        let first = sample_authorized_connection("one", &relay.uri());
        let second = sample_authorized_connection("two", &relay.uri());
        for (all, grant) in [(false, Some("grant-one")), (true, None), (false, None)] {
            let snapshot = std::slice::from_ref(&first);
            save_connections(&[first.clone(), second.clone()]).unwrap();
            handle_disconnect(&caller, snapshot, &identity, None, all, grant)
                .await
                .unwrap();
            assert_eq!(load_connections().unwrap(), std::slice::from_ref(&second));
        }
    }

    #[tokio::test]
    async fn caller_delete_grant_treats_2xx_as_deleted() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/revoke"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        init_test_data_dir();
        let conn = sample_authorized_connection("client-1", &mock_server.uri());
        let identity = test_caller_identity();
        let outcome = client
            .delete_grant(&conn, &identity)
            .await
            .expect("delete should succeed");
        assert_eq!(outcome, DeleteGrantOutcome::Deleted);
    }

    #[tokio::test]
    async fn caller_delete_grant_treats_404_grant_not_found_as_already_missing() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/revoke"))
            .respond_with(ResponseTemplate::new(404).set_body_raw(
                "{\"code\":404,\"message\":\"grant_not_found\"}",
                "application/json",
            ))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        init_test_data_dir();
        let conn = sample_authorized_connection("client-1", &mock_server.uri());
        let identity = test_caller_identity();
        let outcome = client
            .delete_grant(&conn, &identity)
            .await
            .expect("delete should succeed");
        assert_eq!(outcome, DeleteGrantOutcome::AlreadyMissing);
    }

    #[tokio::test]
    async fn find_reusable_grant_returns_none_for_null_data() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/lookup"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": null,
                "data": null
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let identity = test_caller_identity();
        let grant = client
            .find_reusable_grant("client-1", &identity, None)
            .await
            .expect("request should succeed");
        assert!(grant.is_none());
    }

    #[tokio::test]
    async fn find_reusable_grant_returns_some_for_valid_grant() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        init_test_data_dir();
        let mock_server = MockServer::start().await;
        let client_ephemeral_pub = test_x25519_pub_b64();
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/lookup"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": null,
                "data": {
                    "grant_session_token": "session-token",
                    "expires_at": "2099-01-01T00:00:00Z",
                    "grant_summary": {
                        "scope": "remote_shell_exec",
                        "mode": "permanent",
                        "file_access": "read_write",
                        "client_ephemeral_pub": client_ephemeral_pub
                    }
                }
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let identity = test_caller_identity();
        let grant = client
            .find_reusable_grant("client-1", &identity, None)
            .await
            .expect("request should succeed")
            .expect("grant should be present");
        assert_eq!(grant.grant_session_token.as_deref(), Some("session-token"));
        assert_eq!(grant.status, "active");
        assert!(grant.shared_secret_encrypted.is_some());
    }

    #[tokio::test]
    async fn find_reusable_grant_reuses_saved_transport_for_session_refresh() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        init_test_data_dir();
        let mock_server = MockServer::start().await;
        let saved_conn = sample_authorized_connection("client-1", &mock_server.uri());
        let saved_caller_ephemeral_pub = saved_conn.caller_ephemeral_pub.clone().unwrap();
        let saved_client_ephemeral_pub = saved_conn.client_ephemeral_pub.clone().unwrap();
        let saved_secret = saved_conn.shared_secret_encrypted.clone().unwrap();

        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/lookup"))
            .and(body_partial_json(serde_json::json!({
                "caller_ephemeral_pub": saved_caller_ephemeral_pub
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": null,
                "data": {
                    "grant_session_token": "session-refreshed",
                    "expires_at": "2099-01-01T00:00:00Z",
                    "grant_summary": {
                        "scope": "remote_shell_exec",
                        "mode": "permanent",
                        "file_access": "read_write",
                        "client_ephemeral_pub": saved_client_ephemeral_pub
                    }
                }
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let identity = test_caller_identity();
        let grant = client
            .find_reusable_grant("client-1", &identity, Some(&saved_conn))
            .await
            .expect("request should succeed")
            .expect("grant should be present");

        assert_eq!(
            grant.grant_session_token.as_deref(),
            Some("session-refreshed")
        );
        assert_eq!(grant.grant_id, saved_conn.grant_id);
        assert_eq!(
            grant.caller_ephemeral_pub.as_deref(),
            saved_conn.caller_ephemeral_pub.as_deref()
        );
        assert_eq!(
            grant.client_ephemeral_pub.as_deref(),
            saved_conn.client_ephemeral_pub.as_deref()
        );
        assert_eq!(
            grant.shared_secret_encrypted.as_deref(),
            Some(saved_secret.as_str())
        );
    }

    #[tokio::test]
    async fn start_pairing_nonzero_code_maps_to_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/pairings/start"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 123,
                "message": "bad things",
                "data": null
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let req = StartPairingRequest {
            pair_code: "CODE".to_string(),
            caller_info: CallerInfo {
                fingerprint: "fp-1".to_string(),
                caller_pubkey: None,
                display_name: None,
                user_agent: None,
                platform: None,
                hostname: None,
                username: None,
                label: None,
                os_version: None,
                arch: None,
                caller_ephemeral_sig: None,
                ssh_auth_proof: None,
            },
            caller_pubkey: "pubkey".to_string(),
            caller_ephemeral_pub: "epk".to_string(),
            caller_ephemeral_sig: None,
        };

        let err = client.start_pairing(&req).await.expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains("start_pairing error code 123"));
    }

    #[tokio::test]
    async fn subscribe_call_events_rejects_plaintext_frame_and_exit_fail_closed() {
        let mock_server = MockServer::start().await;
        let call_id = "call-1";
        let exit_json = json!({
            "exit_code": 0,
            "duration_ms": 42u64,
        });

        // F-04: Plaintext frame with empty nonce/tag MUST be rejected fail-closed.
        let envelope = json!({
            "version": E2EE_PROTOCOL_VERSION,
            "call_id": call_id,
            "seq": 1u64,
            "direction": "client_to_caller",
            "nonce": "",
            "ciphertext": "hello-chunk",
            "tag": "",
        });
        let frame_data = json!({
            "envelope_json": envelope.to_string(),
        })
        .to_string();

        let sse_body = format!(
            "event: frame\n\
             data: {}\n\
             \n\
             event: exit\n\
             data: {}\n\
             \n",
            frame_data, exit_json,
        );

        Mock::given(method("GET"))
            .and(path(format!("/v4/remote-invoke/calls/{call_id}/events")))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse_body, "text/event-stream"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let transport = test_transport_v3("call-nonce-plain-000001");

        let err = client
            .subscribe_call_events(
                call_id,
                "relay-token",
                &transport,
                &RemoteRenderMode::Capture,
                5,
            )
            .await
            .expect_err("plaintext frame/exit MUST fail closed");
        assert!(err.to_string().contains("refusing plaintext"));
    }

    #[tokio::test]
    async fn subscribe_call_events_authenticates_ordered_frames_and_sha256_exit() {
        let mock_server = MockServer::start().await;
        let call_id = "call-enc-ok";
        let transport = test_transport_v3("call-nonce-enc-ok-000001");

        // Deliberately deliver seq 2 before seq 1 to verify ordered reassembly + SHA-256.
        let env1 = encrypt_test_stdout_envelope(&transport, call_id, 1, "hello ");
        let env2 = encrypt_test_stdout_envelope(&transport, call_id, 2, "world");
        let exit_enc = encrypt_test_exit_payload(
            &transport,
            call_id,
            &EncryptedExitPayload {
                exit_code: 7,
                duration_ms: Some(42),
                stderr: Some("boom".to_string()),
                total_frames: Some(2),
                stdout_sha256: Some(sha256_hex(b"hello world")),
                stderr_sha256: Some(sha256_hex(b"boom")),
                stdout_digest: None,
                stderr_digest: None,
            },
        );
        let sse_body = format!(
            "event: frame\ndata: {}\n\nevent: frame\ndata: {}\n\nevent: exit\ndata: {}\n\n",
            json!({ "envelope_json": env2.to_string() }),
            json!({ "envelope_json": env1.to_string() }),
            json!({ "exit_code": 7, "exit_encrypted": exit_enc }),
        );

        Mock::given(method("GET"))
            .and(path(format!("/v4/remote-invoke/calls/{call_id}/events")))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse_body, "text/event-stream"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let result = client
            .subscribe_call_events(
                call_id,
                "relay-token",
                &transport,
                &RemoteRenderMode::Capture,
                5,
            )
            .await
            .expect("authenticated encrypted call must succeed");

        assert_eq!(result.exit_code, 7);
        assert_eq!(result.duration_ms, Some(42));
        assert_eq!(result.stderr.as_deref(), Some("boom"));
        assert_eq!(result.stdout.as_deref(), Some("hello world"));
        assert!(!result.cancelled);
    }

    #[tokio::test]
    async fn subscribe_call_events_rejects_truncated_stream_and_sha256_mismatch() {
        let mock_server = MockServer::start().await;
        let call_id = "call-truncated";
        let transport = test_transport_v3("call-nonce-trunc-000001");

        // Only send frame 1, while exit claims total_frames = 2 -> MUST fail closed.
        let env1 = encrypt_test_stdout_envelope(&transport, call_id, 1, "only-part-1");
        let exit_enc = encrypt_test_exit_payload(
            &transport,
            call_id,
            &EncryptedExitPayload {
                exit_code: 0,
                duration_ms: Some(10),
                stderr: None,
                total_frames: Some(2),
                stdout_sha256: Some(sha256_hex(b"only-part-1part-2")),
                stderr_sha256: None,
                stdout_digest: None,
                stderr_digest: None,
            },
        );
        let sse_body = format!(
            "event: frame\ndata: {}\n\nevent: exit\ndata: {}\n\n",
            json!({ "envelope_json": env1.to_string() }),
            json!({ "exit_code": 0, "exit_encrypted": exit_enc }),
        );

        Mock::given(method("GET"))
            .and(path(format!("/v4/remote-invoke/calls/{call_id}/events")))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse_body, "text/event-stream"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let err = client
            .subscribe_call_events(
                call_id,
                "relay-token",
                &transport,
                &RemoteRenderMode::Capture,
                5,
            )
            .await
            .expect_err("truncated stream must be rejected");
        assert!(err.to_string().contains("closed early") || err.to_string().contains("truncated"));
    }

    #[tokio::test]
    async fn subscribe_call_events_status_cancelled_sets_cancelled_result() {
        let mock_server = MockServer::start().await;
        let call_id = "call-cancel";
        let status_payload = json!({
            "call_id": call_id,
            "status": "cancelled",
        })
        .to_string();

        let sse_body = format!(
            "event: status\n\
             data: {}\n\
             \n",
            status_payload,
        );

        Mock::given(method("GET"))
            .and(path(format!("/v4/remote-invoke/calls/{call_id}/events")))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse_body, "text/event-stream"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let transport = test_transport_v3("call-nonce-cancel-000001");

        let result = client
            .subscribe_call_events(
                call_id,
                "relay-token",
                &transport,
                &RemoteRenderMode::TrafficList {
                    format: OutputFormat::Compact,
                    no_color: true,
                },
                5,
            )
            .await
            .expect("subscribe should succeed");

        assert_eq!(result.exit_code, 130);
        assert!(result.cancelled);
        assert_eq!(
            result.stderr.as_deref(),
            Some("remote call cancelled by caller")
        );
    }
    #[test]
    fn phase1_stream_mode_resolution_and_encrypted_envelope_negotiation() {
        let non_streaming = BuiltRemoteCommand {
            kind: CommandKind::ComputerUse,
            label: "computer.status".to_string(),
            command: Some("status".to_string()),
            args_json: Some("{}".to_string()),
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Capture,
            streaming_prefs: None,
        };
        assert_eq!(
            resolve_command_stream_mode(&non_streaming, false),
            FrameDeliveryMode::FrameOnly
        );
        assert_eq!(
            resolve_command_stream_mode(&non_streaming, true),
            FrameDeliveryMode::StreamOnly
        );

        let streaming = BuiltRemoteCommand {
            streaming_prefs: Some(StreamingPrefs {
                stream: true,
                ..Default::default()
            }),
            ..non_streaming.clone()
        };
        assert_eq!(
            resolve_command_stream_mode(&streaming, false),
            FrameDeliveryMode::StreamOnly
        );

        let transport = test_transport_v3("nonce-phase1-frame-only");
        let enc_frame_only =
            encrypt_remote_command("nonce-phase1-frame-only", &non_streaming, "g1", &transport)
                .expect("encrypt frame_only");
        let dec_frame_only = admin_types::decrypt_open_call_command_v3(
            &enc_frame_only,
            &transport.shared_secret,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.client_instance_id,
            admin_types::CommandKind::ComputerUse,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            now_millis(),
        )
        .expect("decrypt frame_only");
        assert_eq!(
            dec_frame_only.command.stream_mode,
            Some(FrameDeliveryMode::FrameOnly)
        );

        let enc_stream_only = encrypt_remote_command_with_stream_mode(
            "nonce-phase1-stream-only",
            &non_streaming,
            "g1",
            &transport,
            FrameDeliveryMode::StreamOnly,
        )
        .expect("encrypt stream_only");
        let dec_stream_only = admin_types::decrypt_open_call_command_v3(
            &enc_stream_only,
            &transport.shared_secret,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.client_instance_id,
            admin_types::CommandKind::ComputerUse,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            now_millis(),
        )
        .expect("decrypt stream_only");
        assert_eq!(
            dec_stream_only.command.stream_mode,
            Some(FrameDeliveryMode::StreamOnly)
        );
    }

    #[test]
    fn phase1_persist_connection_if_changed_skips_redundant_writes() {
        with_connections_lock(|| {
            init_test_data_dir();
            let path = connections_path();
            let _ = std::fs::remove_file(&path);

            let conn = sample_local_connection("client-persist-1", "https://relay.example.com");
            let mut connections = vec![conn.clone()];
            // Missing connection returns Ok(false) and does not create file.
            let mut other = conn.clone();
            other.client_instance_id = "other".to_string();
            assert!(!persist_connection_if_changed(&mut connections, &other).unwrap());
            assert!(!path.exists());

            // Identical connection skips write completely.
            assert!(!persist_connection_if_changed(&mut connections, &conn).unwrap());
            assert!(!path.exists());

            // Mutated connection writes once, and repeating with same state skips write.
            let mut updated = conn.clone();
            updated.grant_session_token = Some("tok-updated".to_string());
            assert!(persist_connection_if_changed(&mut connections, &updated).unwrap());
            assert!(path.exists());
            assert!(!persist_connection_if_changed(&mut connections, &updated).unwrap());
        });
    }

    #[test]
    fn phase1_build_caller_info_populates_label_and_os_metadata() {
        with_connections_lock(|| {
            init_test_data_dir();
            let identity = load_or_create_caller_identity().expect("caller identity");
            let info_default = build_caller_info(&identity, None);
            assert_eq!(info_default.platform.as_deref(), Some(std::env::consts::OS));
            assert_eq!(info_default.arch.as_deref(), Some(std::env::consts::ARCH));
            assert!(info_default.caller_pubkey.is_some());
            assert_eq!(info_default.display_name, info_default.hostname);

            let info_labeled = build_caller_info(&identity, Some("dev-laptop".to_string()));
            assert_eq!(info_labeled.display_name.as_deref(), Some("dev-laptop"));
            assert_eq!(info_labeled.label.as_deref(), Some("dev-laptop"));
        });
    }

    #[test]
    fn phase1_cached_caller_relay_client_reuses_http_state_and_upgrades_once() {
        let client_a = cached_caller_relay_client("https://relay-cache-a.example.com/", false)
            .expect("client a");
        let client_a_again = cached_caller_relay_client("https://relay-cache-a.example.com", false)
            .expect("client a again");
        let client_b = cached_caller_relay_client("https://relay-cache-b.example.com", false)
            .expect("client b");
        assert!(Arc::ptr_eq(&client_a.http, &client_a_again.http));
        assert!(!Arc::ptr_eq(&client_a.http, &client_b.http));

        // Force native_generation = None to exercise upgrade_to_native_certs idempotency.
        client_a.http.write().native_generation = None;
        assert!(client_a.upgrade_to_native_certs());
        assert!(client_a_again.http.read().native_generation.is_some());
        assert!(!client_a.upgrade_to_native_certs());
        // Simulate a different native trust snapshot, then an expired one.
        client_a.http.write().native_generation = Some(u64::MAX);
        let refreshed = cached_caller_relay_client(&client_a.base_url, false).unwrap();
        assert!(!Arc::ptr_eq(&client_a.http, &refreshed.http));
        refreshed.upgrade_to_native_certs();
        bifrost_core::invalidate_native_certificate_cache();
        let renewed = cached_caller_relay_client(&client_a.base_url, false).unwrap();
        assert!(!Arc::ptr_eq(&refreshed.http, &renewed.http));
    }

    #[tokio::test]
    async fn phase1_subscribe_call_events_reorders_out_of_order_one_mib_chunks_and_verifies_sha256()
    {
        let call_id = "call-ooo-1mib";
        let transport = test_transport_v3("nonce-ooo-1mib-0001");
        let chunk1 = "A".repeat(1024 * 1024);
        let chunk2 = "B".repeat(1024 * 1024);
        let chunk3 = "C".repeat(256 * 1024);
        let mut full = String::with_capacity(chunk1.len() + chunk2.len() + chunk3.len());
        full.push_str(&chunk1);
        full.push_str(&chunk2);
        full.push_str(&chunk3);
        let expected_sha = sha256_hex(full.as_bytes());

        let make_frame_sse = |seq: u64, text: &str| {
            let env = encrypt_test_stdout_envelope(&transport, call_id, seq, text);
            let env_json = serde_json::to_string(&env).unwrap();
            format!(
                "event: frame\ndata: {}\n\n",
                serde_json::json!({ "envelope_json": env_json })
            )
        };

        let exit_key = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit key");
        let exit_aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        let enc_exit = encrypt_call_payload_v3(
            &EncryptedExitPayload {
                exit_code: 0,
                duration_ms: Some(12),
                stderr: None,
                total_frames: Some(3),
                stdout_sha256: Some(expected_sha),
                stderr_sha256: None,
                stdout_digest: None,
                stderr_digest: None,
            },
            &exit_key,
            &exit_aad,
        )
        .expect("enc exit");

        // Deliver chunks intentionally out of order: seq=3, seq=1, exit, seq=2.
        let sse_body = format!(
            "{}{}event: exit\ndata: {}\n\n{}",
            make_frame_sse(3, &chunk3),
            make_frame_sse(1, &chunk1),
            serde_json::json!({ "exit_encrypted": enc_exit }),
            make_frame_sse(2, &chunk2),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 4096];
            let _ = socket.read(&mut req_buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse_body.len(),
                sse_body
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let caller = CallerRelayClient::new(&format!("http://{addr}"));
        let result = caller
            .subscribe_call_events(call_id, "tok", &transport, &RemoteRenderMode::Capture, 5)
            .await
            .expect("out-of-order 1 MiB frames must reassemble cleanly");
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.as_deref(), Some(full.as_str()));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn phase1_caller_relay_client_unknown_ca_tls_triggers_native_cert_fallback_once() {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        bifrost_tls::init_crypto_provider();
        #[derive(Debug)]
        struct StaticCertResolver(Arc<bifrost_tls::CertifiedKey>);
        impl bifrost_tls::rustls::server::ResolvesServerCert for StaticCertResolver {
            fn resolve(
                &self,
                _client_hello: bifrost_tls::rustls::server::ClientHello<'_>,
            ) -> Option<Arc<bifrost_tls::CertifiedKey>> {
                Some(Arc::clone(&self.0))
            }
        }
        let ca = Arc::new(bifrost_tls::generate_root_ca().expect("generate test CA"));
        let generator = bifrost_tls::DynamicCertGenerator::new(ca);
        let certified = Arc::new(
            generator
                .generate_for_domain("127.0.0.1")
                .expect("generate server cert"),
        );
        let server_cfg = Arc::new(
            bifrost_tls::server_config_builder()
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(StaticCertResolver(certified))),
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind tls listener");
        let port = listener.local_addr().unwrap().port();
        let accept_count = Arc::new(AtomicUsize::new(0));
        let accept_count_srv = Arc::clone(&accept_count);
        let srv_cfg = Arc::clone(&server_cfg);
        let server_thread = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut tcp, _)) = listener.accept() else {
                    break;
                };
                accept_count_srv.fetch_add(1, Ordering::SeqCst);
                let _ = tcp.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = tcp.set_write_timeout(Some(Duration::from_secs(2)));
                let mut conn =
                    bifrost_tls::rustls::ServerConnection::new(Arc::clone(&srv_cfg)).unwrap();
                let mut tls = bifrost_tls::rustls::Stream::new(&mut conn, &mut tcp);
                let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });

        let url = format!("https://127.0.0.1:{port}/health");
        let caller = CallerRelayClient::try_new(&format!("https://127.0.0.1:{port}"), false)
            .expect("caller");
        // Ensure lazy initial state so fallback path executes deterministically.
        caller.http.write().native_generation = None;

        // First call fails with UnknownIssuer, upgrades to native certs, and retries once (2 accepts).
        let first_err = caller
            .send_with_tls_fallback(|http| caller.post_with_client(http, &url))
            .await
            .expect_err("untrusted self-signed cert should still fail after native fallback");
        assert!(is_unknown_ca_tls_error(&first_err));
        assert!(caller.http.read().native_generation.is_some());
        assert_eq!(accept_count.load(Ordering::SeqCst), 2);

        // Second call sees a native generation and does NOT retry (3rd accept total).
        let _second_err = caller
            .send_with_tls_fallback(|http| caller.post_with_client(http, &url))
            .await
            .expect_err("untrusted self-signed cert fails without second retry");
        assert_eq!(accept_count.load(Ordering::SeqCst), 3);

        let _ = server_thread.join();
    }
}

#[cfg(test)]
mod coverage_boost_v2 {
    use super::*;
    use crate::cli::RemoteSearchArgs;
    use crate::commands::search::SearchResultItem;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn base_search_args() -> RemoteSearchArgs {
        RemoteSearchArgs {
            keyword: Some("needle".to_string()),
            limit: 50,
            format: "table".to_string(),
            no_color: false,
            url: false,
            headers: false,
            body: false,
            req_header: false,
            res_header: false,
            req_body: false,
            res_body: false,
            status: None,
            method: None,
            host: None,
            path: None,
            listener_port: None,
            protocol: None,
            content_type: None,
            domain: None,
            max_scan: Some(100),
            max_results: Some(25),
            req_json: Vec::new(),
            res_json: Vec::new(),
            req_header_eq: Vec::new(),
            res_header_eq: Vec::new(),
            since: None,
            until: None,
            latest: None,
        }
    }

    fn sample_search_result_item() -> SearchResultItem {
        serde_json::from_value(json!({
            "record": {
                "id": "REQ-1",
                "seq": 1u64,
                "ts": 123u64,
                "m": "GET",
                "h": "example.com",
                "p": "/v1",
                "s": 200u16,
                "ct": null,
                "req_ct": null,
                "req_sz": 10usize,
                "res_sz": 20usize,
                "dur": 30u64,
                "proto": "HTTP/1.1",
                "cip": "127.0.0.1",
                "capp": "curl",
                "flags": 0u32,
                "fc": 0usize,
                "st": "ok",
                "et": null,
            },
            "matches": [{
                "field": "host",
                "preview": "example.com",
                "offset": 0usize,
            }],
        }))
        .expect("search result item")
    }

    #[test]
    fn command_search_args_all_scope_when_no_location_flags() {
        let args = base_search_args();
        let search = command_search_args(&args);
        assert_eq!(search.keyword, "needle");
        assert!(search.scope.all);
        assert!(!search.scope.url);
        assert!(!search.scope.request_body);
        assert!(!search.scope.response_body);
        assert!(!search.scope.request_headers);
        assert!(!search.scope.response_headers);
    }

    #[test]
    fn command_search_args_preserves_root_paths_and_result_limit() {
        let mut args = base_search_args();
        args.req_json = vec!["$[0].id=42".to_string()];
        args.res_json = vec!["$=null".to_string()];
        args.limit = 3;
        args.max_results = None;
        let search = command_search_args(&args);
        assert_eq!(search.max_results, Some(3));
        assert_eq!(search.filters.conditions[0].field, "req.body.$[0].id");
        assert_eq!(search.filters.conditions[1].field, "res.body.$");
        args.max_results = Some(2);
        assert_eq!(command_search_args(&args).max_results, Some(2));
    }

    #[test]
    fn command_search_args_url_scope_disables_all() {
        let mut args = base_search_args();
        args.url = true;
        let search = command_search_args(&args);
        assert!(!search.scope.all);
        assert!(search.scope.url);
    }

    #[test]
    fn command_search_args_builds_filters_for_all_supported_fields() {
        let mut args = base_search_args();
        args.status = Some("4xx".to_string());
        args.protocol = Some("HTTPS".to_string());
        args.content_type = Some("json".to_string());
        args.domain = Some("example.com".to_string());
        args.method = Some("POST".to_string());
        args.host = Some("api.example.com".to_string());
        args.path = Some("/v1".to_string());
        args.listener_port = Some(18080);

        let search = command_search_args(&args);
        assert_eq!(search.filters.status_ranges, vec!["4xx"]);
        assert_eq!(search.filters.protocols, vec!["https"]);
        assert_eq!(search.filters.content_types, vec!["json"]);
        assert_eq!(search.filters.domains, vec!["example.com"]);
        assert!(search
            .filters
            .conditions
            .iter()
            .any(|c| c.field == "method" && c.operator == "equals" && c.value == "POST"));
        assert!(search.filters.conditions.iter().any(|c| c.field == "host"
            && c.operator == "contains"
            && c.value == "api.example.com"));
        assert!(search
            .filters
            .conditions
            .iter()
            .any(|c| c.field == "path" && c.operator == "contains" && c.value == "/v1"));
        assert!(search
            .filters
            .conditions
            .iter()
            .any(|c| c.field == "listener_port" && c.operator == "equals" && c.value == "18080"));
    }

    #[test]
    fn render_search_size_formats_bytes_kb_and_mb() {
        assert_eq!(render_search_size(512), "512B");
        assert_eq!(render_search_size(2048), "2.0KB");
        assert_eq!(render_search_size(3 * 1024 * 1024), "3.0MB");
    }

    #[test]
    fn render_search_duration_formats_zero_and_seconds() {
        assert_eq!(render_search_duration(0), "...");
        assert_eq!(render_search_duration(250), "250ms");
        assert_eq!(render_search_duration(1500), "1.50s");
    }

    #[test]
    fn render_search_number_formats_thousands_and_millions() {
        assert_eq!(render_search_number(999), "999");
        assert_eq!(render_search_number(2_000), "2.0K");
        assert_eq!(render_search_number(2_000_000), "2.0M");
    }

    #[test]
    fn print_remote_search_table_row_runs_without_color() {
        let item = sample_search_result_item();
        print_remote_search_table_row(&item, "example", false);
    }

    #[test]
    fn print_remote_search_table_row_runs_with_color() {
        let item = sample_search_result_item();
        print_remote_search_table_row(&item, "example", true);
    }

    #[test]
    fn print_remote_search_summary_plain_with_matches_and_more_flag() {
        print_remote_search_summary("needle", Some(200), Some(10), 500, 5, true, false);
    }

    #[test]
    fn print_remote_search_summary_color_without_matches() {
        print_remote_search_summary("needle", Some(50), Some(5), 100, 0, false, true);
    }

    #[test]
    fn should_stream_remote_render_only_for_raw_mode() {
        assert!(should_stream_remote_render(&RemoteRenderMode::Raw));
        let render = RemoteRenderMode::TrafficGet {
            format: OutputFormat::JsonPretty,
            no_color: false,
        };
        assert!(!should_stream_remote_render(&render));
    }

    #[test]
    fn remote_search_renderer_handles_error_in_json_mode() {
        let render_mode = RemoteRenderMode::Search {
            format: OutputFormat::JsonPretty,
            no_color: true,
            keyword: String::new(),
            max_scan: None,
            max_results: None,
        };
        let mut renderer = RemoteSearchRenderer::from_render_mode(&render_mode)
            .expect("renderer should construct");
        renderer
            .render_event(RemoteSearchEvent::Error(RemoteSearchErrorPayload {
                message: "boom".to_string(),
            }))
            .expect("error event should be handled");
    }

    #[test]
    fn remote_search_renderer_handles_error_in_table_mode() {
        let render_mode = RemoteRenderMode::Search {
            format: OutputFormat::Table,
            no_color: true,
            keyword: "k".to_string(),
            max_scan: Some(10),
            max_results: Some(5),
        };
        let mut renderer = RemoteSearchRenderer::from_render_mode(&render_mode)
            .expect("renderer should construct");
        renderer
            .render_event(RemoteSearchEvent::Error(RemoteSearchErrorPayload {
                message: "boom".to_string(),
            }))
            .expect("error event should be handled");
    }

    #[tokio::test]
    async fn watch_pairing_returns_approved_result() {
        let mock_server = MockServer::start().await;
        let body = "event: approved\n\
                    data: {\"type\":\"approved\",\"claim_token\":\"claim-1\",\"claim_expires_at\":\"2099-01-01T00:00:00Z\",\"grant_summary\":{\"scope\":\"remote_shell_exec\",\"mode\":\"permanent\",\"file_access\":\"read_write\"}}\n\n";
        Mock::given(method("GET"))
            .and(path("/v5/remote-invoke/pairings/p1/watch"))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer watch-token",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let result = client
            .watch_pairing("p1", "watch-token")
            .await
            .expect("watch_pairing");
        // F-06: watch_token must NEVER appear in the URL query string.
        let received = mock_server
            .received_requests()
            .await
            .expect("received requests");
        assert_eq!(received.len(), 1);
        assert!(received[0].url.query().is_none());
        assert_eq!(result.status, "approved");
        assert_eq!(result.claim_token.as_deref(), Some("claim-1"));
        assert_eq!(
            result
                .grant_summary
                .as_ref()
                .and_then(|s| s.mode.as_deref()),
            Some("permanent")
        );
    }

    #[test]
    fn pairing_watch_timeout_matches_10_minute_pair_code_ttl() {
        assert_eq!(PAIRING_WATCH_TIMEOUT_SECS, 600);
        assert_eq!(
            PAIRING_WATCH_TIMEOUT_SECS,
            bifrost_admin::RemoteInvokeConfig::default().pair_code_ttl_secs
        );
    }

    #[tokio::test]
    async fn watch_pairing_non_success_status_maps_to_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v5/remote-invoke/pairings/p1/watch"))
            .respond_with(ResponseTemplate::new(500).set_body_string("oops"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let err = client
            .watch_pairing("p1", "watch-token")
            .await
            .expect_err("should fail");
        assert!(err.to_string().contains("watch pairing returned"));
    }

    #[tokio::test]
    async fn request_ssh_challenge_parses_success() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v4/remote-invoke/ssh/challenge"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": null,
                "data": {
                    "challenge_id": "cid",
                    "challenge": "ch",
                    "expires_at": 123u64
                }
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let resp = client
            .request_ssh_challenge("BF-0001")
            .await
            .expect("ssh challenge");
        assert_eq!(resp.challenge_id, "cid");
        assert_eq!(resp.challenge, "ch");
        assert_eq!(resp.expires_at, Some(123));
    }

    #[tokio::test]
    async fn request_ssh_challenge_non_zero_code_maps_to_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v4/remote-invoke/ssh/challenge"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 42,
                "message": "bad",
                "data": null
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let err = client
            .request_ssh_challenge("BF-0001")
            .await
            .expect_err("should fail");
        assert!(err.to_string().contains("ssh_challenge error code"));
    }

    #[tokio::test]
    async fn ssh_connect_parses_success() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v4/remote-invoke/ssh/connect"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": null,
                "data": {
                    "connect_id": "cid",
                    "relay_token": "tok",
                    "expires_at": 42u64
                }
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let req = SshConnectRequest {
            device_code: "BF-1".to_string(),
            challenge_id: "ch".to_string(),
            signature: "sig".to_string(),
            timestamp: 1,
            caller_pubkey: None,
            caller_info: None,
            caller_ephemeral_pub: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
        };
        let resp = client.ssh_connect(&req).await.expect("ssh_connect");
        assert_eq!(resp.connect_id, "cid");
        assert_eq!(resp.relay_token, "tok");
        assert_eq!(resp.expires_at, Some(42));
    }

    #[tokio::test]
    async fn ssh_connect_non_zero_code_maps_to_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v4/remote-invoke/ssh/connect"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 7,
                "message": "denied",
                "data": null
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let req = SshConnectRequest {
            device_code: "BF-1".to_string(),
            challenge_id: "ch".to_string(),
            signature: "sig".to_string(),
            timestamp: 1,
            caller_pubkey: None,
            caller_info: None,
            caller_ephemeral_pub: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
        };
        let err = client.ssh_connect(&req).await.expect_err("should fail");
        assert!(err.to_string().contains("ssh_connect error code"));
    }

    #[tokio::test]
    async fn cancel_call_non_success_status_maps_to_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v4/remote-invoke/calls/abc/cancel"))
            .respond_with(
                ResponseTemplate::new(500).set_body_string("{\"code\":1,\"message\":\"bad\"}"),
            )
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let err = client
            .cancel_call("abc", "tok")
            .await
            .expect_err("should fail");
        assert!(err.to_string().contains("cancel_call failed with status"));
    }

    #[tokio::test]
    async fn post_call_input_successful_request() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v4/remote-invoke/calls/abc/input"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": null,
                "data": null
            })))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        client
            .post_call_input("abc", "tok", "{}".to_string())
            .await
            .expect("post_call_input");
    }

    #[tokio::test]
    async fn subscribe_call_events_non_success_status_maps_to_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v4/remote-invoke/calls/call-err/events"))
            .respond_with(ResponseTemplate::new(500).set_body_string("failure"))
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let transport = OpenCallTransportContext {
            client_instance_id: "client-err".to_string(),
            caller_ephemeral_pub: "caller".to_string(),
            client_ephemeral_pub: "client".to_string(),
            shared_secret: Vec::new(),
            caller_long_term_fp: String::new(),
            peer_binding_fp: String::new(),
            caller_call_nonce: "call-err-nonce-0000000001".to_string(),
        };
        let err = client
            .subscribe_call_events("call-err", "tok", &transport, &RemoteRenderMode::Raw, 1)
            .await
            .expect_err("should fail");
        assert!(err.to_string().contains("call events returned"));
    }

    #[tokio::test]
    async fn lookup_relay_url_and_list_paired_remote_devices_cover_all_states() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v5/remote-invoke/grants/lookup"))
            .respond_with(ResponseTemplate::new(404).set_body_string("grant_not_found"))
            .mount(&mock_server)
            .await;

        let make_conn = |id: &str, name: &str, relay_url: &str| LocalConnection {
            client_instance_id: id.to_string(),
            device_name: name.to_string(),
            platform: "macos".to_string(),
            relay_url: relay_url.to_string(),
            grant_id: "g-1".to_string(),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "caller-fp".to_string(),
            connected_at: 1,
            auth_method: None,
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: Some(5),
            caller_ephemeral_pub: Some("caller-pub".to_string()),
            client_ephemeral_pub: Some("client-pub".to_string()),
            shared_secret_encrypted: None,
            grant_session_token: None,
            grant_session_expires_at: None,
            caller_long_term_fp: None,
            peer_binding_fp: None,
            client_long_term_fp: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        };

        let conns = vec![
            make_conn("cid-alpha-1234", "mac-studio", &mock_server.uri()),
            make_conn("cid-beta-5678", "linux-box", "://bad-relay"),
        ];

        assert_eq!(
            lookup_saved_connection_relay_url_in(&conns, Some("mac-studio")).as_deref(),
            Some(mock_server.uri().as_str())
        );
        assert_eq!(lookup_saved_connection_relay_url_in(&conns, None), None);
        assert_eq!(
            lookup_saved_connection_relay_url_in(&conns[..1], None).as_deref(),
            Some(mock_server.uri().as_str())
        );
        assert_eq!(
            lookup_saved_connection_relay_url_in(&conns, Some("missing")),
            None
        );

        // probe_relay = false returns paired_unverified without network traffic.
        let unverified = list_paired_remote_devices_from(conns.clone(), None, false).await;
        assert_eq!(unverified.len(), 2);
        assert_eq!(unverified[0]["status"], "paired_unverified");

        // probe_relay = true without identity falls back to paired_unverified.
        let no_ident = list_paired_remote_devices_from(conns[..1].to_vec(), None, true).await;
        assert_eq!(no_ident[0]["status"], "paired_unverified");

        // probe_relay = true with real identity probes expired (404) & unreachable relay.
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate pkcs8");
        let ident = CallerPopIdentity {
            caller_fingerprint: "caller-fp".to_string(),
            key_pair: Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("keypair"),
        };
        let probed = list_paired_remote_devices_from(conns, Some(ident), true).await;
        assert_eq!(probed[0]["status"], "expired_or_revoked");
        assert_eq!(probed[0]["online"], false);
        assert_eq!(probed[1]["status"], "unreachable");
        assert!(probed[1]["error"].as_str().is_some());
    }
}

#[cfg(test)]
mod coverage_boost_v3 {
    use super::*;
    use serde_json::Value;
    use tempfile::NamedTempFile;

    fn build_file_command(action: RemoteFileCommands) -> BuiltRemoteCommand {
        build_remote_file_command(&action).expect("build file command")
    }

    fn args_json(built: &BuiltRemoteCommand) -> Value {
        let args = built
            .args_json
            .as_deref()
            .expect("file command must have args_json");
        serde_json::from_str(args).expect("args_json must be valid JSON")
    }

    #[test]
    fn file_read_command_populates_all_fields() {
        let cmd = RemoteFileCommands::Read {
            path: "foo.txt".to_string(),
            max_bytes: Some(4096),
            allow_binary: true,
            offset: Some(10),
            limit: Some(5),
            cwd: Some("/tmp".to_string()),
            output: "human".to_string(),
        };

        let built = build_file_command(cmd);
        assert_eq!(built.kind, CommandKind::File);
        assert_eq!(built.command.as_deref(), Some("file.read"));

        let v = args_json(&built);
        assert_eq!(v["path"], "foo.txt");
        assert_eq!(v["max_bytes"].as_u64(), Some(4096));
        assert_eq!(v["allow_binary"].as_bool(), Some(true));
        assert_eq!(v["offset"].as_u64(), Some(10));
        assert_eq!(v["limit"].as_u64(), Some(5));
        assert_eq!(v["cwd"].as_str(), Some("/tmp"));
    }

    #[test]
    fn file_list_respect_gitignore_and_exclude_patterns() {
        let cmd = RemoteFileCommands::List {
            path: None,
            depth: 3,
            max_matches: None,
            cursor: None,
            no_ignore: false,
            exclude_patterns: Vec::new(),
            cwd: Some("/work".to_string()),
            output: "human".to_string(),
        };

        let built = build_file_command(cmd);
        assert_eq!(built.command.as_deref(), Some("file.list"));
        let v = args_json(&built);
        assert_eq!(v["path"], serde_json::Value::Null);
        assert_eq!(v["depth"].as_u64(), Some(3));
        assert_eq!(v["respect_gitignore"].as_bool(), Some(true));
        assert!(v.get("exclude_patterns").unwrap().is_null());

        let cmd2 = RemoteFileCommands::List {
            path: Some(".".to_string()),
            depth: 1,
            max_matches: None,
            cursor: None,
            no_ignore: true,
            exclude_patterns: vec!["*.log".to_string()],
            cwd: None,
            output: "human".to_string(),
        };
        let built2 = build_file_command(cmd2);
        let v2 = args_json(&built2);
        assert_eq!(v2["respect_gitignore"].as_bool(), Some(false));
        let ex = v2["exclude_patterns"].as_array().expect("array");
        assert_eq!(ex.len(), 1);
        assert_eq!(ex[0], "*.log");
    }

    #[test]
    fn file_stat_and_hash_commands_encode_paths() {
        let stat_cmd = RemoteFileCommands::Stat {
            path: "foo.txt".to_string(),
            cwd: Some("/tmp".to_string()),
            output: "human".to_string(),
        };
        let stat_built = build_file_command(stat_cmd);
        assert_eq!(stat_built.command.as_deref(), Some("file.stat"));
        let sv = args_json(&stat_built);
        assert_eq!(sv["path"], "foo.txt");
        assert_eq!(sv["cwd"].as_str(), Some("/tmp"));

        let hash_cmd = RemoteFileCommands::Hash {
            path: "foo.txt".to_string(),
            algo: "sha256".to_string(),
            cwd: None,
            output: "human".to_string(),
        };
        let hash_built = build_file_command(hash_cmd);
        assert_eq!(hash_built.command.as_deref(), Some("file.hash"));
        let hv = args_json(&hash_built);
        assert_eq!(hv["path"], "foo.txt");
        assert_eq!(hv["algo"], "sha256");
    }

    #[test]
    fn file_glob_and_find_include_search_options() {
        let glob_cmd = RemoteFileCommands::Glob {
            pattern: "src/**/*.rs".to_string(),
            max_matches: Some(50),
            cursor: None,
            no_ignore: false,
            exclude_patterns: vec!["target/**".to_string()],
            cwd: Some("/repo".to_string()),
            output: "human".to_string(),
        };
        let glob_built = build_file_command(glob_cmd);
        assert_eq!(glob_built.command.as_deref(), Some("file.glob"));
        let gv = args_json(&glob_built);
        assert_eq!(gv["pattern"], "src/**/*.rs");
        assert_eq!(gv["max_matches"].as_u64(), Some(50));
        assert_eq!(gv["respect_gitignore"].as_bool(), Some(true));

        let find_cmd = RemoteFileCommands::Find {
            pattern: Some("needle".to_string()),
            regex: Vec::new(),
            path: Some(".".to_string()),
            max_matches: Some(5),
            max_scan: Some(1024),
            cursor: None,
            case_insensitive: true,
            fixed_strings: false,
            word: false,
            around: None,
            glob: Some("*.rs".to_string()),
            no_ignore: true,
            exclude_patterns: vec!["target/**".to_string()],
            context_before: Some(2),
            context_after: Some(3),
            cwd: None,
            output: "human".to_string(),
        };
        let find_built = build_file_command(find_cmd);
        assert_eq!(find_built.command.as_deref(), Some("file.search"));
        let fv = args_json(&find_built);
        assert_eq!(fv["pattern"], "needle");
        assert_eq!(fv["path"], ".");
        assert_eq!(fv["max_matches"].as_u64(), Some(5));
        assert_eq!(fv["max_scan_bytes"].as_u64(), Some(1024));
        assert_eq!(fv["case_insensitive"].as_bool(), Some(true));
        assert_eq!(fv["glob"], "*.rs");
        assert_eq!(fv["respect_gitignore"].as_bool(), Some(false));
        assert_eq!(fv["context_before"].as_u64(), Some(2));
        assert_eq!(fv["context_after"].as_u64(), Some(3));
    }

    #[test]
    fn file_mkdir_move_and_delete_map_simple_fields() {
        let mkdir_cmd = RemoteFileCommands::Mkdir {
            path: "dir".to_string(),
            parents: true,
            cwd: Some("/root".to_string()),
            output: "human".to_string(),
        };
        let mkdir_built = build_file_command(mkdir_cmd);
        assert_eq!(mkdir_built.command.as_deref(), Some("file.mkdir"));
        let mv = args_json(&mkdir_built);
        assert_eq!(mv["path"], "dir");
        assert_eq!(mv["parents"].as_bool(), Some(true));

        let move_cmd = RemoteFileCommands::Move {
            from: "a.txt".to_string(),
            to: "b.txt".to_string(),
            base_sha256: None,
            allow_overwrite: None,
            cwd: None,
            output: "human".to_string(),
        };
        let move_built = build_file_command(move_cmd);
        assert_eq!(move_built.command.as_deref(), Some("file.move"));
        let mv2 = args_json(&move_built);
        assert_eq!(mv2["path"], "a.txt");
        assert_eq!(mv2["to_path"], "b.txt");

        let delete_cmd = RemoteFileCommands::Delete {
            path: "tmp.txt".to_string(),
            recursive: true,
            cwd: Some("/tmp".to_string()),
            output: "human".to_string(),
        };
        let delete_built = build_file_command(delete_cmd);
        assert_eq!(delete_built.command.as_deref(), Some("file.delete"));
        let dv = args_json(&delete_built);
        assert_eq!(dv["path"], "tmp.txt");
        assert_eq!(dv["recursive"].as_bool(), Some(true));
    }

    #[test]
    fn file_write_prefers_cli_b64_over_file() {
        let cmd = RemoteFileCommands::Write {
            path: Some("out.txt".to_string()),
            path_flag: None,
            content: None,
            content_file: Some("ignored".to_string()),
            content_b64: Some("Zm9vYmFy".to_string()),
            base_sha256: Some("abc".to_string()),
            allow_overwrite: Some(true),
            create_parents: false,
            cwd: None,
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        assert_eq!(built.command.as_deref(), Some("file.write"));
        let v = args_json(&built);
        assert_eq!(v["path"], "out.txt");
        assert_eq!(v["content_b64"], "Zm9vYmFy");
        assert_eq!(v["base_sha256"], "abc");
        assert_eq!(v["allow_overwrite"].as_bool(), Some(true));
        assert_eq!(v["create_parents"].as_bool(), Some(false));
    }

    #[test]
    fn file_write_reads_bytes_from_content_file() {
        let mut tmp = NamedTempFile::new().expect("temp file");
        write!(tmp, "hello-file").expect("write temp content");
        let path = tmp.path().to_path_buf();

        let cmd = RemoteFileCommands::Write {
            path: Some("from-file.txt".to_string()),
            path_flag: None,
            content: None,
            content_file: Some(path.display().to_string()),
            content_b64: None,
            base_sha256: None,
            allow_overwrite: Some(false),
            create_parents: true,
            cwd: Some("/cwd".to_string()),
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        let v = args_json(&built);
        assert_eq!(v["path"], "from-file.txt");
        assert_eq!(v["cwd"], "/cwd");
        let b64 = v["content_b64"].as_str().expect("b64 string");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("decode base64");
        assert_eq!(decoded, b"hello-file");
    }

    #[test]
    fn file_write_accepts_path_flag_compatibility_alias() {
        let cmd = RemoteFileCommands::Write {
            path: None,
            path_flag: Some("flag-path.txt".to_string()),
            content: Some("hello".to_string()),
            content_file: None,
            content_b64: None,
            base_sha256: None,
            allow_overwrite: None,
            create_parents: true,
            cwd: None,
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        let v = args_json(&built);
        assert_eq!(v["path"], "flag-path.txt");
        assert_eq!(v["create_parents"].as_bool(), Some(true));
    }

    #[test]
    fn file_write_rejects_duplicate_positional_and_path_flag() {
        let cmd = RemoteFileCommands::Write {
            path: Some("pos.txt".to_string()),
            path_flag: Some("flag.txt".to_string()),
            content: Some("hello".to_string()),
            content_file: None,
            content_b64: None,
            base_sha256: None,
            allow_overwrite: None,
            create_parents: false,
            cwd: None,
            output: "human".to_string(),
        };
        let err = build_remote_file_command(&cmd).expect_err("expected duplicate path error");
        assert!(err.to_string().contains("target path only once"));
    }

    #[test]
    fn file_write_reports_io_error_when_file_missing() {
        let cmd = RemoteFileCommands::Write {
            path: Some("missing.txt".to_string()),
            path_flag: None,
            content: None,
            content_file: Some("/definitely/not/present".to_string()),
            content_b64: None,
            base_sha256: None,
            allow_overwrite: Some(false),
            create_parents: false,
            cwd: None,
            output: "human".to_string(),
        };
        let err = build_remote_file_command(&cmd).expect_err("expected error");
        match err {
            BifrostError::Io(e) => {
                let msg = e.to_string();
                assert!(msg.contains("read content file"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn file_write_rejects_missing_content_source() {
        let cmd = RemoteFileCommands::Write {
            path: Some("missing-content.txt".to_string()),
            path_flag: None,
            content: None,
            content_file: None,
            content_b64: None,
            base_sha256: None,
            allow_overwrite: Some(false),
            create_parents: false,
            cwd: None,
            output: "human".to_string(),
        };
        let err = build_remote_file_command(&cmd).expect_err("expected missing content source");
        match err {
            BifrostError::Config(msg) => {
                assert!(msg.contains("missing content source for file.write"));
                assert!(msg.contains("--from-local -"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn remote_run_builds_argv_exec_payload_for_uploaded_script() {
        let args = RemoteRunArgs {
            script_file: Some(PathBuf::from("./q.py")),
            interpreter: "python3".to_string(),
            cwd: Some("/repo".to_string()),
            env: vec![("TOKEN".to_string(), "redacted".to_string())],
            timeout_ms: Some(600000),
            scratch_name: ".bifrost-tmp".to_string(),
            remote_name: None,
            keep: false,
            detach: false,
            stream: true,
            output_file: Some("run.log".to_string()),
            no_verify_digest: true,
            args: vec!["--limit".to_string(), "5".to_string()],
        };
        let built = build_remote_run_shell_exec_command(&args, ".bifrost-tmp/run-q.py".to_string());
        assert_eq!(built.kind, CommandKind::ShellExec);
        assert_eq!(built.label, "remote.run");
        let payload = built.shell_exec.as_ref().expect("shell payload");
        assert_eq!(payload.exec_mode, "argv_exec");
        assert_eq!(
            payload.argv.as_ref().expect("argv"),
            &vec![
                "python3".to_string(),
                ".bifrost-tmp/run-q.py".to_string(),
                "--limit".to_string(),
                "5".to_string(),
            ]
        );
        assert_eq!(payload.cwd.as_deref(), Some("/repo"));
        assert_eq!(payload.timeout_ms, Some(600000));
        assert_eq!(
            payload
                .env
                .as_ref()
                .and_then(|env| env.get("TOKEN"))
                .map(String::as_str),
            Some("redacted")
        );
        let prefs = built.streaming_prefs.as_ref().expect("streaming prefs");
        assert!(prefs.is_streaming());
        assert!(prefs.no_verify_digest);
        assert_eq!(prefs.output_file.as_deref(), Some(Path::new("run.log")));
    }

    #[test]
    fn remote_run_remote_path_uses_scratch_dir_and_sanitized_filename() {
        let args = RemoteRunArgs {
            script_file: Some(PathBuf::from("./weird name$.py")),
            interpreter: "python3".to_string(),
            cwd: None,
            env: vec![],
            timeout_ms: None,
            scratch_name: ".bifrost-tmp".to_string(),
            remote_name: Some("custom name$.py".to_string()),
            keep: false,
            detach: false,
            stream: false,
            output_file: None,
            no_verify_digest: false,
            args: vec![],
        };
        let remote_path = remote_run_script_remote_path(&args).expect("remote path");
        assert_eq!(remote_path, ".bifrost-tmp/custom_name_.py");
    }

    #[test]
    fn file_edit_parses_valid_edits_json() {
        let cmd = RemoteFileCommands::Edit {
            path: "file.txt".to_string(),
            edits: Some("[{\"op\":\"replace\"}]".to_string()),
            edits_file: None,
            base_sha256: Some("abc".to_string()),
            cwd: None,
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        let v = args_json(&built);
        assert!(v["edits"].is_array());
        assert_eq!(v["base_sha256"], "abc");
    }

    #[test]
    fn file_edit_reads_edits_from_local_file() {
        let mut tmp = NamedTempFile::new().expect("temp edits");
        write!(
            tmp,
            "[{{\"old_string\":\"before\",\"new_string\":\"after\"}}]"
        )
        .expect("write edits");
        let path = tmp.path().to_path_buf();

        let cmd = RemoteFileCommands::Edit {
            path: "file.txt".to_string(),
            edits: None,
            edits_file: Some(path.display().to_string()),
            base_sha256: None,
            cwd: Some("/repo".to_string()),
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        let v = args_json(&built);
        assert_eq!(v["path"], "file.txt");
        assert_eq!(v["cwd"], "/repo");
        assert_eq!(v["edits"][0]["old_string"], "before");
        assert_eq!(v["edits"][0]["new_string"], "after");
    }

    #[test]
    fn file_edit_rejects_invalid_edits_json() {
        let cmd = RemoteFileCommands::Edit {
            path: "file.txt".to_string(),
            edits: Some("not-json".to_string()),
            edits_file: None,
            base_sha256: None,
            cwd: None,
            output: "human".to_string(),
        };
        let err = build_remote_file_command(&cmd).expect_err("expected config error");
        match err {
            BifrostError::Config(msg) => {
                assert!(msg.contains("invalid --edits JSON"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn file_patch_from_base64_populates_patch_text() {
        let patch_text = "diff --git a b";
        let b64 = base64::engine::general_purpose::STANDARD.encode(patch_text);
        let cmd = RemoteFileCommands::Patch {
            patch_file: None,
            patch_b64: Some(b64),
            base_sha: Vec::new(),
            cwd: Some("/repo".to_string()),
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        let v = args_json(&built);
        assert_eq!(v["patch_text"], patch_text);
        assert_eq!(v["cwd"], "/repo");
    }

    #[test]
    fn file_patch_reports_decode_error_for_invalid_base64() {
        let cmd = RemoteFileCommands::Patch {
            patch_file: None,
            patch_b64: Some("%%%".to_string()),
            base_sha: Vec::new(),
            cwd: None,
            output: "human".to_string(),
        };
        let err = build_remote_file_command(&cmd).expect_err("expected error");
        match err {
            BifrostError::Io(e) => {
                assert!(e.to_string().contains("decode --patch-b64"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn file_patch_requires_source_when_neither_file_nor_b64_provided() {
        let cmd = RemoteFileCommands::Patch {
            patch_file: None,
            patch_b64: None,
            base_sha: Vec::new(),
            cwd: None,
            output: "human".to_string(),
        };
        let err = build_remote_file_command(&cmd).expect_err("expected config error");
        match err {
            BifrostError::Config(msg) => {
                assert!(msg.contains("apply-patch requires"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn file_patch_reads_patch_file_when_provided() {
        let mut tmp = NamedTempFile::new().expect("temp patch");
        write!(tmp, "line1\nline2\n").expect("write patch");
        let path = tmp.path().to_path_buf();

        let cmd = RemoteFileCommands::Patch {
            patch_file: Some(path.display().to_string()),
            patch_b64: None,
            base_sha: Vec::new(),
            cwd: None,
            output: "human".to_string(),
        };
        let built = build_file_command(cmd);
        let v = args_json(&built);
        assert_eq!(v["patch_text"], "line1\nline2\n");
    }

    #[test]
    fn build_remote_command_for_file_variant_wraps_file_command() {
        let action = RemoteCommands::File {
            action: Box::new(RemoteFileCommands::Stat {
                path: "foo.txt".to_string(),
                cwd: None,
                output: "human".to_string(),
            }),
        };

        let built = build_remote_command_checked(&action).expect("build file command");
        assert_eq!(built.kind, CommandKind::File);
        assert!(matches!(built.render, RemoteRenderMode::File { .. }));
        assert_eq!(built.command.as_deref(), Some("file.stat"));
    }

    #[test]
    fn f02_command_summary_strips_shell_text_script_path_and_args_json() {
        let shell_cmd = BuiltRemoteCommand {
            kind: CommandKind::ShellExec,
            label: "shell.exec".to_string(),
            command: Some(
                "curl -H 'Authorization: Bearer sk-super-secret' https://internal".to_string(),
            ),
            args_json: Some(r#"{"token":"secret"}"#.to_string()),
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };
        let shell_summary = build_open_call_command_summary(&shell_cmd);
        assert_eq!(shell_summary.command_preview, "shell.exec");
        assert!(shell_summary.masked_args_json.is_none());

        let run_cmd = BuiltRemoteCommand {
            kind: CommandKind::ShellExec,
            label: "remote.run".to_string(),
            command: Some("run bash /Users/alice/.secret/deploy.sh".to_string()),
            args_json: None,
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };
        let run_summary = build_open_call_command_summary(&run_cmd);
        assert_eq!(run_summary.command_preview, "remote.run");
        assert!(run_summary.masked_args_json.is_none());

        let unsafe_query = BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "query".to_string(),
            command: Some("/etc/passwd with spaces".to_string()),
            args_json: Some(r#"{"path":"/etc/passwd"}"#.to_string()),
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Raw,
            streaming_prefs: None,
        };
        let query_summary = build_open_call_command_summary(&unsafe_query);
        assert_eq!(query_summary.command_preview, "query.readonly");
        assert!(query_summary.masked_args_json.is_none());
    }

    #[test]
    fn f05_verify_and_pin_target_identity_enforces_pinning_and_anti_downgrade() {
        let rng = SystemRandom::new();
        let target_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("target pkcs8");
        let target_kp = Ed25519KeyPair::from_pkcs8(target_pkcs8.as_ref()).expect("target kp");
        let target_pub_b64 = pop::caller_pubkey_b64(&target_kp);
        let caller_fp = "sha256:caller-fp";
        let caller_eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
        let client_eph = "+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs=";
        let now = now_millis();

        let payload = admin_types::build_target_ephemeral_signature_payload(
            "client-pin",
            caller_fp,
            caller_eph,
            client_eph,
            now,
        );
        let sig_b64 = base64::engine::general_purpose::STANDARD
            .encode(target_kp.sign(payload.as_bytes()).as_ref());
        let wire_sig = admin_types::encode_target_ephemeral_sig(now, &sig_b64);

        // First connection without prior pin: verifies & returns pinned fp.
        let pinned_fp = verify_and_pin_target_identity(
            "client-pin",
            "https://relay.example.com",
            caller_fp,
            caller_eph,
            client_eph,
            Some(&target_pub_b64),
            Some(&wire_sig),
            &[],
        )
        .expect("verify target")
        .expect("pinned fp");

        // Partial/stripped pairs fail closed.
        assert!(verify_and_pin_target_identity(
            "client-pin",
            "https://relay.example.com",
            caller_fp,
            caller_eph,
            client_eph,
            Some(&target_pub_b64),
            None,
            &[],
        )
        .is_err());
        assert!(verify_and_pin_target_identity(
            "client-pin",
            "https://relay.example.com",
            caller_fp,
            caller_eph,
            client_eph,
            None,
            Some(&wire_sig),
            &[],
        )
        .is_err());

        // Legacy relay (bifrost-server-v4) omitting both fields succeeds when not previously pinned.
        assert_eq!(
            verify_and_pin_target_identity(
                "client-pin",
                "https://relay.example.com",
                caller_fp,
                caller_eph,
                client_eph,
                None,
                None,
                &[],
            )
            .expect("compat when unpinned"),
            None
        );

        // Once pinned, omitting fields OR presenting a different target key fails closed.
        let mut pinned_conn = LocalConnection {
            client_instance_id: "client-pin".to_string(),
            device_name: "dev".to_string(),
            platform: "macos".to_string(),
            relay_url: "https://relay.example.com".to_string(),
            grant_id: "g1".to_string(),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "fp".to_string(),
            connected_at: 1,
            auth_method: Some("pair_code".to_string()),
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
            caller_ephemeral_pub: Some(caller_eph.to_string()),
            client_ephemeral_pub: Some(client_eph.to_string()),
            shared_secret_encrypted: None,
            grant_session_token: None,
            grant_session_expires_at: None,
            caller_long_term_fp: Some(caller_fp.to_string()),
            peer_binding_fp: None,
            client_long_term_fp: Some(pinned_fp.clone()),
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        };
        assert!(verify_and_pin_target_identity(
            "client-pin",
            "https://relay.example.com",
            caller_fp,
            caller_eph,
            client_eph,
            None,
            None,
            std::slice::from_ref(&pinned_conn),
        )
        .is_err());
        pinned_conn.client_long_term_fp = Some("sha256:other-pinned-fp".to_string());
        assert!(verify_and_pin_target_identity(
            "client-pin",
            "https://relay.example.com",
            caller_fp,
            caller_eph,
            client_eph,
            Some(&target_pub_b64),
            Some(&wire_sig),
            &[pinned_conn],
        )
        .is_err());
    }

    #[test]
    fn f12_caller_relay_client_rejects_non_loopback_http_unless_allowed() {
        assert!(CallerRelayClient::try_new("http://relay.example.com", false).is_err());
        assert!(CallerRelayClient::try_new("http://relay.example.com", true).is_ok());
        assert!(CallerRelayClient::try_new("http://127.0.0.1:8080", false).is_ok());
        assert!(CallerRelayClient::try_new("https://relay.example.com", false).is_ok());
    }

    #[tokio::test]
    async fn f02_f04_f08_streaming_and_call_events_security_regressions() {
        let transport = OpenCallTransportContext {
            client_instance_id: "client-sec".to_string(),
            caller_ephemeral_pub: "caller-epk".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            shared_secret: b"01234567890123456789012345678901".to_vec(),
            caller_long_term_fp: "sha256:caller-sec".to_string(),
            peer_binding_fp: String::new(),
            caller_call_nonce: "call-nonce-stream-sec-0001".to_string(),
        };
        let call_id = "call-stream-sec";

        // Build encrypted Stdout + Done stream_frame envelopes.
        let stream_key = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )
        .expect("stream subkey");
        let stdout_frame = StreamFrame::Stdout {
            seq: 1,
            offset: 0,
            data_b64: base64::engine::general_purpose::STANDARD.encode(b"secret-stream"),
        };
        let stdout_aad =
            build_call_frame_aad_v3(call_id, 1, FrameDirection::ClientToCaller, "stream_frame");
        let stdout_payload =
            encrypt_call_payload_v3(&stdout_frame, &stream_key, &stdout_aad).expect("enc stdout");
        let stdout_env = AdminEncryptedEnvelope {
            version: stdout_payload.version,
            call_id: call_id.to_string(),
            seq: 1,
            direction: FrameDirection::ClientToCaller,
            nonce: stdout_payload.nonce,
            ciphertext: stdout_payload.ciphertext,
            tag: stdout_payload.tag,
            aad: stdout_payload.aad,
        };
        let done_frame = StreamFrame::Done {
            exit_code: 0,
            total_stdout: 13,
            total_stderr: 0,
            stdout_sha256: sha256_hex(b"secret-stream"),
            stderr_sha256: sha256_hex(b""),
            duration_ms: 9,
            stdout_object: None,
            stderr_object: None,
        };
        let done_aad =
            build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "stream_done");
        let done_payload =
            encrypt_call_payload_v3(&done_frame, &stream_key, &done_aad).expect("enc done");
        let done_env = AdminEncryptedEnvelope {
            version: done_payload.version,
            call_id: call_id.to_string(),
            seq: 0,
            direction: FrameDirection::ClientToCaller,
            nonce: done_payload.nonce,
            ciphertext: done_payload.ciphertext,
            tag: done_payload.tag,
            aad: done_payload.aad,
        };

        // F-02: Plaintext stream_frame SSE payload MUST fail closed.
        let plaintext_sse = serde_json::json!({
            "frame_json": serde_json::to_string(&stdout_frame).unwrap()
        })
        .to_string();
        assert!(decrypt_stream_frame_envelope(&transport, call_id, &plaintext_sse).is_err());

        // Valid encrypted stream_frame SSE roundtrips cleanly via subscribe_call_events_streaming.
        let mock_server = wiremock::MockServer::start().await;
        let sse_ok = format!(
            "event: stream_frame\ndata: {}\n\nevent: stream_frame\ndata: {}\n\n",
            serde_json::json!({ "frame_json": serde_json::to_string(&stdout_env).unwrap() }),
            serde_json::json!({ "frame_json": serde_json::to_string(&done_env).unwrap() }),
        );
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(sse_ok, "text/event-stream"),
            )
            .mount(&mock_server)
            .await;

        let client = CallerRelayClient::new(&mock_server.uri());
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let mut state = CallerStreamState::new(&mut out_buf, &mut err_buf, true);
        let outcome = client
            .subscribe_call_events_streaming(call_id, "tok", &transport, &mut state, None, 5)
            .await
            .expect("encrypted stream_frame must succeed");
        assert!(matches!(
            outcome,
            StreamingSubscriptionOutcome::Completed {
                exit_code: 0,
                digest_ok: true,
                ..
            }
        ));
        assert_eq!(out_buf, b"secret-stream");

        // F-04: Streaming path rejects unencrypted exit event fail-closed.
        let mock_plain_exit = wiremock::MockServer::start().await;
        let sse_plain_exit = "event: exit\ndata: {\"exit_code\":0,\"stderr\":\"forged\"}\n\n";
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_raw(sse_plain_exit, "text/event-stream"),
            )
            .mount(&mock_plain_exit)
            .await;
        let client2 = CallerRelayClient::new(&mock_plain_exit.uri());
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        let mut state2 = CallerStreamState::new(&mut out2, &mut err2, true);
        assert!(client2
            .subscribe_call_events_streaming(call_id, "tok", &transport, &mut state2, None, 5)
            .await
            .is_err());

        // F-04/F-08: Authenticated exit_encrypted on streaming path verifies stdout_sha256 & writes stderr.
        let exit_key = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit subkey");
        let exit_aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        // StreamOnly has no legacy frames. Either terminal event can win the race.
        let exit = encrypt_call_payload_v3(
            &serde_json::json!({
                "exit_code": 0, "total_frames": 0, "stdout_sha256": sha256_hex(b"secret-stream")
            }),
            &exit_key,
            &exit_aad,
        )
        .unwrap();
        for include_late_done in [false, true] {
            let server = wiremock::MockServer::start().await;
            let mut body = format!(
                "event: stream_frame\ndata: {}\n\nevent: exit\ndata: {}\n\n",
                serde_json::json!({"frame_json": serde_json::to_string(&stdout_env).unwrap()}),
                serde_json::json!({"exit_encrypted": exit}),
            );
            if include_late_done {
                body.push_str(&format!(
                    "event: stream_frame\ndata: {}\n\n",
                    serde_json::json!({"frame_json": serde_json::to_string(&done_env).unwrap()})
                ));
            }
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"),
                )
                .mount(&server)
                .await;
            let mut stdout = Vec::new();
            let mut state = CallerStreamState::new(&mut stdout, Vec::new(), true);
            let outcome = CallerRelayClient::new(&server.uri())
                .subscribe_call_events_streaming(call_id, "tok", &transport, &mut state, None, 5)
                .await
                .unwrap();
            assert!(matches!(
                outcome,
                StreamingSubscriptionOutcome::Completed {
                    exit_code: 0,
                    digest_ok: true,
                    ..
                }
            ));
            assert_eq!(stdout, b"secret-stream");
        }
        let exit_enc = encrypt_call_payload_v3(
            &EncryptedExitPayload {
                exit_code: -2,
                duration_ms: Some(5),
                stderr: Some("policy denied".to_string()),
                total_frames: Some(0),
                stdout_sha256: Some(sha256_hex(b"")),
                stderr_sha256: Some(sha256_hex(b"policy denied")),
                stdout_digest: None,
                stderr_digest: None,
            },
            &exit_key,
            &exit_aad,
        )
        .expect("encrypt exit");
        let mock_enc_exit = wiremock::MockServer::start().await;
        let sse_enc_exit = format!(
            "event: exit\ndata: {}\n\n",
            serde_json::json!({ "exit_code": -2, "exit_encrypted": exit_enc })
        );
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_raw(sse_enc_exit, "text/event-stream"),
            )
            .mount(&mock_enc_exit)
            .await;
        let client3 = CallerRelayClient::new(&mock_enc_exit.uri());
        let mut out3 = Vec::new();
        let mut err3 = Vec::new();
        let mut state3 = CallerStreamState::new(&mut out3, &mut err3, true);
        let outcome3 = client3
            .subscribe_call_events_streaming(call_id, "tok", &transport, &mut state3, None, 5)
            .await
            .expect("authenticated exit_encrypted must succeed");
        assert!(matches!(
            outcome3,
            StreamingSubscriptionOutcome::Completed {
                exit_code: -2,
                digest_ok: true,
                ..
            }
        ));
        assert_eq!(err3, b"policy denied");
    }

    #[tokio::test]
    async fn f05_handle_connect_end_to_end_with_wiremock() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        let temp = tempfile::tempdir().expect("tempdir");
        bifrost_storage::set_data_dir(temp.path().to_path_buf());

        let rng = SystemRandom::new();
        let caller_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("caller pkcs8");
        let caller_kp = Ed25519KeyPair::from_pkcs8(caller_pkcs8.as_ref()).expect("caller kp");
        let caller_pub_b64 = pop::caller_pubkey_b64(&caller_kp);
        let caller_fp = fingerprint_long_term_pubkey(&caller_pub_b64).expect("caller fp");
        let caller_identity = CallerPopIdentity {
            key_pair: caller_kp,
            caller_fingerprint: "caller-fp-1234567890abcdef".to_string(),
        };
        let caller_info = CallerInfo {
            fingerprint: caller_identity.caller_fingerprint.clone(),
            caller_pubkey: Some(caller_pub_b64),
            display_name: Some("Test Caller".to_string()),
            user_agent: None,
            platform: Some("macos".to_string()),
            hostname: Some("test-host".to_string()),
            username: Some("tester".to_string()),
            label: None,
            os_version: None,
            arch: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
        };

        let target_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("target pkcs8");
        let target_kp = Ed25519KeyPair::from_pkcs8(target_pkcs8.as_ref()).expect("target kp");
        let target_pub_b64 = pop::caller_pubkey_b64(&target_kp);
        let target_eph_priv =
            agreement::EphemeralPrivateKey::generate(&X25519, &rng).expect("target x25519");
        let target_eph_pub = base64::engine::general_purpose::STANDARD.encode(
            target_eph_priv
                .compute_public_key()
                .expect("target pub")
                .as_ref(),
        );

        let mock_server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v5/remote-invoke/pairings/start"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": {
                        "pairing_id": "pair-e2e-1",
                        "watch_token": "watch-secret-1",
                        "client_instance_id": "target-client-e2e",
                        "approval_sse_url": "/v5/remote-invoke/pairings/pair-e2e-1/watch"
                    }
                })),
            )
            .mount(&mock_server)
            .await;

        let watch_sse = "event: approved\ndata: {\"status\":\"approved\",\"claim_token\":\"claim-e2e-1\",\"claim_expires_at\":\"2099-01-01T00:00:00Z\",\"grant_summary\":{\"scope\":\"remote_query\",\"mode\":\"permanent\",\"file_access\":\"none\"}}\n\n";
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/v5/remote-invoke/pairings/pair-e2e-1/watch",
            ))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer watch-secret-1",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(watch_sse, "text/event-stream"),
            )
            .mount(&mock_server)
            .await;

        // Dynamic responder on /grants/claim that signs target_eph_pub over the received caller_ephemeral_pub.
        let target_kp_arc = Arc::new(target_kp);
        let target_pub_for_claim = target_pub_b64.clone();
        let target_eph_for_claim = target_eph_pub.clone();
        let caller_fp_for_claim = caller_fp.clone();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v5/remote-invoke/grants/claim"))
            .respond_with(move |req: &wiremock::Request| {
                let body: serde_json::Value =
                    serde_json::from_slice(&req.body).expect("claim body json");
                let caller_eph = body["caller_ephemeral_pub"].as_str().expect("caller_eph");
                let now = now_millis();
                let payload = admin_types::build_target_ephemeral_signature_payload(
                    "target-client-e2e",
                    &caller_fp_for_claim,
                    caller_eph,
                    &target_eph_for_claim,
                    now,
                );
                let sig = base64::engine::general_purpose::STANDARD
                    .encode(target_kp_arc.sign(payload.as_bytes()).as_ref());
                let wire_sig = admin_types::encode_target_ephemeral_sig(now, &sig);
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": {
                        "grant_session_token": "session-e2e-1",
                        "expires_at": "2099-01-01T00:00:00Z",
                        "grant_summary": {
                            "scope": "remote_query",
                            "mode": "permanent",
                            "file_access": "none",
                            "client_ephemeral_pub": target_eph_for_claim,
                            "client_long_term_pubkey": target_pub_for_claim,
                            "client_ephemeral_sig": wire_sig
                        }
                    }
                }))
            })
            .mount(&mock_server)
            .await;

        let caller = CallerRelayClient::new(&mock_server.uri());
        handle_connect(
            &caller,
            "123456",
            &caller_info,
            &caller_identity,
            &mock_server.uri(),
        )
        .await
        .expect("handle_connect should succeed");

        let saved = load_connections().expect("load saved connections");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].client_instance_id, "target-client-e2e");
        assert_eq!(
            saved[0].caller_long_term_fp.as_deref(),
            Some(caller_fp.as_str())
        );
        assert!(saved[0].client_long_term_fp.is_some());
    }

    #[tokio::test]
    async fn f03_handle_connect_with_ssh_end_to_end_with_wiremock() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        let temp = tempfile::tempdir().expect("tempdir");
        bifrost_storage::set_data_dir(temp.path().to_path_buf());

        let rng = SystemRandom::new();
        let ssh_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("ssh pkcs8");
        let ssh_kp = Ed25519KeyPair::from_pkcs8(ssh_pkcs8.as_ref()).expect("ssh kp");
        let ssh_pub_b64 = pop::caller_pubkey_b64(&ssh_kp);
        let ssh_der = base64::engine::general_purpose::STANDARD
            .decode(&ssh_pub_b64)
            .expect("ssh der");
        let device_code = derive_device_code(&ssh_der);
        let key_path = temp.path().join("remote-ssh-test.key");
        let rendered = render_bifrost_key_file(&device_code, ssh_pkcs8.as_ref());
        write_private_file_atomic(&key_path, rendered.as_bytes()).expect("write ssh key");

        let caller_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("caller pkcs8");
        let caller_kp = Ed25519KeyPair::from_pkcs8(caller_pkcs8.as_ref()).expect("caller kp");
        let caller_pub_b64 = pop::caller_pubkey_b64(&caller_kp);
        let caller_fp = fingerprint_long_term_pubkey(&caller_pub_b64).expect("caller fp");
        let caller_identity = CallerPopIdentity {
            key_pair: caller_kp,
            caller_fingerprint: "caller-ssh-fp-12345678".to_string(),
        };
        let caller_info = CallerInfo {
            fingerprint: caller_identity.caller_fingerprint.clone(),
            caller_pubkey: Some(caller_pub_b64),
            display_name: Some("SSH Caller".to_string()),
            user_agent: None,
            platform: Some("macos".to_string()),
            hostname: Some("ssh-host".to_string()),
            username: Some("tester".to_string()),
            label: None,
            os_version: None,
            arch: None,
            caller_ephemeral_sig: None,
            ssh_auth_proof: None,
        };

        let target_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("target pkcs8");
        let target_kp = Ed25519KeyPair::from_pkcs8(target_pkcs8.as_ref()).expect("target kp");
        let target_pub_b64 = pop::caller_pubkey_b64(&target_kp);
        let target_eph_priv =
            agreement::EphemeralPrivateKey::generate(&X25519, &rng).expect("target x25519");
        let target_eph_pub = base64::engine::general_purpose::STANDARD.encode(
            target_eph_priv
                .compute_public_key()
                .expect("target pub")
                .as_ref(),
        );

        let mock_server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v4/remote-invoke/ssh/challenge"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": {
                        "challenge_id": "ssh-chal-id-1",
                        "challenge": "ssh-challenge-nonce-0123456789abcdef",
                        "expires_at": now_millis() + 30_000
                    }
                })),
            )
            .mount(&mock_server)
            .await;

        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v4/remote-invoke/ssh/connect"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": {
                        "connect_id": "ssh-conn-1",
                        "relay_token": "ssh-relay-tok-1",
                        "expires_at": now_millis() + 30_000
                    }
                })),
            )
            .mount(&mock_server)
            .await;

        let ssh_sse = format!(
            "event: ssh_connect_result\ndata: {}\n\n",
            serde_json::json!({
                "status": "approved",
                "grant_id": "ssh-grant-e2e-1",
                "claim_token": "ssh-claim-tok-1",
                "grant_mode": "permanent",
                "client_instance_id": "target-ssh-e2e",
                "client_ephemeral_pub": target_eph_pub
            })
        );
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/v4/remote-invoke/calls/ssh-conn-1/events",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(ssh_sse, "text/event-stream"),
            )
            .mount(&mock_server)
            .await;

        let target_kp_arc = Arc::new(target_kp);
        let target_pub_for_claim = target_pub_b64.clone();
        let target_eph_for_claim = target_eph_pub.clone();
        let caller_fp_for_claim = caller_fp.clone();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(
                "/v5/remote-invoke/grants/ssh-claim",
            ))
            .respond_with(move |req: &wiremock::Request| {
                let body: serde_json::Value =
                    serde_json::from_slice(&req.body).expect("ssh-claim body json");
                let caller_eph = body["caller_ephemeral_pub"].as_str().expect("caller_eph");
                let now = now_millis();
                let payload = admin_types::build_target_ephemeral_signature_payload(
                    "target-ssh-e2e",
                    &caller_fp_for_claim,
                    caller_eph,
                    &target_eph_for_claim,
                    now,
                );
                let sig = base64::engine::general_purpose::STANDARD
                    .encode(target_kp_arc.sign(payload.as_bytes()).as_ref());
                let wire_sig = admin_types::encode_target_ephemeral_sig(now, &sig);
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": {
                        "grant_session_token": "ssh-session-e2e-1",
                        "expires_at": "2099-01-01T00:00:00Z",
                        "grant_summary": {
                            "scope": "remote_shell_exec",
                            "mode": "permanent",
                            "file_access": "read_write",
                            "client_ephemeral_pub": target_eph_for_claim,
                            "client_long_term_pubkey": target_pub_for_claim,
                            "client_ephemeral_sig": wire_sig
                        }
                    }
                }))
            })
            .mount(&mock_server)
            .await;

        let caller = CallerRelayClient::new(&mock_server.uri());
        handle_connect_with_ssh(
            &caller,
            key_path.to_str().expect("key path"),
            None,
            &caller_info,
            &caller_identity,
            &mock_server.uri(),
        )
        .await
        .expect("handle_connect_with_ssh should succeed");

        let saved = load_connections().expect("load saved ssh connections");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].client_instance_id, "target-ssh-e2e");
        assert_eq!(
            saved[0].caller_long_term_fp.as_deref(),
            Some(caller_fp.as_str())
        );
        assert!(saved[0].peer_binding_fp.is_some());
        assert!(saved[0].client_long_term_fp.is_some());
    }

    #[tokio::test]
    async fn f04_f08_subscribe_call_events_edge_cases_and_streaming_status_fail_closed() {
        // Cover all CommandKind::to_admin_kind variants and stale grant helper.
        assert_eq!(
            CommandKind::QueryReadonly.to_admin_kind(),
            admin_types::CommandKind::QueryReadonly
        );
        assert_eq!(
            CommandKind::ShellExec.to_admin_kind(),
            admin_types::CommandKind::ShellExec
        );
        assert_eq!(
            CommandKind::File.to_admin_kind(),
            admin_types::CommandKind::File
        );
        assert_eq!(
            CommandKind::PowerMgmt.to_admin_kind(),
            admin_types::CommandKind::PowerMgmt
        );
        assert_eq!(
            CommandKind::ComputerUse.to_admin_kind(),
            admin_types::CommandKind::ComputerUse
        );
        assert!(should_cancel_remote_call_on_subscribe_error(
            CommandKind::BrowserUse
        ));
        assert!(should_cancel_remote_call_on_subscribe_error(
            CommandKind::ComputerUse
        ));
        assert!(!should_cancel_remote_call_on_subscribe_error(
            CommandKind::ShellExec
        ));
        assert_eq!(
            CommandKind::BrowserUse.to_admin_kind(),
            admin_types::CommandKind::BrowserUse
        );
        assert!(is_stale_grant_crypto_error(&CallResult {
            exit_code: -2,
            stdout: None,
            stderr: Some("missing grant shared secret".to_string()),
            duration_ms: None,
            cancelled: false,
        }));
        assert!(is_stale_grant_crypto_error_msg(
            "grant g-123 not found locally; re-authorization required"
        ));
        assert!(is_stale_grant_crypto_error_msg(
            "Network error: unauthenticated exit event from relay (refusing plaintext fallback): grant g-123 not found locally; re-authorization required"
        ));
        assert!(!is_stale_grant_crypto_error_msg(
            "Network error: unauthenticated exit event from relay (refusing plaintext fallback): missing exit_encrypted"
        ));
        assert!(!is_stale_grant_crypto_error_msg("connection refused"));

        let transport = OpenCallTransportContext {
            client_instance_id: "client-edge".to_string(),
            caller_ephemeral_pub: "caller-epk".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            shared_secret: b"01234567890123456789012345678901".to_vec(),
            caller_long_term_fp: "sha256:caller-edge".to_string(),
            peer_binding_fp: String::new(),
            caller_call_nonce: "call-nonce-edge-cases-0001".to_string(),
        };
        let call_id = "call-edge";

        // decrypt_frame_chunk negative branches (wrong direction, wrong call_id, seq 0).
        let wrong_dir = serde_json::json!({
            "version": 3, "call_id": call_id, "seq": 1, "direction": "caller_to_client",
            "nonce": "n", "ciphertext": "c", "tag": "t"
        });
        assert!(decrypt_frame_chunk(&transport, call_id, &wrong_dir).is_err());
        let wrong_cid = serde_json::json!({
            "version": 3, "call_id": "other-call", "seq": 1, "direction": "client_to_caller",
            "nonce": "n", "ciphertext": "c", "tag": "t"
        });
        assert!(decrypt_frame_chunk(&transport, call_id, &wrong_cid).is_err());
        let zero_seq = serde_json::json!({
            "version": 3, "call_id": call_id, "seq": 0, "direction": "client_to_caller",
            "nonce": "n", "ciphertext": "c", "tag": "t"
        });
        assert!(decrypt_frame_chunk(&transport, call_id, &zero_seq).is_err());

        // decrypt_stream_frame_envelope negative branches (invalid json, missing frame_json, wrong dir/cid).
        assert!(decrypt_stream_frame_envelope(&transport, call_id, "not-json").is_err());
        assert!(decrypt_stream_frame_envelope(&transport, call_id, "{}").is_err());
        let wrong_dir_sf = serde_json::json!({
            "frame_json": wrong_dir.to_string()
        })
        .to_string();
        assert!(decrypt_stream_frame_envelope(&transport, call_id, &wrong_dir_sf).is_err());
        let wrong_cid_sf = serde_json::json!({
            "frame_json": wrong_cid.to_string()
        })
        .to_string();
        assert!(decrypt_stream_frame_envelope(&transport, call_id, &wrong_cid_sf).is_err());

        let stdout_key = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStdout,
        )
        .expect("stdout key");
        let exit_key = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit key");

        let make_frame = |seq: u64, chunk: &str| {
            let aad =
                build_call_frame_aad_v3(call_id, seq, FrameDirection::ClientToCaller, "stdout");
            let payload =
                encrypt_call_payload_v3(&serde_json::json!({ "chunk": chunk }), &stdout_key, &aad)
                    .expect("enc frame");
            serde_json::to_string(&AdminEncryptedEnvelope {
                version: payload.version,
                call_id: call_id.to_string(),
                seq,
                direction: FrameDirection::ClientToCaller,
                nonce: payload.nonce,
                ciphertext: payload.ciphertext,
                tag: payload.tag,
                aad: payload.aad,
            })
            .expect("frame json")
        };
        let make_exit = |exit: &EncryptedExitPayload| {
            let aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
            encrypt_call_payload_v3(exit, &exit_key, &aad).expect("enc exit")
        };

        // Case 1: exit arrives BEFORE late frame 1 + duplicate frame 1 skipped -> completes cleanly!
        let f1 = make_frame(1, "late-ok");
        let exit_ok = make_exit(&EncryptedExitPayload {
            exit_code: 0,
            duration_ms: Some(15),
            stderr: None,
            total_frames: Some(1),
            stdout_sha256: Some(sha256_hex(b"late-ok")),
            stderr_sha256: None,
            stdout_digest: None,
            stderr_digest: None,
        });
        let sse_late = format!(
            "event: exit\ndata: {}\n\nevent: error\ndata: {{\"message\":\"post-exit-ignored\"}}\n\nevent: status\ndata: {{\"status\":\"cancelled\"}}\n\nevent: frame\ndata: {}\n\nevent: frame\ndata: {}\n\n",
            serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_ok }),
            serde_json::json!({ "envelope_json": f1 }),
            serde_json::json!({ "envelope_json": f1 }),
        );
        let srv_late = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(sse_late, "text/event-stream"),
            )
            .mount(&srv_late)
            .await;
        let res = CallerRelayClient::new(&srv_late.uri())
            .subscribe_call_events(call_id, "tok", &transport, &RemoteRenderMode::Capture, 5)
            .await
            .expect("late frame completes after exit");
        assert_eq!(res.stdout.as_deref(), Some("late-ok"));

        // Case 2: SHA-256 mismatch fails closed.
        let exit_bad_sha = make_exit(&EncryptedExitPayload {
            exit_code: 0,
            duration_ms: Some(5),
            stderr: None,
            total_frames: Some(1),
            stdout_sha256: Some(
                "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
            ),
            stderr_sha256: None,
            stdout_digest: None,
            stderr_digest: None,
        });
        let sse_bad_sha = format!(
            "event: frame\ndata: {}\n\nevent: exit\ndata: {}\n\n",
            serde_json::json!({ "envelope_json": f1 }),
            serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_bad_sha }),
        );
        let srv_sha = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(sse_bad_sha, "text/event-stream"),
            )
            .mount(&srv_sha)
            .await;
        assert!(CallerRelayClient::new(&srv_sha.uri())
            .subscribe_call_events(call_id, "tok", &transport, &RemoteRenderMode::Capture, 5)
            .await
            .is_err());

        // Case 3: Missing total_frames / missing stdout_sha256 / frame count > total_frames / error event / EOF before exit.
        for sse_body in [
            format!(
                "event: exit\ndata: {}\n\n",
                serde_json::json!({
                    "exit_code": 0,
                    "exit_encrypted": make_exit(&EncryptedExitPayload {
                        exit_code: 0, duration_ms: None, stderr: None,
                        total_frames: None, stdout_sha256: Some(sha256_hex(b"")),
                        stderr_sha256: None, stdout_digest: None, stderr_digest: None,
                    })
                })
            ),
            format!(
                "event: exit\ndata: {}\n\n",
                serde_json::json!({
                    "exit_code": 0,
                    "exit_encrypted": make_exit(&EncryptedExitPayload {
                        exit_code: 0, duration_ms: None, stderr: None,
                        total_frames: Some(0), stdout_sha256: None,
                        stderr_sha256: None, stdout_digest: None, stderr_digest: None,
                    })
                })
            ),
            format!(
                "event: frame\ndata: {}\n\nevent: exit\ndata: {}\n\n",
                serde_json::json!({ "envelope_json": f1 }),
                serde_json::json!({
                    "exit_code": 0,
                    "exit_encrypted": make_exit(&EncryptedExitPayload {
                        exit_code: 0, duration_ms: None, stderr: None,
                        total_frames: Some(0), stdout_sha256: Some(sha256_hex(b"")),
                        stderr_sha256: None, stdout_digest: None, stderr_digest: None,
                    })
                })
            ),
            "event: frame\ndata: {\"ciphertext\":\"bare-plaintext\"}\n\n".to_string(),
            "event: error\ndata: {\"message\":\"relay-failed\"}\n\n".to_string(),
            "event: ping\ndata: {}\n\n".to_string(),
        ] {
            let srv = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path(format!(
                    "/v4/remote-invoke/calls/{call_id}/events"
                )))
                .respond_with(
                    wiremock::ResponseTemplate::new(200)
                        .set_body_raw(sse_body, "text/event-stream"),
                )
                .mount(&srv)
                .await;
            assert!(CallerRelayClient::new(&srv.uri())
                .subscribe_call_events(call_id, "tok", &transport, &RemoteRenderMode::Capture, 5)
                .await
                .is_err());
        }

        // Case 4 (F-04): run_streaming_dispatch refuses unauthenticated relay `/status`
        // terminal completion when verify_digest=true.
        let srv_status = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw("", "text/event-stream"),
            )
            .mount(&srv_status)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/status"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": { "status": "completed", "exit_code": 0, "duration_ms": 10 }
                })),
            )
            .mount(&srv_status)
            .await;
        let prefs = StreamingPrefs {
            stream: true,
            output_file: None,
            resume_call_id: None,
            resume_relay_token: None,
            no_verify_digest: false,
            interactive: false,
            stdin: false,
        };
        let err = run_streaming_dispatch(
            &CallerRelayClient::new(&srv_status.uri()),
            call_id,
            "tok",
            &transport,
            &prefs,
        )
        .await
        .expect_err("unauthenticated relay /status completion MUST fail closed");
        assert!(err
            .to_string()
            .contains("refusing unauthenticated relay terminal status"));

        let mut no_verify_prefs = prefs.clone();
        no_verify_prefs.no_verify_digest = true;
        let res_no_verify = run_streaming_dispatch(
            &CallerRelayClient::new(&srv_status.uri()),
            call_id,
            "tok",
            &transport,
            &no_verify_prefs,
        )
        .await
        .expect("--no-verify-digest fallback should succeed");
        assert_eq!(res_no_verify.exit_code, 0);

        // Case 5: run_streaming_dispatch with /status returning cancelled returns exit_code 130.
        let srv_cancel = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw("", "text/event-stream"),
            )
            .mount(&srv_cancel)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/status"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": { "status": "cancelled", "duration_ms": 4 }
                })),
            )
            .mount(&srv_cancel)
            .await;
        let res_cancel = run_streaming_dispatch(
            &CallerRelayClient::new(&srv_cancel.uri()),
            call_id,
            "tok",
            &transport,
            &prefs,
        )
        .await
        .expect("cancelled status should return cancelled CallResult");
        assert!(res_cancel.cancelled);
        assert_eq!(res_cancel.exit_code, 130);

        // Case 6: RemoteRenderMode::Raw streaming stdout, invalid SSE JSON, and streaming exit_encrypted mismatches.
        let sse_raw = format!(
            "event: frame\ndata: {}\n\nevent: exit\ndata: {}\n\n",
            serde_json::json!({ "envelope_json": f1 }),
            serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_ok }),
        );
        let srv_raw = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(sse_raw, "text/event-stream"),
            )
            .mount(&srv_raw)
            .await;
        let res_raw = CallerRelayClient::new(&srv_raw.uri())
            .subscribe_call_events(call_id, "tok", &transport, &RemoteRenderMode::Raw, 5)
            .await
            .expect("Raw mode should succeed");
        assert!(res_raw.stdout.is_none());

        for bad_sse in [
            "event: frame\ndata: not-json\n\n",
            "event: frame\ndata: {\"envelope_json\":\"not-json\"}\n\n",
            "event: exit\ndata: not-json\n\n",
            "event: exit\ndata: {\"exit_encrypted\":\"bad\"}\n\n",
        ] {
            let srv = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path(format!(
                    "/v4/remote-invoke/calls/{call_id}/events"
                )))
                .respond_with(
                    wiremock::ResponseTemplate::new(200).set_body_raw(bad_sse, "text/event-stream"),
                )
                .mount(&srv)
                .await;
            assert!(CallerRelayClient::new(&srv.uri())
                .subscribe_call_events(call_id, "tok", &transport, &RemoteRenderMode::Capture, 5)
                .await
                .is_err());
        }

        // Streaming exit_encrypted with mismatched stdout_sha256 & missing stdout_sha256 & invalid exit JSON.
        let exit_no_sha = make_exit(&EncryptedExitPayload {
            exit_code: 0,
            duration_ms: Some(1),
            stderr: None,
            total_frames: Some(0),
            stdout_sha256: None,
            stderr_sha256: None,
            stdout_digest: None,
            stderr_digest: None,
        });
        for (sse, expect_err, expect_digest_ok) in [
            (
                format!(
                    "event: exit\ndata: {}\n\n",
                    serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_bad_sha })
                ),
                false,
                false,
            ),
            (
                format!(
                    "event: exit\ndata: {}\n\n",
                    serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_no_sha })
                ),
                false,
                false,
            ),
            ("event: exit\ndata: not-json\n\n".to_string(), true, false),
            (
                "event: exit\ndata: {\"exit_encrypted\":\"bad\"}\n\n".to_string(),
                true,
                false,
            ),
        ] {
            let srv = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path(format!(
                    "/v4/remote-invoke/calls/{call_id}/events"
                )))
                .respond_with(
                    wiremock::ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"),
                )
                .mount(&srv)
                .await;
            let mut o = Vec::new();
            let mut e = Vec::new();
            let mut st = CallerStreamState::new(&mut o, &mut e, true);
            let out = CallerRelayClient::new(&srv.uri())
                .subscribe_call_events_streaming(call_id, "tok", &transport, &mut st, None, 5)
                .await;
            if expect_err {
                assert!(out.is_err());
            } else {
                assert!(matches!(
                    out.expect("completed"),
                    StreamingSubscriptionOutcome::Completed { digest_ok, .. } if digest_ok == expect_digest_ok
                ));
            }
        }
    }

    #[tokio::test]
    async fn f01_f02_open_and_wait_and_remote_job_commands_end_to_end() {
        let _guard = REMOTE_TEST_DATA_DIR_ASYNC_LOCK.lock().await;
        let temp = tempfile::tempdir().expect("tempdir");
        bifrost_storage::set_data_dir(temp.path().to_path_buf());

        let rng = SystemRandom::new();
        let caller_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("caller pkcs8");
        let caller_kp = Ed25519KeyPair::from_pkcs8(caller_pkcs8.as_ref()).expect("caller kp");
        let caller_pub_b64 = pop::caller_pubkey_b64(&caller_kp);
        let caller_fp = fingerprint_long_term_pubkey(&caller_pub_b64).expect("caller fp");
        let caller_identity = CallerPopIdentity {
            key_pair: caller_kp,
            caller_fingerprint: "caller-job-fp-1234".to_string(),
        };
        let shared_secret = b"01234567890123456789012345678901".to_vec();
        let shared_enc = encrypt_local_secret(&shared_secret).expect("enc shared");
        let session_enc = encrypt_grant_session_token("session-tok-job").expect("enc session");

        let mock_server = wiremock::MockServer::start().await;
        let conn = LocalConnection {
            client_instance_id: "client-job-1".to_string(),
            device_name: "dev".to_string(),
            platform: "macos".to_string(),
            relay_url: mock_server.uri(),
            grant_id: "grant-job-1".to_string(),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "fp-job".to_string(),
            connected_at: 1,
            auth_method: Some("pair_code".to_string()),
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: Some(TRANSPORT_CONTEXT_VERSION),
            caller_ephemeral_pub: Some("caller-epk".to_string()),
            client_ephemeral_pub: Some("client-epk".to_string()),
            shared_secret_encrypted: Some(shared_enc),
            grant_session_token: Some(session_enc),
            grant_session_expires_at: Some("2099-01-01T00:00:00Z".to_string()),
            caller_long_term_fp: Some(caller_fp.clone()),
            peer_binding_fp: None,
            client_long_term_fp: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        };
        let grant = local_grant_from_saved_session(&conn).expect("local grant");
        let transport = merge_transport_context(&conn, &grant).expect("transport");

        // Dynamic /calls/open handler captures caller_call_nonce so /events can encrypt matching exit_encrypted.
        let captured_nonce = Arc::new(std::sync::Mutex::new(String::new()));
        let nonce_for_open = Arc::clone(&captured_nonce);
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v5/remote-invoke/calls/open"))
            .respond_with(move |req: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).expect("open body");
                // F-02: masked_args_json must never be sent.
                assert!(body["command_summary"].get("masked_args_json").is_none());
                *nonce_for_open.lock().unwrap() =
                    body["call_id"].as_str().unwrap_or_default().to_string();
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": { "call_id": "relay-call-open-1", "relay_token": "rtok-open-1" }
                }))
            })
            .mount(&mock_server)
            .await;

        let nonce_for_events = Arc::clone(&captured_nonce);
        let transport_for_events = transport.clone();
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/v4/remote-invoke/calls/relay-call-open-1/events",
            ))
            .respond_with(move |_req: &wiremock::Request| {
                let call_nonce = nonce_for_events.lock().unwrap().clone();
                let exit_key = derive_call_subkey_v3(
                    &transport_for_events.shared_secret,
                    "relay-call-open-1",
                    &call_nonce,
                    &transport_for_events.caller_ephemeral_pub,
                    &transport_for_events.client_ephemeral_pub,
                    &transport_for_events.caller_long_term_fp,
                    &transport_for_events.peer_binding_fp,
                    CallSubkeyPurpose::ClientToCallerExit,
                )
                .expect("exit key");
                let exit_aad = build_call_frame_aad_v3(
                    "relay-call-open-1",
                    0,
                    FrameDirection::ClientToCaller,
                    "exit",
                );
                let exit_enc = encrypt_call_payload_v3(
                    &EncryptedExitPayload {
                        exit_code: 0,
                        duration_ms: Some(12),
                        stderr: None,
                        total_frames: Some(0),
                        stdout_sha256: Some(sha256_hex(b"")),
                        stderr_sha256: None,
                        stdout_digest: None,
                        stderr_digest: None,
                    },
                    &exit_key,
                    &exit_aad,
                )
                .expect("enc exit");
                let sse = format!(
                    "event: exit\ndata: {}\n\n",
                    serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_enc })
                );
                wiremock::ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
            })
            .mount(&mock_server)
            .await;

        let caller = CallerRelayClient::new(&mock_server.uri());
        let cmd = BuiltRemoteCommand {
            kind: CommandKind::QueryReadonly,
            label: "status".to_string(),
            command: Some("status".to_string()),
            args_json: Some(r#"{"secret":"do-not-leak"}"#.to_string()),
            query: None,
            shell_exec: None,
            render: RemoteRenderMode::Capture,
            streaming_prefs: None,
        };
        let connections = vec![conn.clone()];
        let res = open_and_wait_remote_command(
            &caller,
            &conn,
            &grant,
            &caller_identity,
            &transport,
            &cmd,
            5,
        )
        .await
        .expect("open_and_wait_remote_command should succeed");
        assert_eq!(res.exit_code, 0);

        // Exercise handle_remote_job_command (Watch + Status) with a cached RemoteJobRecord.
        let job_call_id = "relay-job-call-1";
        let job_nonce = "job-call-nonce-00000000001";
        remember_remote_job(RemoteJobRecord {
            call_id: job_call_id.to_string(),
            relay_url: mock_server.uri(),
            relay_token_encrypted: encrypt_local_secret(b"job-rtok").expect("enc rtok"),
            client_instance_id: Some(conn.client_instance_id.clone()),
            device_name: Some("dev".to_string()),
            command_preview: Some("shell.exec".to_string()),
            status: "running".to_string(),
            exit_code: None,
            call_nonce: Some(job_nonce.to_string()),
            created_at: 1,
            updated_at: 1,
        })
        .expect("remember job");

        let job_stream_key = derive_call_subkey_v3(
            &transport.shared_secret,
            job_call_id,
            job_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )
        .expect("stream key");
        let job_done = StreamFrame::Done {
            exit_code: 0,
            total_stdout: 0,
            total_stderr: 0,
            stdout_sha256: sha256_hex(b""),
            stderr_sha256: sha256_hex(b""),
            duration_ms: 3,
            stdout_object: None,
            stderr_object: None,
        };
        let done_aad = build_call_frame_aad_v3(
            job_call_id,
            0,
            FrameDirection::ClientToCaller,
            "stream_done",
        );
        let done_p =
            encrypt_call_payload_v3(&job_done, &job_stream_key, &done_aad).expect("enc done");
        let done_env = AdminEncryptedEnvelope {
            version: done_p.version,
            call_id: job_call_id.to_string(),
            seq: 0,
            direction: FrameDirection::ClientToCaller,
            nonce: done_p.nonce,
            ciphertext: done_p.ciphertext,
            tag: done_p.tag,
            aad: done_p.aad,
        };
        let job_sse = format!(
            "event: stream_frame\ndata: {}\n\n",
            serde_json::json!({ "frame_json": serde_json::to_string(&done_env).unwrap() })
        );
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{job_call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(job_sse, "text/event-stream"),
            )
            .mount(&mock_server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{job_call_id}/status"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": { "status": "completed", "exit_code": 0, "duration_ms": 3 }
                })),
            )
            .mount(&mock_server)
            .await;

        handle_remote_job_command(
            &caller,
            &crate::cli::RemoteJobCommands::Watch {
                call_id: job_call_id.to_string(),
                output_file: None,
                no_verify_digest: false,
            },
            "https://different-default-relay.example.com",
            false,
            &connections,
        )
        .await
        .expect("job watch should succeed");
        handle_remote_job_command(
            &caller,
            &crate::cli::RemoteJobCommands::Status {
                call_id: job_call_id.to_string(),
                wait_ms: 100,
            },
            "https://different-default-relay.example.com",
            false,
            &connections,
        )
        .await
        .expect("job status should succeed");

        // Exercise async_handle_remote_command Job List AND full Status call path via wiremock.
        save_connections(&connections).expect("save local connections");
        async_handle_remote_command(RemoteOptions {
            relay_url: mock_server.uri(),
            client_id: None,
            allow_insecure_http: false,
            action: RemoteCommands::Job {
                action: crate::cli::RemoteJobCommands::List,
            },
        })
        .await
        .expect("async job list should succeed");

        async_handle_remote_command(RemoteOptions {
            relay_url: mock_server.uri(),
            client_id: Some(conn.client_instance_id.clone()),
            allow_insecure_http: false,
            action: RemoteCommands::Conn {
                action: crate::cli::RemoteConnCommands::Status,
            },
        })
        .await
        .expect("async remote status should succeed");

        // Exercise MCP remote_file, remote_exec (foreground + detached), and remote_job (list + status + invalid) over wiremock
        let mcp_opts = RemoteOptions {
            relay_url: mock_server.uri(),
            client_id: Some(conn.client_instance_id.clone()),
            allow_insecure_http: true,
            action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
                Box::default(),
            )),
        };
        let mcp_job_list =
            execute_remote_job_json(&mcp_opts, &serde_json::json!({ "action": "list" }))
                .await
                .expect("mcp remote_job list");
        assert!(mcp_job_list["jobs"].is_array());

        let mcp_job_status = execute_remote_job_json(
            &mcp_opts,
            &serde_json::json!({ "action": "status", "call_id": job_call_id, "wait_ms": 50 }),
        )
        .await
        .expect("mcp remote_job status");
        assert_eq!(mcp_job_status["status"], "exited");
        assert_eq!(mcp_job_status["exit_code"], 0);

        assert!(
            execute_remote_job_json(&mcp_opts, &serde_json::json!({ "action": "status" }))
                .await
                .is_err()
        );
        assert!(
            execute_remote_job_json(&mcp_opts, &serde_json::json!({ "action": "bogus" }))
                .await
                .is_err()
        );

        // Use a dedicated wiremock server for MCP remote_exec (detached + foreground) and remote_file
        let mcp_mock = wiremock::MockServer::start().await;
        let mut mcp_conn = conn.clone();
        mcp_conn.relay_url = mcp_mock.uri();
        mcp_conn.client_instance_id = "inst-mcp-e2e-1".to_string();
        let mut all_conns = connections.clone();
        all_conns.push(mcp_conn.clone());
        save_connections(&all_conns).expect("save mcp connection");
        let mcp_opts_isolated = RemoteOptions {
            relay_url: mcp_mock.uri(),
            client_id: Some(mcp_conn.client_instance_id.clone()),
            allow_insecure_http: true,
            action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
                Box::default(),
            )),
        };

        let mcp_call_id = "mcp-call-e2e-1";
        let mcp_relay_token = "mcp-relay-tok-1";
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v5/remote-invoke/calls/open"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": { "call_id": mcp_call_id, "relay_token": mcp_relay_token }
                })),
            )
            .mount(&mcp_mock)
            .await;

        let detached_exec = execute_remote_exec_json(
            &mcp_opts_isolated,
            &serde_json::json!({ "program": "echo", "args": ["hi"], "detach": true }),
        )
        .await
        .expect("mcp detached exec");
        assert_eq!(detached_exec["detached"], true);
        assert_eq!(detached_exec["call_id"], mcp_call_id);
        assert_eq!(detached_exec["status"], "running");

        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{mcp_call_id}/status"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0,
                    "data": { "status": "running" }
                })),
            )
            .mount(&mcp_mock)
            .await;
        let running_status = execute_remote_job_json(
            &mcp_opts_isolated,
            &serde_json::json!({ "action": "status", "call_id": mcp_call_id, "wait_ms": 0 }),
        )
        .await
        .expect("mcp running job status");
        assert_eq!(running_status["status"], "running");

        // Verify remote_job logs/watch require call_id and work over capture streaming
        assert!(execute_remote_job_json(
            &mcp_opts_isolated,
            &serde_json::json!({ "action": "logs" })
        )
        .await
        .is_err());
        assert!(execute_remote_job_json(
            &mcp_opts_isolated,
            &serde_json::json!({ "action": "watch" })
        )
        .await
        .is_err());

        let mcp_job_nonce = resolve_remote_job_full(mcp_call_id)
            .expect("job record")
            .call_nonce
            .unwrap_or_else(|| mcp_call_id.to_string());
        let job_stream_transport = merge_transport_context(
            &mcp_conn,
            &local_grant_from_saved_session(&mcp_conn).expect("saved grant"),
        )
        .expect("job transport")
        .with_call_nonce(&mcp_job_nonce);
        let mcp_stream_key = derive_call_subkey_v3(
            &job_stream_transport.shared_secret,
            mcp_call_id,
            &mcp_job_nonce,
            &job_stream_transport.caller_ephemeral_pub,
            &job_stream_transport.client_ephemeral_pub,
            &job_stream_transport.caller_long_term_fp,
            &job_stream_transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )
        .expect("derive mcp stream key");
        let stdout_bytes = b"mcp-job-out\n";
        let mut sse_job_body = String::new();
        for (seq, ftype, frame) in [
            (
                1u64,
                "stream_frame",
                StreamFrame::Stdout {
                    seq: 1,
                    offset: 0,
                    data_b64: base64::engine::general_purpose::STANDARD.encode(stdout_bytes),
                },
            ),
            (
                0u64,
                "stream_done",
                StreamFrame::Done {
                    exit_code: 0,
                    total_stdout: stdout_bytes.len() as u64,
                    total_stderr: 0,
                    stdout_sha256: sha256_hex(stdout_bytes),
                    stderr_sha256: sha256_hex(b""),
                    duration_ms: 12,
                    stdout_object: None,
                    stderr_object: None,
                },
            ),
        ] {
            let aad =
                build_call_frame_aad_v3(mcp_call_id, seq, FrameDirection::ClientToCaller, ftype);
            let p = encrypt_call_payload_v3(&frame, &mcp_stream_key, &aad).expect("enc job frame");
            let env = AdminEncryptedEnvelope {
                version: p.version,
                call_id: mcp_call_id.to_string(),
                seq,
                direction: FrameDirection::ClientToCaller,
                nonce: p.nonce,
                ciphertext: p.ciphertext,
                tag: p.tag,
                aad: p.aad,
            };
            sse_job_body.push_str(&format!(
                "event: stream_frame\ndata: {}\n\n",
                serde_json::json!({ "frame_json": serde_json::to_string(&env).unwrap() })
            ));
        }
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!(
                "/v4/remote-invoke/calls/{mcp_call_id}/events"
            )))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse_job_body),
            )
            .mount(&mcp_mock)
            .await;

        let watch_res = execute_remote_job_json(
            &mcp_opts_isolated,
            &serde_json::json!({ "action": "watch", "call_id": mcp_call_id }),
        )
        .await
        .expect("mcp remote_job watch");
        assert_eq!(watch_res["status"], "exited");
        assert_eq!(watch_res["exit_code"], 0);
        assert_eq!(watch_res["stdout"], "mcp-job-out\n");

        let logs_res = execute_remote_job_json(
            &mcp_opts_isolated,
            &serde_json::json!({ "action": "logs", "call_id": mcp_call_id }),
        )
        .await
        .expect("mcp remote_job logs");
        assert_eq!(logs_res["status"], "exited");
        assert_eq!(logs_res["stdout"], "mcp-job-out\n");

        save_connections(&connections).expect("restore connections");

        let file_res = execute_remote_file_json(
            &mcp_opts,
            &serde_json::json!({ "action": "list", "path": "." }),
        )
        .await
        .expect("mcp remote_file list");
        assert!(file_res.is_object());

        let exec_res =
            execute_remote_exec_json(&mcp_opts, &serde_json::json!({ "program": "pwd" }))
                .await
                .expect("mcp remote_exec fg");
        assert_eq!(exec_res["exit_code"], 0);
        assert_eq!(exec_res["cancelled"], false);

        // Cover format_remote_file_mcp_result edge branches (cancelled, non-zero exit, empty, plain text)
        assert!(format_remote_file_mcp_result(
            "file.read",
            &CallResult {
                exit_code: 0,
                stdout: None,
                stderr: None,
                duration_ms: Some(1),
                cancelled: true
            }
        )
        .is_err());
        assert!(format_remote_file_mcp_result(
            "file.read",
            &CallResult {
                exit_code: 1,
                stdout: None,
                stderr: Some("denied".into()),
                duration_ms: Some(1),
                cancelled: false
            }
        )
        .is_err());
        assert_eq!(
            format_remote_file_mcp_result(
                "file.mkdir",
                &CallResult {
                    exit_code: 0,
                    stdout: Some("".into()),
                    stderr: None,
                    duration_ms: Some(1),
                    cancelled: false
                }
            )
            .unwrap()["ok"],
            true
        );
        assert_eq!(
            format_remote_file_mcp_result(
                "file.read",
                &CallResult {
                    exit_code: 0,
                    stdout: Some("plain text".into()),
                    stderr: None,
                    duration_ms: Some(1),
                    cancelled: false
                }
            )
            .unwrap()["output"],
            "plain text"
        );

        // Exercise streaming Reconnect & Error encrypted StreamFrames + idle/grace timeouts.
        let make_stream_sse = |seq: u64, frame_type: &str, frame: &StreamFrame| {
            let aad = build_call_frame_aad_v3(
                job_call_id,
                seq,
                FrameDirection::ClientToCaller,
                frame_type,
            );
            let p = encrypt_call_payload_v3(frame, &job_stream_key, &aad).expect("enc sf");
            let env = AdminEncryptedEnvelope {
                version: p.version,
                call_id: job_call_id.to_string(),
                seq,
                direction: FrameDirection::ClientToCaller,
                nonce: p.nonce,
                ciphertext: p.ciphertext,
                tag: p.tag,
                aad: p.aad,
            };
            format!(
                "event: stream_frame\ndata: {}\n\n",
                serde_json::json!({ "frame_json": serde_json::to_string(&env).unwrap() })
            )
        };
        let reconnect_sse = make_stream_sse(
            1,
            "stream_frame",
            &StreamFrame::Reconnect {
                reason: "rotate".to_string(),
                stdout_offset: 0,
                stderr_offset: 0,
            },
        );
        let error_sse = make_stream_sse(
            1,
            "stream_frame",
            &StreamFrame::Error {
                code: "E_TEST".to_string(),
                message: "boom".to_string(),
            },
        );
        let job_transport = transport.with_call_nonce(job_nonce);
        for (sse, expect_reconnect) in [(reconnect_sse, true), (error_sse, false)] {
            let srv = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path(format!(
                    "/v4/remote-invoke/calls/{job_call_id}/events"
                )))
                .respond_with(
                    wiremock::ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"),
                )
                .mount(&srv)
                .await;
            let mut o = Vec::new();
            let mut e = Vec::new();
            let mut st = CallerStreamState::new(&mut o, &mut e, true);
            let out = CallerRelayClient::new(&srv.uri())
                .subscribe_call_events_streaming(
                    job_call_id,
                    "tok",
                    &job_transport,
                    &mut st,
                    None,
                    5,
                )
                .await
                .expect("stream outcome");
            if expect_reconnect {
                assert!(matches!(
                    out,
                    StreamingSubscriptionOutcome::ReconnectNeeded { .. }
                ));
            } else {
                assert!(matches!(
                    out,
                    StreamingSubscriptionOutcome::ErrorFrame { .. }
                ));
            }
        }

        // Idle timeout before authenticated exit_encrypted MUST fail closed.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind silent sse");
        let addr = listener.local_addr().expect("addr");
        let silent_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\nevent: ping\ndata: {}\n\n",
                    )
                    .await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
        let timeout_err = CallerRelayClient::new(&format!("http://{addr}"))
            .subscribe_call_events(
                job_call_id,
                "tok",
                &job_transport,
                &RemoteRenderMode::Capture,
                1,
            )
            .await
            .expect_err("idle timeout before exit_encrypted must fail closed");
        assert!(timeout_err.to_string().contains("idle timeout"));
        silent_task.abort();

        // Grace timeout after authenticated exit_encrypted with missing frame MUST fail closed.
        let exit_missing = make_exit_for_grace(&job_transport, job_call_id);
        let grace_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind grace sse");
        let grace_addr = grace_listener.local_addr().expect("grace addr");
        let grace_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = grace_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let sse = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\nevent: exit\ndata: {}\n\n",
                    serde_json::json!({ "exit_code": 0, "exit_encrypted": exit_missing })
                );
                let _ = sock.write_all(sse.as_bytes()).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        let grace_err = CallerRelayClient::new(&format!("http://{grace_addr}"))
            .subscribe_call_events(
                job_call_id,
                "tok",
                &job_transport,
                &RemoteRenderMode::Capture,
                5,
            )
            .await
            .expect_err("grace timeout with missing frames must fail closed");
        assert!(grace_err.to_string().contains("truncated"));
        grace_task.abort();

        // Cover empty/uppercase command preview guard & empty write_exit_stderr early return.
        assert!(!is_safe_coarse_command_preview(""));
        assert!(!is_safe_coarse_command_preview("BadPreview"));
        let mut o = Vec::new();
        let mut e = Vec::new();
        let mut st = CallerStreamState::new(&mut o, &mut e, true);
        st.write_exit_stderr("").expect("empty stderr noop");

        // Legacy E2EE v2 LocalConnection must fail fast with actionable upgrade error.
        let mut legacy_conn = conn.clone();
        legacy_conn.transport_context_version = Some(2);
        let legacy_err = merge_transport_context(&legacy_conn, &grant)
            .expect_err("legacy transport version v2 must be rejected");
        assert!(legacy_err
            .to_string()
            .contains("legacy E2EE transport version"));
    }

    fn make_exit_for_grace(
        transport: &OpenCallTransportContext,
        call_id: &str,
    ) -> EncryptedPayload {
        let exit_key = derive_call_subkey_v3(
            &transport.shared_secret,
            call_id,
            &transport.caller_call_nonce,
            &transport.caller_ephemeral_pub,
            &transport.client_ephemeral_pub,
            &transport.caller_long_term_fp,
            &transport.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )
        .expect("exit key");
        let exit_aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        encrypt_call_payload_v3(
            &EncryptedExitPayload {
                exit_code: 0,
                duration_ms: Some(1),
                stderr: None,
                total_frames: Some(2),
                stdout_sha256: Some(sha256_hex(b"missing-frames")),
                stderr_sha256: None,
                stdout_digest: None,
                stderr_digest: None,
            },
            &exit_key,
            &exit_aad,
        )
        .expect("enc grace exit")
    }

    #[test]
    fn remote_screenshot_and_pdf_with_output_use_base64_output_render_and_write_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shot_path = dir.path().join("remote_shot.png");
        let shot_path_str = shot_path.to_string_lossy().to_string();

        let comp_cmd = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Computer(Box::new(
                crate::commands::remote_automation::RemoteComputerArgs {
                    local: false,
                    action: crate::commands::remote_automation::RemoteComputerAction::Screenshot(
                        Box::new(crate::commands::remote_automation::ComputerScreenshotArgs {
                            window_id: None,
                            app: None,
                            display_index: Some(1),
                            all_displays: false,
                            format: Some("png".into()),
                            region: None,
                            max_width: None,
                            output: Some(shot_path_str.clone()),
                        }),
                    ),
                },
            )),
        ));
        assert!(!should_stream_remote_render(&comp_cmd.render));
        assert!(matches!(
            comp_cmd.render,
            RemoteRenderMode::Base64Output {
                kind: "screenshot",
                ..
            }
        ));

        let payload = serde_json::json!({
            "mime_type": "image/png",
            "data_base64": "iVBORw0KGgo=",
            "width": 100,
            "height": 80,
        })
        .to_string();
        render_remote_base64_output(&payload, &shot_path_str, "screenshot")
            .expect("write remote screenshot output");
        assert_eq!(
            std::fs::read(&shot_path).expect("read written screenshot"),
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );

        let browser_cmd = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Browser(Box::new(
                crate::commands::remote_automation::RemoteBrowserArgs {
                    local: false,
                    endpoint: None,
                    action: crate::commands::remote_automation::RemoteBrowserAction::Screenshot(
                        Box::new(crate::commands::remote_automation::BrowserScreenshotArgs {
                            tab_id: None,
                            full_page: false,
                            region: None,
                            max_width: None,
                            output: Some(shot_path_str.clone()),
                        }),
                    ),
                },
            )),
        ));
        assert!(matches!(
            browser_cmd.render,
            RemoteRenderMode::Base64Output {
                kind: "screenshot",
                ..
            }
        ));

        let pdf_cmd = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Browser(Box::new(
                crate::commands::remote_automation::RemoteBrowserArgs {
                    local: false,
                    endpoint: None,
                    action: crate::commands::remote_automation::RemoteBrowserAction::PrintPdf(
                        Box::new(crate::commands::remote_automation::BrowserPrintPdfArgs {
                            landscape: false,
                            no_background: false,
                            paper_width: None,
                            paper_height: None,
                            output: Some(dir.path().join("page.pdf").to_string_lossy().to_string()),
                            tab_id: None,
                        }),
                    ),
                },
            )),
        ));
        assert!(matches!(
            pdf_cmd.render,
            RemoteRenderMode::Base64Output { kind: "PDF", .. }
        ));

        let comp_raw = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Computer(Box::new(
                crate::commands::remote_automation::RemoteComputerArgs {
                    local: false,
                    action: crate::commands::remote_automation::RemoteComputerAction::Screenshot(
                        Box::new(crate::commands::remote_automation::ComputerScreenshotArgs {
                            window_id: None,
                            app: None,
                            display_index: None,
                            all_displays: false,
                            format: None,
                            region: None,
                            max_width: None,
                            output: None,
                        }),
                    ),
                },
            )),
        ));
        assert!(matches!(comp_raw.render, RemoteRenderMode::Raw));

        let comp_status = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Computer(Box::new(
                crate::commands::remote_automation::RemoteComputerArgs {
                    local: false,
                    action: crate::commands::remote_automation::RemoteComputerAction::Status {
                        verbose: false,
                    },
                },
            )),
        ));
        assert!(matches!(comp_status.render, RemoteRenderMode::Raw));

        let browser_raw = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Browser(Box::new(
                crate::commands::remote_automation::RemoteBrowserArgs {
                    local: false,
                    endpoint: None,
                    action: crate::commands::remote_automation::RemoteBrowserAction::Screenshot(
                        Box::new(crate::commands::remote_automation::BrowserScreenshotArgs {
                            tab_id: None,
                            full_page: false,
                            region: None,
                            max_width: None,
                            output: None,
                        }),
                    ),
                },
            )),
        ));
        assert!(matches!(browser_raw.render, RemoteRenderMode::Raw));

        let pdf_raw = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Browser(Box::new(
                crate::commands::remote_automation::RemoteBrowserArgs {
                    local: false,
                    endpoint: None,
                    action: crate::commands::remote_automation::RemoteBrowserAction::PrintPdf(
                        Box::new(crate::commands::remote_automation::BrowserPrintPdfArgs {
                            landscape: false,
                            no_background: false,
                            paper_width: None,
                            paper_height: None,
                            output: None,
                            tab_id: None,
                        }),
                    ),
                },
            )),
        ));
        assert!(matches!(pdf_raw.render, RemoteRenderMode::Raw));

        let browser_tabs = build_remote_command(&RemoteCommands::Automation(
            crate::cli::RemoteAutomationCommands::Browser(Box::new(
                crate::commands::remote_automation::RemoteBrowserArgs {
                    local: false,
                    endpoint: None,
                    action: crate::commands::remote_automation::RemoteBrowserAction::Tabs {
                        claimed_only: false,
                    },
                },
            )),
        ));
        assert!(matches!(browser_tabs.render, RemoteRenderMode::Raw));

        let ok_call = CallResult {
            exit_code: 0,
            stdout: Some(payload),
            stderr: None,
            duration_ms: Some(0),
            cancelled: false,
        };
        print_remote_result(&comp_cmd, &ok_call);
        let bad_call = CallResult {
            exit_code: 0,
            stdout: Some("not-json".to_string()),
            stderr: None,
            duration_ms: Some(0),
            cancelled: false,
        };
        print_remote_result(&comp_cmd, &bad_call);
        print_remote_result(&comp_raw, &bad_call);

        let mut file_json_cmd = comp_raw;
        file_json_cmd.render = RemoteRenderMode::File {
            op: RemoteFileOp::Read,
            json: true,
        };
        print_remote_result(
            &file_json_cmd,
            &CallResult {
                exit_code: 0,
                stdout: Some("{\"ok\":true}\n".to_string()),
                stderr: None,
                duration_ms: Some(0),
                cancelled: false,
            },
        );
        print_remote_result(
            &file_json_cmd,
            &CallResult {
                exit_code: 0,
                stdout: Some("{\"ok\":true}".to_string()),
                stderr: None,
                duration_ms: Some(0),
                cancelled: false,
            },
        );
    }

    #[test]
    fn mcp_remote_file_exec_builders_and_device_scopes_work() {
        // Cover all remote_file MCP actions including scratch-dir and wire translations
        for (action, expected_op) in [
            ("read", "file.read"),
            ("read_many", "file.read_many"),
            ("scratch-dir", "file.mkdir"),
            ("list", "file.list"),
            ("stat", "file.stat"),
            ("glob", "file.glob"),
            ("find", "file.search"),
            ("hash", "file.hash"),
            ("outline", "file.outline"),
            ("write", "file.write"),
            ("edit", "file.edit"),
            ("mkdir", "file.mkdir"),
            ("move", "file.move"),
            ("delete", "file.delete"),
            ("patch", "file.apply_patch"),
        ] {
            let cmd = build_remote_file_mcp_command(&serde_json::json!({
                "action": action,
                "path": "Cargo.toml",
                "device": "mac-mini"
            }))
            .expect(action);
            assert_eq!(cmd.kind, CommandKind::File);
            assert_eq!(cmd.command.as_deref(), Some(expected_op));
            assert!(matches!(cmd.render, RemoteRenderMode::Capture));
            let payload: Value = serde_json::from_str(cmd.args_json.as_deref().unwrap()).unwrap();
            assert!(payload.get("action").is_none());
            assert!(payload.get("device").is_none());
            assert_eq!(payload["path"], "Cargo.toml");
        }
        assert!(build_remote_file_mcp_command(&serde_json::json!({})).is_err());
        assert!(build_remote_file_mcp_command(&serde_json::json!({ "action": "bogus" })).is_err());

        // Cover remote_exec MCP builder (argv, shell_text, detach, error)
        let (argv_cmd, detach) = build_remote_exec_mcp_command(&serde_json::json!({
            "program": "git",
            "args": ["status", "--short"],
            "cwd": "/repo",
            "env": { "RUST_LOG": "info" },
            "timeout_ms": 5000
        }))
        .expect("argv exec");
        assert!(!detach);
        assert_eq!(argv_cmd.kind, CommandKind::ShellExec);
        assert!(matches!(argv_cmd.render, RemoteRenderMode::Capture));
        let se = argv_cmd.shell_exec.as_ref().unwrap();
        assert_eq!(se.exec_mode, "argv_exec");
        assert_eq!(
            se.argv.as_deref(),
            Some(
                &[
                    "git".to_string(),
                    "status".to_string(),
                    "--short".to_string()
                ][..]
            )
        );
        assert_eq!(se.cwd.as_deref(), Some("/repo"));
        assert_eq!(se.timeout_ms, Some(5000));

        let (shell_cmd, detach2) = build_remote_exec_mcp_command(&serde_json::json!({
            "shell_text": "cargo build --release",
            "login": true,
            "detach": true
        }))
        .expect("shell exec");
        assert!(detach2);
        let se2 = shell_cmd.shell_exec.as_ref().unwrap();
        assert_eq!(se2.exec_mode, "shell_text");
        assert_eq!(se2.command_text.as_deref(), Some("cargo build --release"));
        assert!(se2.login);

        let (argv_list_cmd, _) = build_remote_exec_mcp_command(&serde_json::json!({
            "argv": ["uname", "-a"]
        }))
        .expect("argv list");
        assert_eq!(
            argv_list_cmd.shell_exec.as_ref().unwrap().argv.as_deref(),
            Some(&["uname".to_string(), "-a".to_string()][..])
        );

        assert!(build_remote_exec_mcp_command(&serde_json::json!({})).is_err());

        // Cover grant summary scope persistence and scopes JSON output
        let mut conn = LocalConnection {
            client_instance_id: "inst-scope-1".to_string(),
            device_name: "mac-studio".to_string(),
            platform: "macos".to_string(),
            relay_url: "https://relay.example.test".to_string(),
            grant_id: "g-1".to_string(),
            grant_mode: "permanent".to_string(),
            caller_fingerprint: "fp-1".to_string(),
            connected_at: 1,
            auth_method: None,
            ssh_key_fingerprint: None,
            ssh_key_source: None,
            device_code: None,
            transport_context_version: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            shared_secret_encrypted: None,
            grant_session_token: None,
            grant_session_expires_at: None,
            caller_long_term_fp: None,
            peer_binding_fp: None,
            client_long_term_fp: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
        };
        let summary = GrantSummary {
            scope: Some("remote_shell_exec".to_string()),
            mode: Some("permanent".to_string()),
            file_access: Some("read_write".to_string()),
            computer_use: Some("control".to_string()),
            browser_use: Some("observe".to_string()),
            client_ephemeral_pub: None,
            client_long_term_pubkey: None,
            client_ephemeral_sig: None,
        };
        assert!(conn_missing_scopes(&conn));
        apply_grant_summary_scopes(&mut conn, &summary);
        assert!(!conn_missing_scopes(&conn));
        let scopes = remote_device_scopes_json(&conn, None);
        assert_eq!(scopes["grant_scope"], "remote_shell_exec");
        assert_eq!(scopes["file_access"], "read_write");
        assert_eq!(scopes["computer_use"], "control");
        assert_eq!(scopes["browser_use"], "observe");

        // Verify remote_file wire-protocol translations (write -> content_b64, scratch-dir, move, patch, mkdir, find)
        let write_cmd = build_remote_file_mcp_command(&serde_json::json!({
            "action": "write",
            "path": "demo.txt",
            "content": "hello",
            "allow_overwrite": true,
            "create_parents": true
        }))
        .unwrap();
        let write_payload: Value =
            serde_json::from_str(write_cmd.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(write_payload["content_b64"], "aGVsbG8=");
        assert!(write_payload.get("content").is_none());
        assert_eq!(write_payload["allow_overwrite"], true);

        let scratch_cmd = build_remote_file_mcp_command(&serde_json::json!({
            "action": "scratch-dir",
            "cwd": "/repo",
            "name": "tmp-work"
        }))
        .unwrap();
        assert_eq!(scratch_cmd.command.as_deref(), Some("file.mkdir"));
        let scratch_payload: Value =
            serde_json::from_str(scratch_cmd.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(scratch_payload["path"], "tmp-work");
        assert_eq!(scratch_payload["parents"], true);
        assert_eq!(scratch_payload["cwd"], "/repo");

        let move_cmd = build_remote_file_mcp_command(&serde_json::json!({
            "action": "move",
            "from": "a.txt",
            "to": "b.txt"
        }))
        .unwrap();
        let move_payload: Value =
            serde_json::from_str(move_cmd.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(move_payload["path"], "a.txt");
        assert_eq!(move_payload["to_path"], "b.txt");
        assert!(move_payload.get("from").is_none());
        assert!(move_payload.get("to").is_none());

        let patch_cmd = build_remote_file_mcp_command(&serde_json::json!({
            "action": "patch",
            "patch": "--- a
+++ b
"
        }))
        .unwrap();
        let patch_payload: Value =
            serde_json::from_str(patch_cmd.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            patch_payload["patch_text"],
            "--- a
+++ b
"
        );
        assert!(patch_payload.get("patch").is_none());

        let mkdir_cmd = build_remote_file_mcp_command(&serde_json::json!({
            "action": "mkdir",
            "path": "a/b",
            "create_parents": true
        }))
        .unwrap();
        let mkdir_payload: Value =
            serde_json::from_str(mkdir_cmd.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(mkdir_payload["parents"], true);
        assert!(mkdir_payload.get("create_parents").is_none());

        let find_cmd = build_remote_file_mcp_command(&serde_json::json!({
            "action": "find",
            "pattern": "TODO"
        }))
        .unwrap();
        let find_payload: Value =
            serde_json::from_str(find_cmd.args_json.as_deref().unwrap()).unwrap();
        assert_eq!(find_payload["patterns"], serde_json::json!(["TODO"]));

        // Verify 401 grant_session_token message detection covers live relay wording
        let relay_401 = BifrostError::Network(
            r#"open_call failed with status 401 Unauthorized: {"code":401,"message":"invalid or expired grant_session_token","data":null}"#
                .to_string(),
        );
        assert!(is_grant_session_token_invalid_error(&relay_401));
    }

    #[test]
    fn relay_admin_session_helpers_cover_command_build_and_result_parsing() {
        assert!(!has_paired_connection(""));
        assert!(!has_paired_connection("   "));
        assert!(!has_paired_connection("nonexistent-device-xyz-999"));

        let req = bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyRequest {
            method: "GET".to_string(),
            path: "/_bifrost/api/status".to_string(),
            headers: vec![("X-A".to_string(), "1".to_string())],
            body_base64: None,
            timeout_ms: Some(2_000),
        };
        let (cmd, timeout_secs) = build_admin_http_remote_command(&req).unwrap();
        assert_eq!(cmd.label, "admin.http");
        assert_eq!(cmd.command.as_deref(), Some("admin.http"));
        assert_eq!(timeout_secs, 5);

        let default_req = bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyRequest {
            method: "GET".to_string(),
            path: "/_bifrost/api/status".to_string(),
            headers: vec![],
            body_base64: None,
            timeout_ms: None,
        };
        let (_cmd2, default_timeout) = build_admin_http_remote_command(&default_req).unwrap();
        assert_eq!(default_timeout, CALL_EVENT_TIMEOUT_SECS);

        let ok_resp = bifrost_admin::remote_invoke::admin_http_proxy::AdminHttpProxyResponse {
            status: 200,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body_base64: "e30=".to_string(),
            truncated: false,
        };
        let parsed = parse_admin_http_remote_result(CallResult {
            exit_code: 0,
            stdout: Some(serde_json::to_string(&ok_resp).unwrap()),
            stderr: None,
            duration_ms: Some(10),
            cancelled: false,
        })
        .unwrap();
        assert_eq!(parsed.status, 200);

        assert!(parse_admin_http_remote_result(CallResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
            duration_ms: None,
            cancelled: true,
        })
        .unwrap_err()
        .to_string()
        .contains("cancelled"));

        assert!(parse_admin_http_remote_result(CallResult {
            exit_code: 2,
            stdout: None,
            stderr: Some("boom stderr".to_string()),
            duration_ms: None,
            cancelled: false,
        })
        .unwrap_err()
        .to_string()
        .contains("boom stderr"));

        assert!(parse_admin_http_remote_result(CallResult {
            exit_code: 3,
            stdout: Some("boom stdout".to_string()),
            stderr: Some("  ".to_string()),
            duration_ms: None,
            cancelled: false,
        })
        .unwrap_err()
        .to_string()
        .contains("boom stdout"));

        assert!(parse_admin_http_remote_result(CallResult {
            exit_code: 4,
            stdout: None,
            stderr: None,
            duration_ms: None,
            cancelled: false,
        })
        .unwrap_err()
        .to_string()
        .contains("remote admin.http failed"));

        assert!(parse_admin_http_remote_result(CallResult {
            exit_code: 0,
            stdout: Some("not-json".to_string()),
            stderr: None,
            duration_ms: None,
            cancelled: false,
        })
        .unwrap_err()
        .to_string()
        .contains("invalid response JSON"));
    }
}

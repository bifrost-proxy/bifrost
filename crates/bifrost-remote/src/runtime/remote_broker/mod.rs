use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use bifrost_core::BifrostError;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};

use crate::host::RemoteHostContext;
use crate::types::{
    scope_allows_command_with_automation, GrantInfo, GrantStatus, RemoteCommand,
    RemoteInvokeResponse,
};
use crate::{GrantInfoStore, RemoteInvokeExecutor};

use super::remote_execution::RemoteExecutionEnvelope;

pub(crate) const BROKER_ADDR_ENV: &str = "BIFROST_REMOTE_EXECUTION_BROKER_ADDR";
pub(crate) const BROKER_TOKEN_ENV: &str = "BIFROST_REMOTE_EXECUTION_BROKER_TOKEN";
const BROKER_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const BROKER_STDIN_CHUNK_BYTES: usize = 64 * 1024;
const BROKER_MAX_CONNECTIONS: usize = 32;
const BROKER_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

static SERVER: OnceLock<tokio::sync::Mutex<Option<BrokerServer>>> = OnceLock::new();
static RUNTIME_STATE: OnceLock<parking_lot::RwLock<Option<BrokerRuntimeState>>> = OnceLock::new();

#[derive(Clone)]
struct BrokerRuntimeState {
    host: RemoteHostContext,
    admin_host: String,
    admin_port: u16,
}

#[derive(Debug, Clone)]
pub(crate) struct BrokerEndpoint {
    pub addr: String,
    capabilities: Arc<parking_lot::RwLock<RelayCapabilities>>,
}

#[derive(Debug, Default)]
struct RelayCapabilities {
    relay_by_token: HashMap<String, String>,
    token_by_relay: HashMap<String, String>,
}

impl BrokerEndpoint {
    fn issue_relay_token(&self, relay_url: &str) -> String {
        let token = uuid::Uuid::new_v4().to_string();
        let mut capabilities = self.capabilities.write();
        if let Some(previous) = capabilities
            .token_by_relay
            .insert(relay_url.to_string(), token.clone())
        {
            capabilities.relay_by_token.remove(&previous);
        }
        capabilities
            .relay_by_token
            .insert(token.clone(), relay_url.to_string());
        token
    }

    #[cfg(test)]
    pub(crate) fn for_test(addr: &str, relay_url: &str, token: &str) -> Self {
        let mut capabilities = RelayCapabilities::default();
        capabilities
            .relay_by_token
            .insert(token.to_string(), relay_url.to_string());
        capabilities
            .token_by_relay
            .insert(relay_url.to_string(), token.to_string());
        Self {
            addr: addr.to_string(),
            capabilities: Arc::new(parking_lot::RwLock::new(capabilities)),
        }
    }
}

struct BrokerServer {
    endpoint: BrokerEndpoint,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BrokerRequest {
    Start {
        token: String,
        envelope: Box<RemoteExecutionEnvelope>,
    },
    Stdin {
        data_base64: String,
    },
    StdinClose,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BrokerResponse {
    Stdout { data_base64: String },
    Result { response: RemoteInvokeResponse },
    Error { error: String },
}

async fn forward_stdout_chunk(
    sender: &mpsc::Sender<Vec<u8>>,
    chunk: Vec<u8>,
) -> bifrost_core::Result<()> {
    sender.send(chunk).await.map_err(|_| {
        bifrost_core::BifrostError::Config(
            "Remote Execution broker stdout consumer closed".to_string(),
        )
    })
}

pub(crate) async fn ensure_main_broker(
    host: RemoteHostContext,
    admin_host: String,
    admin_port: u16,
) -> Result<BrokerEndpoint, String> {
    *runtime_state().write() = Some(BrokerRuntimeState {
        host,
        admin_host,
        admin_port,
    });
    let mut server = broker_server().lock().await;
    if let Some(existing) = server.as_ref() {
        if !existing.task.is_finished() {
            return Ok(existing.endpoint.clone());
        }
    }
    if let Some(stale) = server.take() {
        stale.task.abort();
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| format!("bind Remote Execution main broker: {error}"))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("read Remote Execution broker address: {error}"))?
        .to_string();
    let endpoint = BrokerEndpoint {
        addr,
        capabilities: Arc::new(parking_lot::RwLock::new(RelayCapabilities::default())),
    };
    let endpoint_for_task = endpoint.clone();
    let connections = Arc::new(Semaphore::new(BROKER_MAX_CONNECTIONS));
    let task = tokio::spawn(async move {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(error = %error, "Remote Execution broker accept failed");
                    break;
                }
            };
            if !peer.ip().is_loopback() {
                tracing::warn!(peer = %peer, "rejected non-loopback Remote Execution broker peer");
                continue;
            }
            let permit = match connections.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    tracing::warn!("Remote Execution broker connection limit reached");
                    continue;
                }
            };
            let capabilities = endpoint_for_task.capabilities.clone();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(error) = serve_connection(stream, &capabilities).await {
                    tracing::debug!(error = %error, "Remote Execution broker connection closed");
                }
            });
        }
    });
    *server = Some(BrokerServer {
        endpoint: endpoint.clone(),
        task,
    });
    Ok(endpoint)
}

fn broker_server() -> &'static tokio::sync::Mutex<Option<BrokerServer>> {
    SERVER.get_or_init(|| tokio::sync::Mutex::new(None))
}

pub(crate) fn configure_worker_env(
    spec: &mut bifrost_worker_runtime::WorkerSpawnSpec,
    endpoint: &BrokerEndpoint,
    relay_url: &str,
) {
    let token = endpoint.issue_relay_token(relay_url);
    spec.env
        .insert(BROKER_ADDR_ENV.to_string(), endpoint.addr.clone());
    spec.env.insert(BROKER_TOKEN_ENV.to_string(), token);
}

pub(crate) fn broker_client_configured() -> bool {
    std::env::var(BROKER_ADDR_ENV).is_ok() && std::env::var(BROKER_TOKEN_ENV).is_ok()
}

pub(crate) async fn execute_via_main_broker<F, Fut>(
    command: &RemoteCommand,
    mut stdin_rx: Option<mpsc::Receiver<Vec<u8>>>,
    on_stdout: &mut F,
) -> Result<RemoteInvokeResponse, String>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = bifrost_core::Result<()>>,
{
    let addr = std::env::var(BROKER_ADDR_ENV)
        .map_err(|_| format!("{BROKER_ADDR_ENV} is required in Remote Invoke worker"))?;
    let token = std::env::var(BROKER_TOKEN_ENV)
        .map_err(|_| format!("{BROKER_TOKEN_ENV} is required in Remote Invoke worker"))?;
    let mut stream = TcpStream::connect(&addr)
        .await
        .map_err(|error| format!("connect Remote Execution main broker {addr}: {error}"))?;
    write_request(
        &mut stream,
        &BrokerRequest::Start {
            token,
            envelope: Box::new(RemoteExecutionEnvelope::from_command(command)),
        },
    )
    .await?;
    let (read_half, mut write_half) = stream.into_split();
    let stdin_task = tokio::spawn(async move {
        if let Some(receiver) = stdin_rx.as_mut() {
            while let Some(chunk) = receiver.recv().await {
                for part in chunk.chunks(BROKER_STDIN_CHUNK_BYTES) {
                    write_request(
                        &mut write_half,
                        &BrokerRequest::Stdin {
                            data_base64: base64::engine::general_purpose::STANDARD.encode(part),
                        },
                    )
                    .await?;
                }
            }
        }
        write_request(&mut write_half, &BrokerRequest::StdinClose).await
    });

    let mut reader = BufReader::new(read_half);
    loop {
        let line =
            bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
                .await
                .map_err(|error| format!("read Remote Execution broker response: {error}"))?
                .ok_or_else(|| "Remote Execution broker closed before result".to_string())?;
        let frame: BrokerResponse = serde_json::from_str(&line)
            .map_err(|error| format!("parse Remote Execution broker response: {error}"))?;
        match frame {
            BrokerResponse::Stdout { data_base64 } => {
                let chunk = base64::engine::general_purpose::STANDARD
                    .decode(data_base64)
                    .map_err(|error| format!("decode Remote Execution broker stdout: {error}"))?;
                on_stdout(chunk)
                    .await
                    .map_err(|error| format!("forward Remote Execution broker stdout: {error}"))?;
            }
            BrokerResponse::Result { response } => {
                stdin_task.abort();
                return Ok(response);
            }
            BrokerResponse::Error { error } => {
                stdin_task.abort();
                return Err(error);
            }
        }
    }
}

async fn serve_connection(
    stream: TcpStream,
    capabilities: &parking_lot::RwLock<RelayCapabilities>,
) -> Result<(), String> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let start_line =
        bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES)
            .await
            .map_err(|error| format!("read Remote Execution broker start: {error}"))?
            .ok_or_else(|| "Remote Execution broker peer closed before start".to_string())?;
    let start: BrokerRequest = serde_json::from_str(&start_line)
        .map_err(|error| format!("parse Remote Execution broker start: {error}"))?;
    let BrokerRequest::Start { token, envelope } = start else {
        return Err("Remote Execution broker requires start as first frame".to_string());
    };
    let relay_url = capabilities.read().relay_by_token.get(&token).cloned();
    let Some(relay_url) = relay_url else {
        write_terminal_response(
            &mut reader,
            &mut write_half,
            &BrokerResponse::Error {
                error: "invalid Remote Execution broker capability token".to_string(),
            },
        )
        .await?;
        return Ok(());
    };

    let runtime = runtime_state()
        .read()
        .clone()
        .ok_or_else(|| "Remote Execution broker runtime is not configured".to_string())?;
    let command = match reauthorize_intent(&relay_url, *envelope, &runtime) {
        Ok(command) => command,
        Err(error) => {
            write_terminal_response(
                &mut reader,
                &mut write_half,
                &BrokerResponse::Error { error },
            )
            .await?;
            return Ok(());
        }
    };

    let (stdin_tx, stdin_rx) = mpsc::channel::<Vec<u8>>(32);
    let mut stdin_tx = Some(stdin_tx);
    let (stdout_tx, mut stdout_rx) = mpsc::channel::<Vec<u8>>(64);
    let runtime_for_exec = runtime.clone();
    let mut execution = Box::pin(tokio::spawn(async move {
        if command.kind == crate::types::CommandKind::ShellExec {
            let mut sink = move |chunk: Vec<u8>| {
                let stdout_tx = stdout_tx.clone();
                async move { forward_stdout_chunk(&stdout_tx, chunk).await }
            };
            super::remote_execution::execute_remote_command(
                &command,
                &runtime_for_exec.admin_host,
                runtime_for_exec.admin_port,
                Some(stdin_rx),
                &mut sink,
            )
            .await
        } else {
            let executor = RemoteInvokeExecutor::new_with_host(
                &runtime_for_exec.admin_host,
                runtime_for_exec.admin_port,
                runtime_for_exec.host,
            );
            let sink = move |chunk: Vec<u8>| {
                let stdout_tx = stdout_tx.clone();
                async move { forward_stdout_chunk(&stdout_tx, chunk).await }
            };
            executor
                .execute_with_stdout_sink(&command, Some(stdin_rx), sink)
                .await
                .map_err(|error| error.to_string())
        }
    }));

    let mut stdin_open = true;
    loop {
        tokio::select! {
            maybe_chunk = stdout_rx.recv() => {
                if let Some(chunk) = maybe_chunk {
                    if let Err(error) = write_response(
                        &mut write_half,
                        &BrokerResponse::Stdout {
                            data_base64: base64::engine::general_purpose::STANDARD.encode(chunk),
                        },
                    ).await {
                        execution.abort();
                        return Err(error);
                    }
                }
            }
            line = bifrost_worker_runtime::read_limited_async_line(&mut reader, BROKER_MAX_FRAME_BYTES), if stdin_open => {
                let line = match line {
                    Ok(line) => line,
                    Err(error) => {
                        execution.abort();
                        return Err(format!("read Remote Execution broker stdin: {error}"));
                    }
                };
                let Some(line) = line else {
                    execution.abort();
                    return Err("Remote Execution broker client disconnected".to_string());
                };
                let request = match serde_json::from_str::<BrokerRequest>(&line) {
                    Ok(request) => request,
                    Err(error) => {
                        execution.abort();
                        return Err(format!("parse Remote Execution broker stdin: {error}"));
                    }
                };
                match request {
                    BrokerRequest::Stdin { data_base64 } => {
                        let bytes = match base64::engine::general_purpose::STANDARD.decode(data_base64) {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                execution.abort();
                                return Err(format!("decode Remote Execution broker stdin: {error}"));
                            }
                        };
                        if bytes.len() > BROKER_STDIN_CHUNK_BYTES {
                            execution.abort();
                            return Err("Remote Execution broker stdin chunk exceeds hard limit".to_string());
                        }
                        let Some(sender) = stdin_tx.as_ref() else {
                            execution.abort();
                            return Err("Remote Execution broker stdin is already closed".to_string());
                        };
                        if sender.send(bytes).await.is_err() {
                            execution.abort();
                            return Err("Remote Execution broker stdin is closed".to_string());
                        }
                    }
                    BrokerRequest::StdinClose => {
                        stdin_open = false;
                        stdin_tx.take();
                    }
                    BrokerRequest::Start { .. } => {
                        execution.abort();
                        return Err("duplicate Remote Execution broker start frame".to_string());
                    }
                }
            }
            result = &mut execution => {
                let result = result
                    .map_err(|error| format!("Remote Execution broker task join failed: {error}"))?;
                // The command awaits every stdout send before it completes, but the
                // final send and the JoinHandle can become ready in the same select
                // turn. Drain those already-buffered chunks before publishing the
                // terminal result, otherwise the worker observes a successful call
                // with an empty final output.
                write_buffered_stdout(&mut write_half, &mut stdout_rx).await?;
                match result {
                    Ok(response) => write_terminal_response(&mut reader, &mut write_half, &BrokerResponse::Result { response }).await?,
                    Err(error) => write_terminal_response(&mut reader, &mut write_half, &BrokerResponse::Error { error }).await?,
                }
                return Ok(());
            }
        }
    }
}

fn reauthorize_intent(
    relay_url: &str,
    envelope: RemoteExecutionEnvelope,
    runtime: &BrokerRuntimeState,
) -> Result<RemoteCommand, String> {
    let grant_id = envelope
        .grant_id()
        .ok_or_else(|| "Remote Execution intent is missing grant_id".to_string())?
        .to_string();
    let store = GrantInfoStore::new(&bifrost_storage::data_dir());
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    store
        .update_for_relay(relay_url, |grants| {
            let grant = grants.get_mut(&grant_id).ok_or_else(|| {
                BifrostError::Config(format!(
                    "Remote Invoke grant '{grant_id}' is not authorized in main process"
                ))
            })?;
            validate_grant(&grant_id, grant, &envelope, now).map_err(BifrostError::Config)?;
            let mut command = envelope.into_command();
            enforce_shell_policy(&mut command, grant, runtime).map_err(BifrostError::Config)?;
            consume_grant(grant, now);
            Ok(command)
        })
        .map_err(|error| format!("authorize Remote Invoke broker intent: {error}"))
}

fn validate_grant(
    grant_id: &str,
    grant: &mut GrantInfo,
    envelope: &RemoteExecutionEnvelope,
    now: u64,
) -> Result<(), String> {
    if grant.status != GrantStatus::Active {
        return Err(format!("Remote Invoke grant '{grant_id}' is not active"));
    }
    if grant.expires_at.is_some_and(|expires_at| expires_at <= now) {
        return Err(format!("Remote Invoke grant '{grant_id}' is expired"));
    }
    if grant.remaining_calls == Some(0) {
        return Err(format!(
            "Remote Invoke grant '{grant_id}' has no remaining calls"
        ));
    }
    if envelope.caller_fingerprint() != Some(grant.caller_fingerprint.as_str()) {
        return Err(
            "Remote Execution caller fingerprint does not match persisted grant".to_string(),
        );
    }
    if envelope.ssh_fingerprint() != grant.ssh_key_fingerprint.as_deref() {
        return Err("Remote Execution SSH fingerprint does not match persisted grant".to_string());
    }
    if envelope.file_access() != grant.file_access {
        return Err(
            "Remote Execution file access scope does not match persisted grant".to_string(),
        );
    }
    if envelope.computer_use() != grant.computer_use {
        return Err(
            "Remote Execution computer_use scope does not match persisted grant".to_string(),
        );
    }
    if envelope.browser_use() != grant.browser_use {
        return Err(
            "Remote Execution browser_use scope does not match persisted grant".to_string(),
        );
    }
    if !scope_allows_command_with_automation(
        grant.grant_scope,
        grant.file_access,
        grant.computer_use,
        grant.browser_use,
        envelope.command_kind(),
    ) {
        return Err(format!(
            "Remote Invoke grant '{grant_id}' does not allow command kind {}",
            envelope.command_kind().as_str()
        ));
    }
    Ok(())
}

fn consume_grant(grant: &mut GrantInfo, now: u64) {
    if let Some(remaining) = grant.remaining_calls {
        grant.remaining_calls = Some(remaining - 1);
        if remaining == 1 {
            grant.status = GrantStatus::Consumed;
        }
    }
    grant.use_count = grant.use_count.saturating_add(1);
    grant.last_command_at = Some(now);
    grant.last_used_at = Some(now);
}

#[cfg(test)]
fn validate_and_consume_grant(
    grant_id: &str,
    grant: &mut GrantInfo,
    envelope: &RemoteExecutionEnvelope,
    now: u64,
) -> Result<(), String> {
    validate_grant(grant_id, grant, envelope, now)?;
    consume_grant(grant, now);
    Ok(())
}

fn enforce_shell_policy(
    command: &mut RemoteCommand,
    grant: &GrantInfo,
    runtime: &BrokerRuntimeState,
) -> Result<(), String> {
    if command.kind != crate::types::CommandKind::ShellExec {
        return Ok(());
    }
    // The transport worker may carry the policy selected during its initial
    // grant check, but that value crosses an untrusted process boundary. Drop
    // it and reconstruct the effective policy from the persisted grant below.
    command.policy_id = None;
    let executor = RemoteInvokeExecutor::new(&runtime.admin_host, runtime.admin_port);
    let policy_id = executor
        .select_policy_id_for_command(command, grant.policy_binding.as_ref())
        .map_err(|error| error.to_string())?;
    command.policy_id = Some(policy_id);
    Ok(())
}

async fn write_request<W>(writer: &mut W, frame: &BrokerRequest) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    write_json_line(writer, frame).await
}

async fn write_response<W>(writer: &mut W, frame: &BrokerResponse) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    write_json_line(writer, frame).await
}

async fn write_terminal_response<R, W>(
    reader: &mut R,
    writer: &mut W,
    frame: &BrokerResponse,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    write_response(writer, frame).await?;
    // A command can finish before the worker's StdinClose (or remaining stdin)
    // is read. Dropping a TCP socket with unread input sends RST on Linux and
    // can discard response bytes that are still in flight. Send FIN first and
    // drain input until the worker receives the result and closes its writer.
    writer
        .shutdown()
        .await
        .map_err(|error| format!("shutdown Remote Execution broker response: {error}"))?;
    // A stalled or malformed peer must not hold a broker permit indefinitely.
    match tokio::time::timeout(
        BROKER_CLOSE_TIMEOUT,
        tokio::io::copy(reader, &mut tokio::io::sink()),
    )
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::debug!(error = %error, "Remote Execution broker peer closed after result");
        }
        Err(_) => {
            tracing::debug!("Remote Execution broker peer did not close after result");
        }
    }
    Ok(())
}

async fn write_buffered_stdout<W>(
    writer: &mut W,
    receiver: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    while let Ok(chunk) = receiver.try_recv() {
        write_response(
            writer,
            &BrokerResponse::Stdout {
                data_base64: base64::engine::general_purpose::STANDARD.encode(chunk),
            },
        )
        .await?;
    }
    Ok(())
}

async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut bytes = serde_json::to_vec(value)
        .map_err(|error| format!("serialize Remote Execution broker frame: {error}"))?;
    if bytes.len() > BROKER_MAX_FRAME_BYTES {
        return Err(format!(
            "Remote Execution broker frame exceeds {BROKER_MAX_FRAME_BYTES} bytes"
        ));
    }
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|error| format!("write Remote Execution broker frame: {error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("flush Remote Execution broker frame: {error}"))
}

fn runtime_state() -> &'static parking_lot::RwLock<Option<BrokerRuntimeState>> {
    RUNTIME_STATE.get_or_init(|| parking_lot::RwLock::new(None))
}

#[cfg(test)]
mod close_tests;
#[cfg(test)]
mod tests;

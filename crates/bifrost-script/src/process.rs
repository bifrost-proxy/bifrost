//! The same host bindings run on either side. Only the client-app lookup
//! needs a callback into the parent, and only when the script reads it.
use crate::{
    pac::*,
    sandbox::{execute_worker_io, Sandbox, SandboxConfig, WorkerIoBroker, WorkerIoRequest},
    types::*,
    ClientAppLookup, Result, ScriptError,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_sandbox::pool::{self, Host, Lease, Workload};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{io, sync::Arc, time::Duration};

#[derive(Serialize, Deserialize)]
enum Job {
    Pac(PacEngineConfig, String, String, String),
    Script(Box<Program>),
    Callback(String, String, Option<StreamScriptEvent>),
}

#[derive(Serialize, Deserialize)]
enum WorkerCallback {
    ClientApp,
    Io(WorkerIoRequest),
}

#[derive(Serialize, Deserialize)]
enum IoReply {
    Ok(serde_json::Value),
    Err(String),
}

#[derive(Serialize, Deserialize)]
struct Program {
    config: SandboxConfig,
    lookup: bool,
    source: String,
    context: ScriptContext,
    input: Input,
}

#[derive(Serialize, Deserialize)]
enum Input {
    Request(RequestData),
    Response(ResponseData),
    Decode(String, RequestData, String, Box<ResponseData>, String),
    Stream(ResponseData),
}

#[derive(Serialize, Deserialize)]
enum Failure {
    Timeout(u64),
    Runtime(String),
    Engine(String),
    Execution(String),
}

fn encode<T: Serialize>(result: Result<T>) -> io::Result<Vec<u8>> {
    let result = result.map_err(|e| match e {
        ScriptError::Timeout(ms) => Failure::Timeout(ms),
        ScriptError::RuntimeError(msg) => Failure::Runtime(msg),
        ScriptError::QuickJsError(msg) => Failure::Engine(msg),
        ScriptError::ExecutionFailed(msg) => Failure::Execution(msg),
        other => Failure::Execution(other.to_string()),
    });
    Ok(serde_json::to_vec(&result)?)
}

fn invoke<T: DeserializeOwned>(
    lease: &mut Lease,
    job: Job,
    ms: u64,
    lookup: &Option<ClientAppLookup>,
    sandbox_config: Option<&SandboxConfig>,
) -> Result<T> {
    let result: std::result::Result<T, Failure> = lease
        .call(&job, Duration::from_millis(ms), None, |data, reply| {
            let cb: WorkerCallback = serde_json::from_slice(data)
                .map_err(|_| io::Error::other("unexpected sandbox callback"))?;
            // Keep reading the pipe so the watchdog can end the job even during
            // a blocking client-app, file, or network callback.
            static CALLBACKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
            let permit = CALLBACKS.try_acquire().map_err(io::Error::other)?;
            match cb {
                WorkerCallback::ClientApp => {
                    let Some(callback) = lookup.as_ref() else {
                        return Err(io::Error::other("unexpected client-app callback"));
                    };
                    let callback = callback.clone();
                    std::thread::Builder::new()
                        .name("sandbox-client-app".into())
                        .spawn(move || {
                            let _permit = permit;
                            let _ = reply.send(&callback());
                        })?;
                }
                WorkerCallback::Io(io_req) => {
                    let Some(cfg) = sandbox_config else {
                        return Err(io::Error::other("unexpected sandbox io callback"));
                    };
                    let cfg = cfg.clone();
                    std::thread::Builder::new()
                        .name("sandbox-script-io".into())
                        .spawn(move || {
                            let _permit = permit;
                            let outcome = match execute_worker_io(&cfg, io_req) {
                                Ok(v) => IoReply::Ok(v),
                                Err(e) => IoReply::Err(e),
                            };
                            let _ = reply.send(&outcome);
                        })?;
                }
            }
            Ok(())
        })
        .map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                ScriptError::Timeout(ms)
            } else {
                ScriptError::ExecutionFailed(format!("sandbox worker: {e}"))
            }
        })?;
    result.map_err(|e| match e {
        Failure::Timeout(ms) => ScriptError::Timeout(ms),
        Failure::Runtime(msg) => ScriptError::RuntimeError(msg),
        Failure::Engine(msg) => ScriptError::QuickJsError(msg),
        Failure::Execution(msg) => ScriptError::ExecutionFailed(msg),
    })
}

pub(crate) fn pac(
    config: &PacEngineConfig,
    script: &str,
    url: &str,
    host: &str,
) -> Result<PacDecision> {
    let mut lease = Lease::acquire(Workload::Pac, Duration::from_millis(config.timeout_ms))?;
    invoke(
        &mut lease,
        Job::Pac(config.clone(), script.into(), url.into(), host.into()),
        config.timeout_ms,
        &None,
        None,
    )
}

pub(crate) enum Runner {
    Local(Sandbox),
    Remote(Lease, SandboxConfig, Option<ClientAppLookup>),
}

impl Runner {
    pub fn new(
        config: SandboxConfig,
        work: Workload,
        lookup: Option<ClientAppLookup>,
    ) -> Result<Self> {
        if pool::isolated(work) {
            let lease = Lease::acquire(work, Duration::from_millis(config.timeout_ms))?;
            Ok(Self::Remote(lease, config, lookup))
        } else {
            let mut sandbox = Sandbox::new(config)?;
            sandbox.client_app_lookup = lookup;
            Ok(Self::Local(sandbox))
        }
    }

    fn program<T: DeserializeOwned>(
        &mut self,
        source: String,
        ctx: ScriptContext,
        input: Input,
    ) -> Result<T> {
        let Self::Remote(lease, config, lookup) = self else {
            unreachable!()
        };
        let job = Job::Script(Box::new(Program {
            config: config.clone(),
            lookup: lookup.is_some(),
            source,
            context: ctx,
            input,
        }));
        invoke(lease, job, config.timeout_ms, lookup, Some(config))
    }

    pub fn execute_request_script(
        &mut self,
        source: String,
        request: RequestData,
        ctx: ScriptContext,
    ) -> Result<(RequestModifications, Vec<ScriptLogEntry>)> {
        match self {
            Self::Local(s) => s.execute_request_script(&source, &request, &ctx),
            _ => self.program(source, ctx, Input::Request(request)),
        }
    }

    pub fn execute_response_script(
        &mut self,
        source: String,
        response: ResponseData,
        ctx: ScriptContext,
    ) -> Result<(ResponseModifications, Vec<ScriptLogEntry>)> {
        match self {
            Self::Local(s) => s.execute_response_script(&source, &response, &ctx),
            _ => self.program(source, ctx, Input::Response(response)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_decode_script(
        &mut self,
        source: String,
        phase: &str,
        request: RequestData,
        req: &[u8],
        response: ResponseData,
        res: &[u8],
        ctx: ScriptContext,
    ) -> Result<(DecodeOutput, Vec<ScriptLogEntry>)> {
        match self {
            Self::Local(s) => {
                s.execute_decode_script(&source, phase, &request, req, &response, res, &ctx)
            }
            _ => self.program(
                source,
                ctx,
                Input::Decode(
                    phase.into(),
                    request,
                    STANDARD.encode(req),
                    Box::new(response),
                    STANDARD.encode(res),
                ),
            ),
        }
    }

    pub fn initialize_response_stream_script(
        &mut self,
        source: String,
        response: ResponseData,
        ctx: ScriptContext,
    ) -> Result<(StreamScriptMode, StreamScriptStep)> {
        match self {
            Self::Local(s) => s.initialize_response_stream_script(&source, &response, &ctx),
            _ => self.program(source, ctx, Input::Stream(response)),
        }
    }

    pub fn execute_response_stream_callback(
        &mut self,
        name: &str,
        phase: &str,
        event: Option<&StreamScriptEvent>,
    ) -> Result<StreamScriptStep> {
        match self {
            Self::Local(s) => s.execute_response_stream_callback(name, phase, event),
            Self::Remote(lease, config, lookup) => invoke(
                lease,
                Job::Callback(name.into(), phase.into(), event.cloned()),
                config.timeout_ms,
                lookup,
                Some(config),
            ),
        }
    }
}

fn dispatch(job: Job, stream: &mut Option<Sandbox>, host: &Host) -> io::Result<Vec<u8>> {
    let program = match job {
        Job::Pac(cfg, source, url, hostname) => {
            return encode(PacEngine::new(cfg).evaluate_local(&source, &url, &hostname))
        }
        Job::Callback(name, phase, event) => {
            let sandbox = stream
                .as_mut()
                .ok_or_else(|| io::Error::other("missing stream"))?;
            return encode(sandbox.execute_response_stream_callback(&name, &phase, event.as_ref()));
        }
        Job::Script(p) => *p,
    };
    let io_host = host.clone();
    let broker: WorkerIoBroker = Arc::new(move |req| {
        let reply: IoReply = io_host
            .blocking(WorkerCallback::Io(req))
            .map_err(|e| format!("host io bridge failed: {e}"))?;
        match reply {
            IoReply::Ok(v) => Ok(v),
            IoReply::Err(e) => Err(e),
        }
    });
    let mut sandbox = match Sandbox::new_worker(program.config, broker) {
        Ok(s) => s,
        Err(e) => return encode::<()>(Err(e)),
    };
    if program.lookup {
        let host = host.clone();
        sandbox.client_app_lookup = Some(Arc::new(move || {
            host.blocking(WorkerCallback::ClientApp).unwrap_or_default()
        }));
    }
    let source = &program.source;
    let ctx = &program.context;
    match program.input {
        Input::Request(req) => encode(sandbox.execute_request_script(source, &req, ctx)),
        Input::Response(res) => encode(sandbox.execute_response_script(source, &res, ctx)),
        Input::Decode(phase, req, a, res, b) => encode(sandbox.execute_decode_script(
            source,
            &phase,
            &req,
            &STANDARD.decode(a).map_err(io::Error::other)?,
            &res,
            &STANDARD.decode(b).map_err(io::Error::other)?,
            ctx,
        )),
        Input::Stream(res) => {
            let result = sandbox.initialize_response_stream_script(source, &res, ctx);
            *stream = Some(sandbox);
            encode(result)
        }
    }
}

pub fn run_script_worker() -> io::Result<()> {
    let mut stream = None;
    pool::serve(move |data, host| dispatch(serde_json::from_slice(data)?, &mut stream, host))
}

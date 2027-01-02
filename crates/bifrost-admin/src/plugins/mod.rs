//! Capability-based local plugin service. Only the HTTP adapter accepts bytes.
pub(crate) mod access;
mod actions;
mod components;
pub use components::components;
mod develop;
mod pairing;
pub use develop::verify_package;
mod approval;
mod lifecycle;
pub(crate) mod proposal;
pub use lifecycle::{
    credentials::{bootstrap, rekey},
    distribution,
};
mod jobs;
mod manifest;
mod records;
pub use jobs::start_worker;
pub(crate) mod skills;
mod space;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{
    channel_family, create_proposal_for_lease, proposal_im_fixture, selected_report,
};

use crate::handlers::{error_response, json_response, BoxBody};
use access::{authenticate, Actor};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Incoming, Request, Response, StatusCode};
use manifest::{check, id, Manifest, Mode, Package};
mod database;
use database::{open, Store, UnitOfWork};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("plugin access denied")]
    Denied,
    #[error("too many plugin requests")]
    RateLimited,
    #[error("revision, installation or idempotency conflict")]
    Conflict,
    #[error("{0}")]
    Store(#[from] database::Failure),
    #[error("invalid plugin JSON")]
    Json(#[from] serde_json::Error),
}
type Result<T> = std::result::Result<T, Error>;
fn ensure(ok: bool, msg: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(msg))
    }
}
fn encode(data: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string(data)?)
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn fresh() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Local bootstrap only. Never expose the owner token via Admin or a file.
pub fn initialize(dir: &Path) -> std::result::Result<String, String> {
    access::initialize(dir)
        .map(|(key, _)| key)
        .map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Op {
    Install {
        package: Box<Package>,
        #[serde(default)]
        confirm_permissions: bool,
        replace_digest: Option<String>,
    },
    Release {
        artifact: Box<distribution::Artifact>,
        publisher: String,
        #[serde(default)]
        confirm_permissions: bool,
        replace_digest: Option<String>,
    },
    Backup {
        plugin: String,
    },
    History {
        plugin: String,
    },
    Rollback {
        plugin: String,
        version: String,
        #[serde(default)]
        confirm_permissions: bool,
    },
    Restore {
        plugin: String,
        backup: String,
        #[serde(default)]
        confirm_permissions: bool,
    },
    Enable {
        plugin: String,
    },
    Disable {
        plugin: String,
    },
    Uninstall {
        plugin: String,
    },
    Create {
        plugin: String,
        instance: String,
        space: String,
    },
    Mount {
        instance: String,
        provider: String,
        member: String,
        permissions: Vec<String>,
    },
    Unmount {
        mount: String,
    },
    List {},
    Skills(skills::Search),
    Space(space::Command),
    Approval(approval::Command),
    Proposal(proposal::Command),
    View {
        instance: String,
        view: String,
        #[serde(default)]
        reply: bool,
        generation: Option<String>,
    },
    Describe {
        instance: String,
    },
    Records {
        instance: String,
    },
    Audit {},
    Jobs(jobs::Management<jobs::Command>),
    Events(jobs::Management<jobs::Events>),
    Run {
        #[serde(flatten)]
        call: actions::Call,
    },
}
fn package(db: &Store, plugin: &str) -> Result<Package> {
    let text: String = db.package(plugin)?.ok_or(Error::Denied)?;
    let p: Package = serde_json::from_str(&text)?;
    p.manifest.compatible()?;
    Ok(p)
}
fn revoke(db: &Store, plugin: &str) -> Result<()> {
    space::revoke(db, plugin)?;
    db.catalog()?.revoke_mounts(plugin)?;
    Ok(())
}

// Resolve only the manifest's read-only binding. Pin the package generation
// across resolution and execution, including for callers without a Web catalog.
fn query_view(
    db: &mut Store,
    token: &str,
    instance: &str,
    view: &str,
    generation: Option<&str>,
) -> Result<Value> {
    let tx = db.read()?;
    let actor = authenticate(&tx, token)?;
    let detail = access::describe(&tx, &actor, instance)?;
    let binding = pairing::resolve(&detail, view)?;
    let epoch = actions::generation(&tx, detail["id"].as_str().ok_or(Error::Denied)?)?;
    if generation.is_some_and(|g| g != epoch) {
        return Err(Error::Conflict);
    }
    tx.commit()?;
    let (receipt, _) = actions::run(
        db,
        token,
        actions::Call {
            instance: instance.into(),
            action: binding["query"].as_str().ok_or(Error::Denied)?.into(),
            input: json!({}),
            generation: Some(epoch.clone()),
            revision: None,
            key: None,
        },
    )?;
    let tree = crate::im_gateway::view_preview::normalize_tree(&receipt["output"]["tree"])
        .map_err(Error::Invalid)?;
    Ok(
        json!({"instance":instance,"view":view,"generation":epoch,"revision":receipt["revision"],"output":{"tree":tree}}),
    )
}

fn dispatch(db: &mut Store, token: &str, op: Op) -> Result<(Value, bool)> {
    if let Op::Approval(command) = op {
        return approval::dispatch(db, token, command);
    }
    if let Op::Proposal(command) = op {
        return proposal::dispatch(db, token, command);
    }
    if let Op::Skills(search) = op {
        return skills::dispatch(db, token, &search);
    }
    if let Op::Space(command) = op {
        return space::dispatch(db, token, &command);
    }
    if let Op::View {
        instance,
        view,
        reply,
        generation,
    } = op
    {
        let report = query_view(db, token, &instance, &view, generation.as_deref())?;
        let value = if reply {
            access::reply::select(db, token, &report)?
        } else {
            report
        };
        return Ok((value, false));
    }
    if let Op::Run { call } = op {
        return actions::run(db, token, call);
    }
    if matches!(
        op,
        Op::Install { .. }
            | Op::Release { .. }
            | Op::Backup { .. }
            | Op::History { .. }
            | Op::Rollback { .. }
            | Op::Restore { .. }
    ) {
        return lifecycle::run(db, token, &op);
    }
    let read = matches!(
        op,
        Op::Records { .. } | Op::List {} | Op::Describe { .. } | Op::Audit {}
    );
    let tx = if read { db.read()? } else { db.write()? };
    let actor = authenticate(&tx, token)?;
    match &op {
        Op::List {} => return Ok((access::catalog(&tx, &actor)?, false)),
        Op::Describe { instance } => return Ok((access::describe(&tx, &actor, instance)?, false)),
        _ => actor.owner()?,
    }
    let management = match &op {
        Op::Jobs(jobs::Management { instance, command }) => {
            Some(jobs::manage(&tx, &actor, instance, command)?)
        }
        Op::Events(jobs::Management { instance, command }) => {
            Some(jobs::events(&tx, &actor, instance, command)?)
        }
        _ => None,
    };
    if let Some(result) = management {
        tx.commit()?;
        return Ok(result);
    }
    let mut result = json!({"ok":true});
    let (verb, target) = match &op {
        Op::Enable { plugin } | Op::Disable { plugin } | Op::Uninstall { plugin } => {
            let remove = matches!(op, Op::Uninstall { .. });
            let enabled = matches!(op, Op::Enable { .. });
            if remove {
                lifecycle::uninstall(&tx, plugin)?;
            }
            if tx
                .catalog()?
                .update_status(enabled, &fresh(), remove, plugin)?
                != 1
            {
                return Err(Error::Conflict);
            }
            lifecycle::dependencies(&tx, None)?;
            if remove {
                revoke(&tx, plugin)?;
            }
            (
                if remove {
                    "uninstall"
                } else if enabled {
                    "enable"
                } else {
                    "disable"
                },
                plugin,
            )
        }
        Op::Create {
            plugin,
            instance,
            space,
        } => {
            ensure(id(instance) && id(space), "invalid instance or space")?;
            let p = package(&tx, plugin)?;
            ensure(
                p.manifest.kind != manifest::PluginKind::SkillPack,
                "skill_pack plugins do not use instances",
            )?;
            if tx.catalog()?.create_instance(
                instance,
                plugin,
                space,
                &encode(&p.manifest.data.initial)?,
            )? != 1
            {
                return Err(Error::Conflict);
            }
            ("create", instance)
        }
        Op::Mount {
            instance,
            provider,
            member,
            permissions,
        } => {
            let (plugin, _, _) = access::instance(&tx, instance)?;
            let m = package(&tx, &plugin)?.manifest;
            ensure(
                id(provider)
                    && !member.trim().is_empty()
                    && member.len() <= 160
                    && m.can_mount(permissions),
                "invalid mount",
            )?;
            space::allow_mount(&tx, instance, provider, member)?;
            let mount = fresh();
            tx.catalog()?
                .mount(&mount, instance, provider, member, &encode(permissions)?)?;
            let key = access::issue(
                &tx,
                "member",
                provider,
                member,
                "",
                std::slice::from_ref(&mount),
                i64::MAX,
            )?;
            result = json!({"mount":mount,"token":key});
            ("mount", instance)
        }
        Op::Unmount { mount } => {
            ensure(tx.catalog()?.unmount(mount)? == 1, "unknown mount")?;
            ("unmount", mount)
        }
        Op::Records { instance } => {
            let (plugin, _, _) = access::instance(&tx, instance)?;
            return Ok((json!(package(&tx, &plugin)?.manifest.collections), false));
        }
        Op::Audit {} => return Ok((json!(tx.catalog()?.audit_history()?), false)),
        _ => unreachable!(),
    };
    finish(tx, &actor, verb, target, result)
}

fn finish(
    tx: UnitOfWork<'_>,
    actor: &Actor,
    verb: &str,
    target: &str,
    result: Value,
) -> Result<(Value, bool)> {
    // Reject excess entries in the same transaction, so a successful create
    // can always be discovered and managed without truncated ACLs.
    ensure(tx.catalog()?.catalog_capacity()?, "plugin catalog full")?;
    tx.catalog()?.purge_members()?;
    audit(&tx, actor, verb, target, "ok")?;
    tx.commit()?;
    Ok((result, true))
}
fn audit(db: &Store, actor: &Actor, verb: &str, target: &str, outcome: &str) -> Result<()> {
    db.audit(now(), &actor.name(), verb, target, outcome)?;
    Ok(())
}

pub(crate) async fn handle(
    req: Request<Incoming>,
    push: Option<crate::push::SharedPushManager>,
    expected_csrf: &str,
    peer_addr: Option<std::net::SocketAddr>,
) -> Response<BoxBody> {
    let client_key = peer_addr.map(|addr| addr.ip().to_string());
    handle_at(
        req,
        push,
        bifrost_storage::data_dir(),
        expected_csrf,
        client_key.as_deref(),
    )
    .await
}
async fn handle_at<B: hyper::body::Body<Data = bytes::Bytes>>(
    req: Request<B>,
    push: Option<crate::push::SharedPushManager>,
    dir: std::path::PathBuf,
    expected_csrf: &str,
    client_key: Option<&str>,
) -> Response<BoxBody>
where
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let Ok(slot) = SLOTS.try_acquire() else {
        return error_response(StatusCode::TOO_MANY_REQUESTS, "plugin busy");
    };
    if req.method() != hyper::Method::POST {
        return crate::handlers::method_not_allowed();
    }
    let browser = if req.uri().path().ends_with("/plugins/app") {
        let Ok(browser) = access::app::Browser::read(&req, expected_csrf, client_key) else {
            return error_response(StatusCode::FORBIDDEN, "invalid app origin");
        };
        Some(browser)
    } else {
        None
    };
    use bifrost_command::operation::{authorize, plugin_operation, Caller, DELEGATED_HEADER};
    let delegated = match req.headers().get(DELEGATED_HEADER).map(|v| v.as_bytes()) {
        None => None,
        Some(b"agent") if browser.is_none() => Some(true),
        Some(b"member") if browser.is_none() => Some(false),
        _ => return error_response(StatusCode::FORBIDDEN, "invalid plugin delegation"),
    };
    let token = access::credential(&req);
    if token.is_none() && browser.is_none() {
        return error_response(StatusCode::FORBIDDEN, "missing plugin token");
    };
    let Ok(Ok(body)) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Limited::new(req.into_body(), 1024 * 1024).collect(),
    )
    .await
    else {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid or oversized plugin request",
        );
    };
    let data = body.to_bytes();
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let mut db = open(&dir)?;
        if let Some(browser) = browser {
            return access::app::run(&mut db, browser, token.as_deref(), &data);
        }
        let token=token.as_deref().ok_or(Error::Denied)?;
        let op = serde_json::from_slice(&data)?;
        // Decode the strict RPC first. Duplicate discriminators are never
        // classified via Value's last-key-wins representation.
        let operation=plugin_operation(&mut serde_json::Deserializer::from_slice(&data));
        let actor=authenticate(&db,token)?;
        let role=actor.role.as_str();
        let authorized=match delegated {
            Some(true)=>matches!(role,"assistant"|"manager"|"worker"),
            Some(false)=>matches!(role,"member"|"space"),
            None=>true,
        } && (if role=="owner" && delegated.is_none(){
            // Native plugin lifecycle only, never a system Owner. Dispatch
            // re-authenticates inside its transaction and enforces the ACL.
            operation!=bifrost_command::operation::Operation::Unknown
        } else {authorize(Caller::Plugin,operation).is_ok()});
        if !authorized {
            tracing::warn!(operation=operation.id(),risk=?operation.risk(),"plugin transport denied");
            return Err(Error::Denied);
        }
        let invalidates_skills = matches!(
            op,
            Op::Install { .. }
                | Op::Release { .. }
                | Op::Rollback { .. }
                | Op::Restore { .. }
                | Op::Enable { .. }
                | Op::Disable { .. }
                | Op::Uninstall { .. }
                | Op::Create { .. }
                | Op::Mount { .. }
                | Op::Unmount { .. }
                | Op::Space(_)
        );
        let result=dispatch(&mut db,token,op);
        tracing::info!(operation=operation.id(),risk=?operation.risk(),success=result.is_ok(),"plugin transport");
        let (v, changed)=result?;
        if changed && invalidates_skills {
            skills::cleanup_all_materialized(&dir);
        }
        Ok((v, changed, None))
    })
    .await;
    let mut resp = match result {
        Ok(Ok((v, changed, cookie))) => {
            if changed {
                if let Some(manager) = push {
                    manager.broadcast_plugins_changed()
                }
            }
            let mut response = json_response(&v);
            if let Some(header) = cookie {
                response
                    .headers_mut()
                    .insert(hyper::header::SET_COOKIE, header);
            }
            response
        }
        Ok(Err(e)) => {
            let status = match e {
                Error::Denied => StatusCode::FORBIDDEN,
                Error::RateLimited => StatusCode::TOO_MANY_REQUESTS,
                Error::Conflict => StatusCode::CONFLICT,
                Error::Store(_) => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::BAD_REQUEST,
            };
            error_response(status, &e.to_string())
        }
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "plugin task failed"),
    };
    resp.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    resp
}

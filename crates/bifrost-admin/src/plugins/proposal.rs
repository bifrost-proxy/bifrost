//! Universal host-enforced write proposal state machine:
//! AI proposal -> explicit user confirmation -> host-executed persistence.
//!
//! Security invariants:
//! - Agent leases (`assistant` / `worker`) can create and inspect proposals,
//!   never confirm or cancel them.
//! - Proposals are persisted in SQLite with hashed single-use secrets
//!   (`token_hash`, `code_hash`), TTL expiry, and atomic single consumption.
//! - Confirmation strictly re-verifies principal (anti cross-user confirmation),
//!   authorization fingerprint (permissions + space role), plugin generation,
//!   action write policy, and (on Feishu) signed card message binding before
//!   executing the exact persisted `(instance, action, input)` inside the
//!   QuickJS sandbox.
use super::*;
use database::{CreateProposal, ProposalRow};
use manifest::WritePolicy;

const DEFAULT_TTL_SECS: i64 = 300;
const MIN_TTL_SECS: i64 = 1;
const MAX_TTL_SECS: i64 = 900;
const MAX_PENDING_PER_PRINCIPAL: usize = 64;
const MAX_NOTE_CHARS: usize = 256;
const MAX_INPUT_PREVIEW_CHARS: usize = 400;

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Command {
    Create(CreateRequest),
    List { instance: Option<String> },
    Confirm(DecisionRequest),
    Cancel(DecisionRequest),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateRequest {
    instance: String,
    action: String,
    input: Value,
    key: Option<String>,
    revision: Option<i64>,
    summary: Option<String>,
    ttl: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DecisionRequest {
    token: Option<String>,
    id: Option<String>,
    code: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ProposalPrompt {
    pub id: String,
    pub text: String,
    pub expires_at: i64,
    pub confirm_code: Option<String>,
}

pub(crate) enum ChannelDecision {
    Card {
        proposal_id: String,
        confirm: bool,
        message_id: String,
    },
    TextCode {
        code: String,
        confirm: bool,
    },
}

enum Lookup<'a> {
    Token {
        token: &'a str,
        expected_id: Option<&'a str>,
    },
    Code {
        code: &'a str,
        expected_id: Option<&'a str>,
    },
    Id(&'a str),
}

pub(crate) fn is_proposal_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn is_confirm_code(s: &str) -> bool {
    access::channel::code(s)
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(mapped);
        count += 1;
    }
    if truncated {
        out.push_str("...");
    }
    out.trim().to_owned()
}

fn build_summary(
    plugin_title: &str,
    instance: &str,
    action: &manifest::Action,
    input: &Value,
    note: Option<&str>,
) -> String {
    let title = sanitize_single_line(plugin_title, 80);
    let desc = sanitize_single_line(&action.description, 120);
    let params = sanitize_single_line(&input.to_string(), MAX_INPUT_PREVIEW_CHARS);
    let mut lines = vec![
        format!("{title} · {instance}"),
        format!("动作：{}（{desc}）", action.id),
        format!("参数：{params}"),
    ];
    if let Some(extra) = note
        .map(|s| sanitize_single_line(s, MAX_NOTE_CHARS))
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("说明：{extra}"));
    }
    lines.join("\n")
}

fn row_view(row: &ProposalRow, current_time: i64) -> Value {
    let status = if row.status == "pending" && current_time >= row.expires_at {
        "expired"
    } else {
        row.status.as_str()
    };
    let input: Value = serde_json::from_str(&row.input).unwrap_or(Value::Null);
    let result: Option<Value> = row
        .result
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let mut v = json!({
        "id": row.id,
        "proposal_id": row.id,
        "status": status,
        "instance": row.instance,
        "plugin": row.plugin,
        "action": row.action,
        "input": input,
        "summary": row.summary,
        "created_by_role": row.created_by_role,
        "created_at": row.created_at,
        "expires_at": row.expires_at,
        "confirm_ref": format!("[[bifrost-confirm:{}]]", row.id),
    });
    if let Some(res) = result {
        v["result"] = res;
    }
    v
}

pub(super) fn dispatch(db: &mut Store, token: &str, cmd: Command) -> Result<(Value, bool)> {
    let actor = authenticate(db, token)?;
    let result = match cmd {
        Command::Create(req) => create(db, token, req),
        Command::List { instance } => list(db, token, instance.as_deref()),
        Command::Confirm(req) => {
            let lookup = match (&req.token, &req.code) {
                (Some(tok), _) => Lookup::Token {
                    token: tok,
                    expected_id: req.id.as_deref(),
                },
                (None, Some(code)) => Lookup::Code {
                    code,
                    expected_id: req.id.as_deref(),
                },
                (None, None) => return Err(Error::Invalid("confirm requires token or code")),
            };
            confirm_internal(db, token, lookup, None)
        }
        Command::Cancel(req) => {
            let lookup = match (&req.token, &req.code, &req.id) {
                (Some(tok), _, _) => Lookup::Token {
                    token: tok,
                    expected_id: req.id.as_deref(),
                },
                (None, Some(code), _) => Lookup::Code {
                    code,
                    expected_id: req.id.as_deref(),
                },
                (None, None, Some(id)) => Lookup::Id(id),
                (None, None, None) => {
                    return Err(Error::Invalid("cancel requires token, code, or id"))
                }
            };
            cancel_internal(db, token, lookup, None)
        }
    };
    if result.is_err() {
        let _ = audit(db, &actor, "proposal", "request", "rejected");
    }
    result
}

fn create(db: &mut Store, token: &str, req: CreateRequest) -> Result<(Value, bool)> {
    let ttl = req.ttl.unwrap_or(DEFAULT_TTL_SECS);
    ensure(
        id(&req.instance)
            && id(&req.action)
            && req.input.to_string().len() <= 32 * 1024
            && req.key.as_deref().is_none_or(id)
            && (MIN_TTL_SECS..=MAX_TTL_SECS).contains(&ttl)
            && req.summary.as_deref().is_none_or(|s| {
                s.chars().count() <= MAX_NOTE_CHARS && !s.chars().any(char::is_control)
            }),
        "invalid write proposal request",
    )?;

    let tx = db.write()?;
    let actor = authenticate(&tx, token)?;
    let permissions = if actor.role == "owner" {
        Vec::new()
    } else {
        actor.allowed(&tx, &req.instance)?
    };
    let (plugin, _, current_revision) = access::instance(&tx, &req.instance)?;
    if req.revision.is_some_and(|rev| rev != current_revision) {
        return Err(Error::Conflict);
    }
    let p = package(&tx, &plugin)?;
    let m = &p.manifest;
    let action = m.action(&req.action)?;
    if !actor.has_permission(&permissions, action) {
        return Err(Error::Denied);
    }
    ensure(
        action.mode == Mode::Write,
        "write proposals are only valid for write actions",
    )?;
    match m.effective_write_policy(action) {
        Some(WritePolicy::Confirm | WritePolicy::Auto) => {}
        Some(WritePolicy::Approval) => {
            return Err(Error::Invalid(
                "approval-gated actions must use the approval workflow",
            ));
        }
        None => return Err(Error::Invalid("invalid write action")),
    }
    check(&action.input, &req.input)?;

    let current_time = now();
    tx.proposals()?.expire_proposals(current_time)?;
    let principal = access::principal(&tx, &actor, &req.instance)?;
    if tx
        .proposals()?
        .pending_proposal_count(&principal, current_time)?
        >= MAX_PENDING_PER_PRINCIPAL
    {
        return Err(Error::RateLimited);
    }

    let auth_fingerprint = access::authorization(&tx, &actor, &req.instance)?;
    let generation = actions::generation(&tx, &plugin)?;
    let proposal_id = fresh();
    let confirm_token = format!("{}{}", fresh(), fresh());
    let confirm_code = fresh()[..12].to_owned();
    let idempotency_key = req
        .key
        .unwrap_or_else(|| format!("prop_{}", &proposal_id[..16]));
    let summary = build_summary(
        &m.title,
        &req.instance,
        action,
        &req.input,
        req.summary.as_deref(),
    );
    let expires_at = current_time + ttl;
    let encoded_input = encode(&req.input)?;

    tx.proposals()?.create_proposal(CreateProposal {
        id: &proposal_id,
        token_hash: &access::hash(&confirm_token),
        code_hash: &access::hash(&confirm_code),
        instance: &req.instance,
        plugin: &plugin,
        action: &req.action,
        input: &encoded_input,
        summary: &summary,
        principal: &principal,
        provider: actor.provider(),
        member: actor.member(),
        created_by_role: &actor.role,
        auth_fingerprint: &auth_fingerprint,
        generation: &generation,
        pinned_revision: req.revision,
        idempotency_key: &idempotency_key,
        lease_hash: &access::hash(token),
        created_at: current_time,
        expires_at,
    })?;
    audit(&tx, &actor, "proposal.create", &proposal_id, "pending")?;
    tx.commit()?;

    Ok((
        json!({
            "id": proposal_id,
            "proposal_id": proposal_id,
            "status": "pending",
            "instance": req.instance,
            "plugin": plugin,
            "action": req.action,
            "input": req.input,
            "summary": summary,
            "confirm_token": confirm_token,
            "confirm_code": confirm_code,
            "confirm_ref": format!("[[bifrost-confirm:{proposal_id}]]"),
            "created_at": current_time,
            "expires_at": expires_at,
        }),
        false,
    ))
}

fn list(db: &mut Store, token: &str, instance_filter: Option<&str>) -> Result<(Value, bool)> {
    if let Some(inst) = instance_filter {
        ensure(id(inst), "invalid instance")?;
    }
    let tx = db.read()?;
    let actor = authenticate(&tx, token)?;
    let current_time = now();
    let mut rows = Vec::new();
    if let Some(inst) = instance_filter {
        let principal = access::principal(&tx, &actor, inst)?;
        rows.extend(tx.proposals()?.list_proposals(&principal, Some(inst))?);
    } else if actor.role == "owner" {
        let principal = actor.name();
        rows.extend(tx.proposals()?.list_proposals(&principal, None)?);
    } else {
        let catalog = access::catalog(&tx, &actor)?;
        let mut seen = std::collections::HashSet::new();
        if let Some(instances) = catalog["instances"].as_array() {
            for item in instances {
                let Some(inst) = item["id"].as_str() else {
                    continue;
                };
                if let Ok(principal) = access::principal(&tx, &actor, inst) {
                    for row in tx.proposals()?.list_proposals(&principal, Some(inst))? {
                        if seen.insert(row.id.clone()) {
                            rows.push(row);
                        }
                    }
                }
            }
        }
        rows.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        rows.truncate(50);
    }
    tx.commit()?;
    let items: Vec<Value> = rows.iter().map(|r| row_view(r, current_time)).collect();
    Ok((json!({"proposals": items}), false))
}

fn resolve_row(db: &Store, lookup: &Lookup<'_>) -> Result<ProposalRow> {
    let row = match lookup {
        Lookup::Token { token, expected_id } => {
            if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::Denied);
            }
            let row = db
                .proposals()?
                .proposal_by_token_hash(&access::hash(token))?
                .ok_or(Error::Denied)?;
            if expected_id.is_some_and(|id| id != row.id) {
                return Err(Error::Denied);
            }
            row
        }
        Lookup::Code { code, expected_id } => {
            let normalized = code.trim().to_ascii_lowercase();
            if !is_confirm_code(&normalized) {
                return Err(Error::Denied);
            }
            let row = db
                .proposals()?
                .proposal_by_code_hash(&access::hash(&normalized))?
                .ok_or(Error::Denied)?;
            if expected_id.is_some_and(|id| id != row.id) {
                return Err(Error::Denied);
            }
            row
        }
        Lookup::Id(proposal_id) => {
            if !is_proposal_id(proposal_id) {
                return Err(Error::Denied);
            }
            db.proposals()?
                .proposal_by_id(proposal_id)?
                .ok_or(Error::Denied)?
        }
    };
    Ok(row)
}

fn confirm_internal(
    db: &mut Store,
    token: &str,
    lookup: Lookup<'_>,
    expected_message_id: Option<&str>,
) -> Result<(Value, bool)> {
    let tx = db.write()?;
    let actor = authenticate(&tx, token)?;
    // Agent leases (`assistant` / `worker`) can never self-confirm proposals.
    if actor.is_agent_lease() {
        return Err(Error::Denied);
    }
    let current_time = now();
    tx.proposals()?.expire_proposals(current_time)?;
    let row = resolve_row(&tx, &lookup)?;

    // Anti cross-person confirmation: principal must strictly match.
    let current_principal = access::principal(&tx, &actor, &row.instance)?;
    if current_principal != row.principal {
        return Err(Error::Denied);
    }
    if let Some(expected_msg) = expected_message_id {
        if row.message_id.as_deref() != Some(expected_msg) {
            return Err(Error::Denied);
        }
    }
    if row.status != "pending" {
        return Err(Error::Conflict);
    }
    if current_time >= row.expires_at {
        return Err(Error::Denied);
    }

    // Re-verify instance, plugin generation, authorization fingerprint, permissions & schema.
    let (plugin, _, _) = access::instance(&tx, &row.instance)?;
    if plugin != row.plugin {
        return Err(Error::Conflict);
    }
    if actions::generation(&tx, &plugin)? != row.generation {
        return Err(Error::Conflict);
    }
    if access::authorization(&tx, &actor, &row.instance)? != row.auth_fingerprint {
        return Err(Error::Denied);
    }
    let permissions = if actor.role == "owner" {
        Vec::new()
    } else {
        actor.allowed(&tx, &row.instance)?
    };
    let p = package(&tx, &plugin)?;
    let action = p.manifest.action(&row.action)?;
    if !actor.has_permission(&permissions, action) || action.mode != Mode::Write {
        return Err(Error::Denied);
    }
    if !matches!(
        p.manifest.effective_write_policy(action),
        Some(WritePolicy::Confirm | WritePolicy::Auto)
    ) {
        return Err(Error::Denied);
    }
    let input: Value = serde_json::from_str(&row.input)?;
    check(&action.input, &input)?;

    // Atomically consume pending -> executing BEFORE any side effect (single-use anti-replay).
    if tx
        .proposals()?
        .begin_proposal_execution(&row.id, current_time)?
        != 1
    {
        return Err(Error::Conflict);
    }
    tx.commit()?;

    let call = actions::Call {
        instance: row.instance.clone(),
        action: row.action.clone(),
        input,
        key: Some(row.idempotency_key.clone()),
        revision: row.pinned_revision,
        generation: Some(row.generation.clone()),
    };
    let exec_result =
        actions::execute(db, jobs::Auth::Token(token), &call, &approval::Gate::Direct);

    match exec_result {
        Ok((receipt, changed)) => {
            let tx = db.write()?;
            let encoded = encode(&receipt)?;
            tx.proposals()?
                .finish_proposal(&row.id, "executed", Some(&encoded))?;
            audit(&tx, &actor, "proposal.confirm", &row.id, "executed")?;
            tx.commit()?;
            Ok((
                json!({
                    "id": row.id,
                    "proposal_id": row.id,
                    "status": "executed",
                    "instance": row.instance,
                    "action": row.action,
                    "receipt": receipt,
                }),
                changed,
            ))
        }
        Err(err) => {
            if let Ok(tx) = db.write() {
                let err_doc = encode(&json!({"error": err.to_string()})).ok();
                let _ = tx
                    .proposals()
                    .and_then(|p| p.finish_proposal(&row.id, "failed", err_doc.as_deref()));
                let _ = audit(&tx, &actor, "proposal.confirm", &row.id, "failed");
                let _ = tx.commit();
            }
            Err(err)
        }
    }
}

fn cancel_internal(
    db: &mut Store,
    token: &str,
    lookup: Lookup<'_>,
    expected_message_id: Option<&str>,
) -> Result<(Value, bool)> {
    let tx = db.write()?;
    let actor = authenticate(&tx, token)?;
    if actor.is_agent_lease() {
        return Err(Error::Denied);
    }
    let current_time = now();
    tx.proposals()?.expire_proposals(current_time)?;
    let row = resolve_row(&tx, &lookup)?;

    let current_principal = access::principal(&tx, &actor, &row.instance)?;
    if current_principal != row.principal {
        return Err(Error::Denied);
    }
    if let Some(expected_msg) = expected_message_id {
        if row.message_id.as_deref() != Some(expected_msg) {
            return Err(Error::Denied);
        }
    }
    if row.status != "pending" {
        return Err(Error::Conflict);
    }
    if current_time >= row.expires_at {
        return Err(Error::Denied);
    }
    if tx.proposals()?.cancel_proposal(&row.id, current_time)? != 1 {
        return Err(Error::Conflict);
    }
    audit(&tx, &actor, "proposal.cancel", &row.id, "cancelled")?;
    tx.commit()?;
    Ok((
        json!({
            "id": row.id,
            "proposal_id": row.id,
            "status": "cancelled",
            "instance": row.instance,
            "action": row.action,
        }),
        false,
    ))
}

/// Render a host-verified confirmation prompt for a Manager reply placeholder
/// (`[[bifrost-confirm:<proposal_id>]]`). Never executes any write.
pub(crate) fn render_for_lease(
    dir: &Path,
    token: &str,
    provider: &str,
    member: &str,
    session: &str,
    proposal_id: &str,
    issue_text_code: bool,
) -> Option<ProposalPrompt> {
    if !is_proposal_id(proposal_id) {
        return None;
    }
    let mut db = open(dir).ok()?;
    let tx = db.write().ok()?;
    let actor = authenticate(&tx, token).ok()?;
    if !matches!(actor.role.as_str(), "manager" | "assistant")
        || actor.provider() != provider
        || actor.member() != member
        || actor.session() != session
    {
        return None;
    }
    let current_time = now();
    let _ = tx
        .proposals()
        .and_then(|p| p.expire_proposals(current_time));
    let row = tx.proposals().ok()?.proposal_by_id(proposal_id).ok()??;
    if row.status != "pending" || current_time >= row.expires_at {
        return None;
    }
    let current_principal = access::principal(&tx, &actor, &row.instance).ok()?;
    let current_auth = access::authorization(&tx, &actor, &row.instance).ok()?;
    let (plugin, _, _) = access::instance(&tx, &row.instance).ok()?;
    let current_gen = actions::generation(&tx, &plugin).ok()?;

    // Bind strictly to the same member & authorization fingerprint, and either
    // the active Manager turn lease or a Worker spawned for this same member.
    let same_origin = row.lease_hash == access::hash(token)
        || (row.created_by_role == "worker" && row.provider == provider && row.member == member);
    if !same_origin
        || row.principal != current_principal
        || row.auth_fingerprint != current_auth
        || row.plugin != plugin
        || row.generation != current_gen
    {
        return None;
    }

    let confirm_code = if issue_text_code {
        let code = fresh()[..12].to_owned();
        if tx
            .proposals()
            .ok()?
            .rotate_proposal_code(&row.id, &access::hash(&code), current_time)
            .ok()?
            != 1
        {
            return None;
        }
        Some(code)
    } else {
        None
    };
    tx.commit().ok()?;

    Some(ProposalPrompt {
        id: row.id,
        text: row.summary,
        expires_at: row.expires_at,
        confirm_code,
    })
}

pub(crate) fn mark_delivered(dir: &Path, proposal_id: &str, message_id: &str) -> bool {
    if !is_proposal_id(proposal_id) || message_id.is_empty() {
        return false;
    }
    let Ok(mut db) = open(dir) else {
        return false;
    };
    let Ok(tx) = db.write() else {
        return false;
    };
    let ok = tx
        .proposals()
        .and_then(|p| p.mark_proposal_delivered(proposal_id, message_id, now()))
        .is_ok_and(|n| n == 1);
    if ok {
        tx.commit().is_ok()
    } else {
        false
    }
}

/// Parse plain-text one-time confirmation commands for Weixin / text channels.
pub(crate) fn parse_text_decision(text: &str) -> Option<(bool, String)> {
    let trimmed = text.trim();
    let (verb, code) = trimmed.split_once(' ')?;
    if !is_confirm_code(code) {
        return None;
    }
    let normalized = code.to_ascii_lowercase();
    match verb {
        "确认执行" | "确认" | "confirm" => Some((true, normalized)),
        "取消" | "cancel" => Some((false, normalized)),
        _ => None,
    }
}

/// Check whether a 12-hex confirmation code matches an existing write proposal.
/// Used to disambiguate `确认执行 <code>` between Stage 2 write proposals and
/// legacy `channel_choices` approval offers.
pub(crate) fn matches_text_code(dir: &Path, code: &str) -> bool {
    if !is_confirm_code(code) || !database::present(dir).unwrap_or(false) {
        return false;
    }
    let Ok(db) = open(dir) else {
        return false;
    };
    db.proposals()
        .and_then(|p| p.proposal_by_code_hash(&access::hash(&code.to_ascii_lowercase())))
        .is_ok_and(|row| row.is_some())
}

/// Execute or cancel a pending write proposal on behalf of a verified IM user.
pub(crate) fn decide_from_channel(
    dir: &Path,
    provider: &str,
    member: &str,
    session: &str,
    decision: ChannelDecision,
) -> String {
    let Some(lease) = access::manager_lease(dir, provider, member, session) else {
        return "未能确认操作。当前账号无对应插件授权。".into();
    };
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    let Some(token) = env.remove("BIFROST_PLUGIN_AGENT_TOKEN") else {
        return "未能确认操作。".into();
    };
    let Ok(mut db) = open(dir) else {
        return "未能确认操作，插件服务暂不可用。".into();
    };
    let (confirm, outcome) = match &decision {
        ChannelDecision::Card {
            proposal_id,
            confirm,
            message_id,
        } => {
            let res = if *confirm {
                confirm_internal(
                    &mut db,
                    &token,
                    Lookup::Id(proposal_id),
                    Some(message_id.as_str()),
                )
            } else {
                cancel_internal(
                    &mut db,
                    &token,
                    Lookup::Id(proposal_id),
                    Some(message_id.as_str()),
                )
            };
            (*confirm, res)
        }
        ChannelDecision::TextCode { code, confirm } => {
            let res = if *confirm {
                confirm_internal(
                    &mut db,
                    &token,
                    Lookup::Code {
                        code,
                        expected_id: None,
                    },
                    None,
                )
            } else {
                cancel_internal(
                    &mut db,
                    &token,
                    Lookup::Code {
                        code,
                        expected_id: None,
                    },
                    None,
                )
            };
            (*confirm, res)
        }
    };

    if outcome.is_err() {
        if let Ok(actor) = authenticate(&db, &token) {
            let target = match &decision {
                ChannelDecision::Card { proposal_id, .. } => proposal_id.as_str(),
                ChannelDecision::TextCode { .. } => "text_code",
            };
            let _ = audit(&db, &actor, "proposal.channel", target, "rejected");
        }
    }

    match outcome {
        Ok((value, _)) => {
            let instance = value["instance"].as_str().unwrap_or("");
            let action = value["action"].as_str().unwrap_or("");
            if confirm {
                let output = sanitize_single_line(&value["receipt"]["output"].to_string(), 300);
                format!("已确认执行 {instance}.{action}。\n结果：{output}")
            } else {
                format!("已取消 {instance}.{action} 提案。")
            }
        }
        Err(Error::Conflict) => "该提案已处理、已失效或数据版本已变化，请重新发起。".into(),
        Err(Error::Denied) => {
            "未能确认操作。请确认是本人操作且提案未过期、权限未变更，过期或已用的确认不能重用。"
                .into()
        }
        Err(err) => format!("执行失败：{}", sanitize_single_line(&err.to_string(), 160)),
    }
}

//! Only the host handles invitations and browser sessions. No plugin code or
//! Manager tool can issue a browser credential or supply the recipient.
use super::*;
use hyper::header::HeaderValue;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

const LIFETIME: i64 = 8 * 3600;
const PATH: &str = "/_bifrost/api/plugins/app";

const MAX_SESSIONS_TOTAL: usize = 4096;
const MAX_SESSIONS_PER_PLUGIN: usize = 128;
const MAX_SESSIONS_PER_SPACE: usize = 128;
const MAX_SESSIONS_PER_INSTANCE: usize = 64;
const MAX_SESSIONS_PER_MEMBER: usize = 8;

const CLAIM_WINDOW_SECS: i64 = 300;
const CLAIM_MAX_FAILURES: usize = 5;
const CLAIM_MAX_BUCKETS: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    plugin: String,
    request: Command,
}
#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Login {
        instance: String,
    },
    Claim {
        code: String,
        instance: Option<String>,
    },
    Resume,
    Logout,
    Devices {
        instance: String,
    },
    Invite {
        instance: String,
        subject: String,
    },
    Revoke {
        instance: String,
        id: String,
    },
    Invoke {
        operation: Box<Op>,
    },
}

#[derive(Default)]
pub(in crate::plugins) struct ClaimRateLimiter {
    buckets: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl ClaimRateLimiter {
    fn check(&self, key: &str, now_secs: i64) -> Result<()> {
        let mut buckets = self.buckets.lock();
        if let Some(attempts) = buckets.get_mut(key) {
            prune_window(attempts, now_secs);
            if attempts.len() >= CLAIM_MAX_FAILURES {
                return Err(Error::RateLimited);
            }
            if attempts.is_empty() {
                buckets.remove(key);
            }
        }
        Ok(())
    }

    fn record_failure(&self, key: &str, now_secs: i64) {
        let mut buckets = self.buckets.lock();
        if buckets.len() >= CLAIM_MAX_BUCKETS && !buckets.contains_key(key) {
            buckets.retain(|_, attempts| {
                prune_window(attempts, now_secs);
                !attempts.is_empty()
            });
            if buckets.len() >= CLAIM_MAX_BUCKETS {
                if let Some(oldest_key) = buckets
                    .iter()
                    .min_by_key(|(_, attempts)| attempts.back().copied().unwrap_or(0))
                    .map(|(k, _)| k.clone())
                {
                    buckets.remove(&oldest_key);
                }
            }
        }
        let attempts = buckets.entry(key.to_owned()).or_default();
        prune_window(attempts, now_secs);
        attempts.push_back(now_secs);
    }

    fn reset(&self, key: &str) {
        self.buckets.lock().remove(key);
    }
}

fn prune_window(attempts: &mut VecDeque<i64>, now_secs: i64) {
    let cutoff = now_secs - CLAIM_WINDOW_SECS;
    while attempts.front().is_some_and(|&ts| ts <= cutoff) {
        attempts.pop_front();
    }
}

static CLAIM_LIMITER: LazyLock<ClaimRateLimiter> = LazyLock::new(ClaimRateLimiter::default);

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(in crate::plugins) struct Browser {
    secure: bool,
    cookies: String,
    session: String,
    origin: String,
    client: String,
}
impl Browser {
    pub(in crate::plugins) fn read<T>(
        req: &Request<T>,
        expected_csrf: &str,
        client_key: Option<&str>,
    ) -> Result<Self> {
        let value = |key: &str| {
            req.headers()
                .get(key)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
        };
        let origin = value("origin");
        let (scheme, host) = origin.split_once("://").ok_or(Error::Denied)?;
        let secure = scheme == "https";
        let local = matches!(host.split(':').next(), Some("localhost" | "127.0.0.1"))
            || host == "[::1]"
            || host.starts_with("[::1]:");
        let csrf = value("x-bifrost-csrf").trim();
        let expected_csrf = expected_csrf.trim();
        if !(secure || scheme == "http" && local)
            || host.is_empty()
            || !host.eq_ignore_ascii_case(value("host"))
            || !matches!(value("sec-fetch-site"), "" | "same-origin")
            || expected_csrf.is_empty()
            || !constant_time_eq(csrf.as_bytes(), expected_csrf.as_bytes())
            || value("content-type").split(';').next() != Some("application/json")
        {
            return Err(Error::Denied);
        }
        let client = client_key
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("origin:{origin}"));
        Ok(Self {
            secure,
            cookies: value("cookie").into(),
            session: value("x-bifrost-app-session").into(),
            origin: origin.into(),
            client,
        })
    }
    fn cookie_name(&self, plugin: &str) -> String {
        format!(
            "bf_app_{}",
            &hash(&format!("{}:{plugin}", self.origin))[..20]
        )
    }
    fn secret(&self, plugin: &str) -> Result<String> {
        let name = self.cookie_name(plugin);
        let mut values = self
            .cookies
            .split(';')
            .filter_map(|s| s.trim().split_once('='))
            .filter(|(k, _)| *k == name);
        let (_, v) = values.next().ok_or(Error::Denied)?;
        if values.next().is_some() || v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Denied);
        }
        Ok(self.derive(plugin, v))
    }
    // Business member sessions are intentionally decoupled from host Admin
    // cookies so standalone apps can operate across admin cookie rotations
    // and future split-origin deployments without coupling.
    fn derive(&self, plugin: &str, secret: &str) -> String {
        hash(&format!("{}:{plugin}:{secret}", self.origin))
    }
    fn set(&self, plugin: &str, secret: &str) -> HeaderValue {
        HeaderValue::from_str(&format!(
            "{}={secret}; Path={PATH}; Max-Age={}; HttpOnly; SameSite=Strict{}",
            self.cookie_name(plugin),
            if secret.is_empty() { 0 } else { LIFETIME },
            if self.secure { "; Secure" } else { "" }
        ))
        .expect("generated cookie")
    }
}

fn instance_app_policy(
    db: &Store,
    instance: &str,
) -> Result<(String, Option<manifest::AppPolicy>)> {
    let (plugin, _, _) = access::instance(db, instance)?;
    let pkg = package(db, &plugin)?;
    Ok((plugin, pkg.manifest.app))
}

fn allowed_host(db: &Store, actor: &Actor, instance: &str) -> Result<bool> {
    let permissions = actor.allowed(db, instance)?;
    let (_, policy) = instance_app_policy(db, instance)?;
    Ok(actor.role == "space" && policy.is_some_and(|p| p.allows_host(&permissions)))
}

fn eligible(db: &Store, instance: &str) -> Result<Vec<(String, String)>> {
    let (_, Some(policy)) = instance_app_policy(db, instance)? else {
        return Ok(vec![]);
    };
    let mut out = vec![];
    for (subject, epoch, permissions) in db.accounts()?.eligible_members(instance)? {
        let rights: Vec<String> = serde_json::from_str(&permissions)?;
        if policy.allows_invitee(&rights) {
            out.push((subject, epoch));
        }
    }
    Ok(out)
}

fn invite(db: &Store, actor: &Actor, instance: &str, subject: &str) -> Result<Value> {
    if !allowed_host(db, actor, instance)? {
        return Err(Error::Denied);
    }
    let (plugin, _) = instance_app_policy(db, instance)?;
    let epoch = eligible(db, instance)?
        .into_iter()
        .find(|(s, _)| s == subject)
        .ok_or(Error::Denied)?
        .1;
    let code = fresh()[..24].to_owned();
    let expires = now() + 600;
    let witness = approval_witness(db, actor, instance)?;
    db.accounts()?.offer_invite(database::OfferInvite {
        id: &fresh(),
        digest: &hash(&code),
        instance,
        subject,
        epoch: &epoch,
        witness: &encode(&witness)?,
        generation: &actions::generation(db, &plugin)?,
        expires,
    })?;
    audit(db, actor, "app.invite", instance, "ok")?;
    Ok(json!({"code":code,"expires":expires}))
}

struct Login {
    actor: Actor,
    instance: String,
    subject: String,
    binding: String,
    issuer: String,
    source: String,
}
fn claim(tx: &Store, plugin: &str, code: &str, target: Option<&str>) -> Result<Login> {
    if code.len() != 24 || package(tx, plugin)?.manifest.app.is_none() {
        return Err(Error::Denied);
    }
    let (instance, subject, epoch, issuer, generation): (String, String, String, String, String) =
        tx.accounts()?
            .consume_invite(&hash(code), now())?
            .ok_or(Error::Denied)?;
    if access::instance(tx, &instance)?.0 != plugin
        || target.is_some_and(|v| v != instance)
        || generation != actions::generation(tx, plugin)?
        || !allowed_host(tx, &serde_json::from_str(&issuer)?, &instance)?
        || !eligible(tx, &instance)?.contains(&(subject.clone(), epoch))
    {
        return Err(Error::Denied);
    }
    let binding = fresh();
    let member = fresh();
    tx.accounts()?
        .bind_app(&binding, &subject, &member, &instance)?;
    let (_, _, mount) = space::grant(
        tx,
        "app.local",
        &member,
        &instance,
        std::slice::from_ref(&binding),
    )?;
    let actor = Actor {
        role: "space".into(),
        provider: "app.local".into(),
        member,
        session: binding.clone(),
        mounts: vec![mount],
    };
    Ok(Login {
        actor,
        instance,
        subject,
        binding,
        issuer,
        source: String::new(),
    })
}

fn member_login(db: &Store, token: &str, plugin: &str, instance: String) -> Result<Login> {
    let mut actor = authenticate(db, token)?;
    if !matches!(actor.role.as_str(), "space" | "member")
        || access::instance(db, &instance)?.0 != plugin
    {
        return Err(Error::Denied);
    }
    actor.allowed(db, &instance)?;
    let mut mounts = vec![];
    for name in db.accounts()?.plugin_instances(plugin)? {
        if let Ok((_, _, grant)) = actor.grant(db, &name) {
            mounts.push(grant);
        }
    }
    actor.mounts = mounts;
    Ok(Login {
        actor,
        instance,
        subject: String::new(),
        binding: String::new(),
        issuer: String::new(),
        source: hash(token),
    })
}

// Called from authenticate_hash as well as the initial browser check so a
// revocation during a QuickJS action invalidates the final commit.
pub(super) fn recheck(db: &Store, key: &str, actor: &Actor) -> Result<()> {
    let row: Option<(String, String, String, String, String)> = db.app_session(key)?;
    if let Some((plugin, generation, instance, issuer, source)) = row {
        if actions::generation(db, &plugin).ok().as_ref() != Some(&generation)
            || actor.allowed(db, &instance).is_err()
            || !issuer.is_empty() && !allowed_host(db, &serde_json::from_str(&issuer)?, &instance)?
            || !source.is_empty() && !db.credential_live(&source, now())?
        {
            return Err(Error::Denied);
        }
    }
    Ok(())
}

// The write transaction removes an old cookie before counting its replacement.
// Budgets are isolated by space, plugin, instance, and principal so one tenant
// or member cannot exhaust session slots for other tenants.
fn check_capacity(db: &Store, actor: &Actor, plugin: &str, instance: &str) -> Result<()> {
    let accounts = db.accounts()?;
    let (total, app, space_count, local) = accounts.session_counts(plugin, instance)?;
    ensure(
        total < MAX_SESSIONS_TOTAL
            && app < MAX_SESSIONS_PER_PLUGIN
            && space_count < MAX_SESSIONS_PER_SPACE
            && local < MAX_SESSIONS_PER_INSTANCE,
        "session limit",
    )?;
    if local < MAX_SESSIONS_PER_MEMBER {
        return Ok(());
    }
    let subject = principal(db, actor, instance)?;
    let mut count = 0;
    for (_, _, _, encoded, _) in accounts.devices(instance)? {
        let other: Actor = serde_json::from_str(&encoded)?;
        let active = match principal(db, &other, instance) {
            Ok(id) => id,
            Err(Error::Denied) => continue, // revoked, no longer usable
            Err(e) => return Err(e),
        };
        if active == subject {
            count += 1;
            ensure(count < MAX_SESSIONS_PER_MEMBER, "session limit")?;
        }
    }
    Ok(())
}

fn devices(db: &Store, actor: &Actor, instance: &str, current: &str) -> Result<Value> {
    let parent = allowed_host(db, actor, instance)?;
    let subject = principal(db, actor, instance)?;
    let mut records = vec![];
    for (sid, device_subject, expires, other_actor, device_binding) in
        db.accounts()?.devices(instance)?
    {
        let other: Actor = serde_json::from_str(&other_actor)?;
        let invited = !device_binding.is_empty();
        if parent && invited || principal(db, &other, instance).ok().as_ref() == Some(&subject) {
            records.push(
                json!({"id":sid,"subject":device_subject,"current":sid==current,"expires":expires}),
            );
        }
    }
    let mut members = vec![];
    if parent {
        members = eligible(db, instance)?.into_iter().map(|x| x.0).collect();
        for (id, name, expiry) in db.accounts()?.invitations(instance)? {
            records.push(json!({"id":id,"subject":name,"expires":expiry,"pending":true}));
        }
    }
    Ok(json!({"devices":records,"members":members,"parent":parent}))
}

pub(in crate::plugins) type ResponseData = (Value, bool, Option<HeaderValue>);
pub(in crate::plugins) fn run(
    db: &mut Store,
    browser: Browser,
    key: Option<&str>,
    data: &[u8],
) -> Result<ResponseData> {
    run_with_limiter(db, browser, key, data, &CLAIM_LIMITER, now())
}

pub(in crate::plugins) fn run_with_limiter(
    db: &mut Store,
    browser: Browser,
    key: Option<&str>,
    data: &[u8],
    limiter: &ClaimRateLimiter,
    current_time: i64,
) -> Result<ResponseData> {
    let Envelope { plugin, request } = serde_json::from_slice(data)?;
    if !id(&plugin) {
        return Err(Error::Denied);
    }
    let tx = db.write()?;
    let old = browser.secret(&plugin).ok();
    if let Command::Login { .. } | Command::Claim { .. } = request {
        cleanup(&tx)?;
        let login = match request {
            Command::Login { instance } => {
                member_login(&tx, key.ok_or(Error::Denied)?, &plugin, instance)?
            }
            Command::Claim { code, instance } => {
                let bucket = format!("{}:{plugin}", browser.client);
                limiter.check(&bucket, current_time)?;
                match claim(&tx, &plugin, &code, instance.as_deref()) {
                    Ok(login) => {
                        limiter.reset(&bucket);
                        login
                    }
                    Err(err) => {
                        limiter.record_failure(&bucket, current_time);
                        return Err(err);
                    }
                }
            }
            _ => unreachable!(),
        };
        let Login {
            actor,
            instance,
            subject,
            binding,
            issuer,
            source,
        } = login;
        let generation = actions::generation(&tx, &plugin)?;
        if let Some(old) = old {
            tx.accounts()?.revoke_session(&hash(&old))?;
        }
        let sid = fresh();
        let expires = now() + LIFETIME;
        let cookie = format!("{}{}", fresh(), fresh());
        let digest = hash(&browser.derive(&plugin, &cookie));
        check_capacity(&tx, &actor, &plugin, &instance)?;
        tx.accounts()?
            .issue_credential(&digest, &encode(&actor)?, expires)?;
        tx.accounts()?.register_session(database::RegisterSession {
            id: &sid,
            credential: &digest,
            plugin: &plugin,
            generation: &generation,
            instance: &instance,
            subject: &subject,
            binding: &binding,
            issuer: &issuer,
            source: &source,
            expires,
        })?;
        audit(&tx, &actor, "app.login", &instance, "ok")?;
        tx.commit()?;
        return Ok((
            json!({"id":sid,"expires":expires,"instance":instance}),
            false,
            Some(browser.set(&plugin, &cookie)),
        ));
    }
    let token = old.ok_or(Error::Denied)?;
    let digest = hash(&token);
    if matches!(request, Command::Resume) {
        authenticate(&tx, &token)?;
        let info = tx
            .accounts()?
            .resume_session(&digest, &plugin)?
            .ok_or(Error::Denied)?;
        return Ok((info, false, None));
    }
    let sid = browser.session.as_str();
    if !tx.accounts()?.session_matches(sid, &digest, &plugin)? {
        return Err(Error::Denied);
    }
    if matches!(request, Command::Logout) {
        tx.accounts()?.close_session(sid)?;
        tx.commit()?;
        return Ok((json!({"ok":true}), false, Some(browser.set(&plugin, ""))));
    }
    let actor = authenticate(&tx, &token)?;
    let value = match request {
        Command::Invoke { operation } => {
            use bifrost_command::operation::{authorize, Caller, Operation};
            let action = match operation.as_ref() {
                Op::List {} => Operation::PluginList,
                Op::Describe { .. } => Operation::PluginDescribe,
                Op::Run { .. } => Operation::PluginRun,
                Op::Approval(_) => Operation::PluginApproval,
                Op::View { reply: false, .. } => Operation::PluginView,
                _ => return Err(Error::Denied),
            };
            authorize(Caller::Plugin, action).map_err(|_| Error::Denied)?;
            tx.commit()?;
            let (value, changed) = dispatch(db, &token, *operation)?;
            return Ok((value, changed, None));
        }
        Command::Devices { instance } => {
            cleanup(&tx)?;
            devices(&tx, &actor, &instance, sid)?
        }
        Command::Invite { instance, subject } => {
            cleanup(&tx)?;
            invite(&tx, &actor, &instance, &subject)?
        }
        Command::Revoke { instance, id } => {
            let list = devices(&tx, &actor, &instance, sid)?;
            if id == sid
                || !list["devices"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|v| v["id"] == id))
            {
                return Err(Error::Denied);
            }
            tx.accounts()?.revoke_device(&instance, &id)?;
            tx.accounts()?.cancel_invite(&instance, &id)?;
            audit(&tx, &actor, "app.revoke", &instance, "ok")?;
            json!({"ok":true})
        }
        _ => return Err(Error::Denied),
    };
    tx.commit()?;
    Ok((value, false, None))
}

fn cleanup(db: &Store) -> Result<()> {
    db.accounts()?.expire_invites(now())?;
    db.accounts()?.expire_sessions(now())?;
    Ok(())
}

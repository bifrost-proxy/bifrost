//! Private, non-versioned device credentials. Never embed these in a policy snapshot.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use tokio::sync::watch;
mod export;

#[derive(Default)]
struct Traffic {
    up: AtomicU64,
    down: AtomicU64,
    active: AtomicU64,
    last: Mutex<Option<(IpAddr, u64)>>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
pub struct Account {
    pub id: String,
    pub secret: String,
    pub address: Option<IpAddr>,
    pub rules_only: bool,
    revoked: watch::Sender<bool>,
    traffic: Arc<Traffic>,
}
impl Account {
    fn new(id: String, secret: String, address: Option<IpAddr>) -> Self {
        Self {
            id,
            secret,
            address,
            rules_only: false,
            revoked: watch::channel(false).0,
            traffic: Default::default(),
        }
    }
    pub fn connect(&self, peer: SocketAddr) -> Connection {
        *self.traffic.last.lock() = Some((peer.ip(), now()));
        self.traffic.active.fetch_add(1, Relaxed);
        Connection(self.traffic.clone())
    }
    pub fn is_revoked(&self) -> bool {
        *self.revoked.borrow()
    }
    pub async fn revoked(&self) {
        let _ = self.revoked.subscribe().wait_for(|b| *b).await;
    }
}
pub struct Connection(Arc<Traffic>);
impl Connection {
    pub fn record(&self, up: u64, down: u64) {
        self.0.up.fetch_add(up, Relaxed);
        self.0.down.fetch_add(down, Relaxed);
        if let Some((_, time)) = self.0.last.lock().as_mut() {
            *time = now();
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Relaxed);
    }
}

pub enum Endpoint {
    Tls {
        name: String,
        ca: String,
    },
    Shadowsocks {
        method: String,
        identity: String,
    },
    Wireguard {
        public_key: String,
        reserved: Vec<IpAddr>,
        private_network: bool,
    },
    ReadOnly,
}
struct Listener {
    port: u16,
    endpoint: Endpoint,
    bootstrap: Vec<Account>,
}

fn is_preferred_default_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() || export::is_unresolvable_sing_box_host(trimmed) {
        return false;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast();
    }
    host_valid(trimmed)
}

impl Listener {
    fn default_host<'a>(&'a self, local_ips: &'a [String]) -> &'a str {
        if let Endpoint::Tls { name, .. } = &self.endpoint {
            let trimmed = name.trim();
            if is_preferred_default_host(trimmed) {
                return trimmed;
            }
            if let Some(local_ip) = local_ips.first() {
                return local_ip.as_str();
            }
            if trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
                return trimmed;
            }
            return "";
        }
        local_ips.first().map(String::as_str).unwrap_or("")
    }
    fn has_startup(&self, id: &str) -> bool {
        self.bootstrap.iter().any(|a| a.id == id)
    }
    fn supported(&self) -> bool {
        !matches!(self.endpoint, Endpoint::ReadOnly)
    }
    fn generate(&self) -> String {
        let bytes = rand::random::<[u8; 32]>();
        if matches!(&self.endpoint,Endpoint::Shadowsocks{method,..} if method.contains("128")) {
            STANDARD.encode(&bytes[..16])
        } else {
            STANDARD.encode(bytes)
        }
    }
    fn accepts(&self, row: &Record) -> bool {
        match &self.endpoint {
            Endpoint::ReadOnly => false,
            Endpoint::Shadowsocks { method, .. } => {
                row.secret.len() == if method.contains("128") { 24 } else { 44 }
            }
            Endpoint::Wireguard { reserved, .. } => {
                row.address.is_some_and(|a| !reserved.contains(&a))
            }
            Endpoint::Tls { .. } => true,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
struct Record {
    protocol: String,
    name: String,
    target: String,
    enabled: bool,
    secret: String,
    feed_secret: Option<String>,
    address: Option<IpAddr>,
}
#[derive(Clone, Default, Deserialize, Serialize)]
struct Store {
    revision: u64,
    rows: BTreeMap<String, Record>,
}
#[derive(Default)]
struct State {
    store: Store,
    broken: bool,
    listeners: BTreeMap<String, Listener>,
    accounts: BTreeMap<String, Account>,
}
#[derive(Default)]
pub struct Devices {
    state: RwLock<State>,
    changes: watch::Sender<u64>,
}
impl Devices {
    pub(super) fn open(dir: &Path) -> Self {
        let devices = Self::default();
        let mut state = devices.state.write();
        match std::fs::read(dir.join("devices.json")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            bytes => match bytes
                .ok()
                .and_then(|b| serde_json::from_slice::<Store>(&b).ok())
            {
                Some(store) => {
                    for (id, r) in &store.rows {
                        state.accounts.insert(
                            id.clone(),
                            Account::new(id.clone(), r.secret.clone(), r.address),
                        );
                    }
                    state.store = store;
                }
                None => state.broken = true,
            },
        }
        drop(state);
        devices
    }
    pub fn attach(
        &self,
        protocol: &str,
        port: u16,
        endpoint: Endpoint,
        users: Vec<(String, String)>,
    ) {
        let bootstrap = users
            .into_iter()
            .map(|(id, s)| Account::new(id, s, None))
            .collect();
        self.state.write().listeners.insert(
            protocol.into(),
            Listener {
                port,
                endpoint,
                bootstrap,
            },
        );
    }
    pub fn detach(&self, protocol: &str) {
        self.state.write().listeners.remove(protocol);
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
    pub fn accounts(&self, protocol: &str) -> Vec<Account> {
        let state = self.state.read();
        let Some(l) = state.listeners.get(protocol) else {
            return vec![];
        };
        let mut result = l.bootstrap.clone();
        for (id, row) in &state.store.rows {
            if !row.enabled || l.has_startup(id) {
                continue;
            }
            if protocol == "tuic"
                && row.protocol == "wireguard"
                && state
                    .listeners
                    .get("wireguard")
                    .is_some_and(|w| w.accepts(row))
            {
                if let Some(secret) = &row.feed_secret {
                    let mut account = state.accounts[id].clone();
                    account.secret = secret.clone();
                    account.rules_only = true;
                    result.push(account);
                }
            } else if row.protocol == protocol && l.accepts(row) {
                result.push(state.accounts[id].clone());
            }
        }
        result
    }
    /// Display label for a known, authenticated account. No credential view
    /// or device-list serialization is needed on the forwarding path.
    pub fn device_name(&self, protocol: &str, user: &str) -> Option<String> {
        self.state
            .read()
            .store
            .rows
            .get(user)
            .filter(|r| r.protocol == protocol)
            .map(|r| r.name.clone())
    }

    pub fn target(&self, protocol: &str, user: &str) -> Option<String> {
        let state = self.state.read();
        state
            .store
            .rows
            .get(user)
            .filter(|r| r.protocol == protocol)
            .map(|r| {
                if r.enabled {
                    r.target.clone()
                } else {
                    "deny".into()
                }
            })
    }
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Create {
        protocol: String,
        name: String,
        target: String,
    },
    Edit {
        id: String,
        name: String,
        target: String,
    },
    Enable {
        id: String,
        enabled: bool,
    },
    Rotate {
        id: String,
    },
    Delete {
        id: String,
    },
    ExportStartup {
        protocol: String,
        id: String,
        host: String,
    },
    Export {
        id: String,
        host: String,
    },
}
#[derive(Deserialize)]
struct Change {
    revision: u64,
    #[serde(flatten)]
    command: Command,
}

fn checked(name: String, target: String, doc: &Document) -> Result<(String, String), String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 100 || name.chars().any(char::is_control) {
        return Err("Invalid device name".into());
    }
    if !matches!(target.as_str(), "auto" | "direct") && !doc.nodes.iter().any(|n| n.id == target) {
        return Err("Unknown exit".into());
    }
    Ok((name.into(), target))
}
impl Document {
    // A startup credential alone does not grant access to policy downloads.
    pub(super) fn startup_feed(&self, protocol: &str, user: &str) -> Option<&Binding> {
        self.bindings.iter().find(|b| {
            b.protocol == protocol
                && b.user == user
                && b.target == "auto"
                && matches!(protocol, "tuic" | "trojan" | "ss" | "hysteria2")
        })
    }
}

impl State {
    fn startup_export<'a>(
        &self,
        doc: &'a Document,
        p: &str,
        l: &Listener,
        a: &Account,
    ) -> Result<&'a Binding, &'static str> {
        if !l.supported() || a.secret.is_empty() || p == "wireguard" {
            return Err("missing_credentials");
        }
        if self.store.rows.get(&a.id).is_some_and(|r| r.protocol == p) {
            return Err("conflict");
        }
        doc.startup_feed(p, &a.id).ok_or("requires_auto")
    }

    fn list(&self, doc: &Document) -> Value {
        let local_ips: Vec<String> = crate::network::get_effective_local_ips()
            .into_iter()
            .map(|info| info.ip)
            .collect();
        self.list_with_local_ips(doc, &local_ips)
    }

    fn list_with_local_ips(&self, doc: &Document, local_ips: &[String]) -> Value {
        let mut rows = vec![];
        let mut listeners = vec![];
        let mut add = |protocol: &str,
                       a: &Account,
                       name: &str,
                       target: &str,
                       enabled: bool,
                       managed: bool,
                       available: bool,
                       export_blocked: Option<&str>| {
            let t = &a.traffic;
            let (ip, last) = t.last.lock().unzip();
            let active = t.active.load(Relaxed);
            let online = active > 0
                && (protocol != "wireguard"
                    || last.is_some_and(|at| now().saturating_sub(at) < 180));
            rows.push(json!({"id":a.id,"protocol":protocol,"name":name,"managed":managed,"target":target,"enabled":enabled,"available":available,"export_blocked":export_blocked,"ip":ip,"last":last,"online":online,"up":t.up.load(Relaxed),"down":t.down.load(Relaxed)}));
        };
        for (p, l) in &self.listeners {
            listeners.push(
                json!({"protocol":p,"host":l.default_host(local_ips),"port":l.port,"supported":self.listener(p).is_ok()}),
            );
            for a in &l.bootstrap {
                let b = doc
                    .bindings
                    .iter()
                    .find(|b| b.protocol == *p && b.user == a.id);
                let target = b.map_or("inherit", |b| &b.target);
                add(
                    p,
                    a,
                    b.map_or("", |b| &b.device),
                    target,
                    target != "deny",
                    false,
                    true,
                    self.startup_export(doc, p, l, a).err(),
                );
            }
        }
        for (id, r) in &self.store.rows {
            let listener = self.listener(&r.protocol).ok();
            let available = listener.is_some_and(|l| l.accepts(r));
            let conflict = listener.is_some_and(|l| l.has_startup(id));
            add(
                &r.protocol,
                &self.accounts[id],
                &r.name,
                &r.target,
                r.enabled,
                true,
                available,
                conflict.then_some("conflict"),
            );
        }
        json!({"revision":self.store.revision,"local_ips":local_ips,"listeners":listeners,"rows":rows})
    }
    fn listener(&self, p: &str) -> Result<&Listener, String> {
        if p == "wireguard" && !self.listeners.contains_key("tuic") {
            return Err("WireGuard profiles need TUIC for rule downloads".into());
        }
        self.listeners
            .get(p)
            .filter(|l| l.supported())
            .ok_or("No compatible active listener".into())
    }
}
impl Center {
    fn devices_api(&self, request: Option<Change>) -> Result<Value, String> {
        let _lock = self.writer.lock();
        let view = self.view();
        let doc = &view.document;
        let mut state = self.devices.state.write();
        if state.broken || view.broken {
            return Err("Damaged account or policy storage".into());
        }
        let Some(change) = request else {
            return Ok(state.list(doc));
        };
        if change.revision != state.store.revision {
            return Err("Revision conflict. Reload accounts.".into());
        }
        let mut next = state.store.clone();
        let mut refresh = true;
        let id = match change.command {
            Command::Create {
                protocol,
                name,
                target,
            } => {
                let (name, target) = checked(name, target, doc)?;
                let l = state.listener(&protocol)?;
                let address = if let Endpoint::Wireguard { reserved, .. } = &l.endpoint {
                    Some(
                        (2..=254)
                            .map(|i| IpAddr::from([10, 77, 0, i]))
                            .find(|ip| {
                                !reserved.contains(ip)
                                    && !next.rows.values().any(|r| r.address == Some(*ip))
                            })
                            .ok_or("WireGuard address pool full")?,
                    )
                } else {
                    None
                };
                let id = uuid::Uuid::new_v4().to_string();
                next.rows.insert(
                    id.clone(),
                    Record {
                        protocol,
                        name,
                        target,
                        enabled: true,
                        secret: l.generate(),
                        feed_secret: address.map(|_| l.generate()),
                        address,
                    },
                );
                id
            }
            Command::Edit { id, name, target } => {
                let row = next.rows.get_mut(&id).ok_or("Unknown device")?;
                (row.name, row.target) = checked(name, target, doc)?;
                refresh = false;
                id
            }
            Command::Enable { id, enabled } => {
                next.rows.get_mut(&id).ok_or("Unknown device")?.enabled = enabled;
                id
            }
            Command::Rotate { id } => {
                let row = next.rows.get_mut(&id).ok_or("Unknown device")?;
                let l = state.listener(&row.protocol)?;
                row.secret = l.generate();
                row.feed_secret = row.address.map(|_| l.generate());
                id
            }
            Command::Delete { id } => {
                next.rows.remove(&id).ok_or("Unknown device")?;
                id
            }
            Command::ExportStartup { protocol, id, host } => {
                let l = state.listener(&protocol)?;
                let a = l
                    .bootstrap
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or("Unknown startup account")?;
                let binding = state.startup_export(doc, &protocol, l, a)?;
                let record = Record {
                    name: if binding.device.is_empty() {
                        format!("Bifrost {protocol}")
                    } else {
                        binding.device.clone()
                    },
                    protocol,
                    target: binding.target.clone(),
                    enabled: true,
                    secret: a.secret.clone(),
                    address: None,
                    feed_secret: None,
                };
                if !l.accepts(&record) {
                    return Err("Device unavailable".into());
                }
                return export::profile(&id, &record, l, &host, None);
            }
            Command::Export { id, host } => {
                let r = next.rows.get(&id).ok_or("Unknown device")?;
                let l = state.listener(&r.protocol)?;
                if !r.enabled || l.has_startup(&id) || !l.accepts(r) {
                    return Err("Device unavailable".into());
                }
                return export::profile(&id, r, l, &host, state.listeners.get("tuic"));
            }
        };
        next.revision = next.revision.checked_add(1).ok_or("Revision overflow")?;
        let path = self.path.with_file_name("devices.json");
        let save = || -> std::io::Result<()> {
            let mut f = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            f.write_all(&serde_json::to_vec(&next)?)?;
            f.as_file().sync_all()?;
            f.persist(&path)?;
            Ok(())
        };
        save().map_err(|_| "Cannot persist accounts")?;
        if refresh {
            let old = state.accounts.remove(&id);
            if let Some(r) = next.rows.get(&id) {
                let mut a = Account::new(id.clone(), r.secret.clone(), r.address);
                if let Some(previous) = &old {
                    a.traffic = previous.traffic.clone();
                }
                state.accounts.insert(id.clone(), a);
            }
            if let Some(a) = old {
                a.revoked.send_replace(true);
            }
        }
        state.store = next;
        self.devices.changes.send_replace(state.store.revision);
        Ok(state.list(doc))
    }
}

pub(crate) async fn handle(
    req: Request<
        impl hyper::body::Body<
            Data = hyper::body::Bytes,
            Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        >,
    >,
    center: Arc<Center>,
) -> Response<BoxBody> {
    let request = match *req.method() {
        Method::GET => None,
        Method::POST => {
            let Ok(body) = Limited::new(req.into_body(), 4096).collect().await else {
                return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Request too large");
            };
            let Ok(change) = serde_json::from_slice(&body.to_bytes()) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid account request");
            };
            Some(change)
        }
        _ => return error_response(StatusCode::METHOD_NOT_ALLOWED, "Expected GET or POST"),
    };
    let mut response = match tokio::task::spawn_blocking(move || center.devices_api(request)).await
    {
        Ok(Ok(value)) => json_response(&value),
        Ok(Err(msg)) => error_response(
            if msg.starts_with("Revision conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            },
            &msg,
        ),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Account task failed"),
    };
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    response
}

fn single_header<'a>(
    headers: &'a hyper::HeaderMap,
    name: &str,
) -> std::result::Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

fn parse_host_authority(host: &str) -> Option<hyper::http::uri::Authority> {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.contains('@') {
        return None;
    }
    trimmed.parse::<hyper::http::uri::Authority>().ok()
}

fn is_loopback_host(authority: &hyper::http::uri::Authority) -> bool {
    matches!(authority.host(), "127.0.0.1" | "[::1]" | "localhost")
}

fn is_json_content_type<B>(req: &Request<B>) -> bool {
    req.method() != Method::POST
        || req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
            })
}

pub(crate) fn is_same_origin_for_host(origin: &str, host: &str) -> bool {
    let Some((scheme, rest)) = origin.trim().split_once("://") else {
        return false;
    };
    let default_port = if scheme.eq_ignore_ascii_case("http") {
        80u16
    } else if scheme.eq_ignore_ascii_case("https") {
        443u16
    } else {
        return false;
    };
    let (Some(host_authority), Some(origin_authority)) =
        (parse_host_authority(host), parse_host_authority(rest))
    else {
        return false;
    };
    if !origin_authority
        .host()
        .eq_ignore_ascii_case(host_authority.host())
    {
        return false;
    }
    let origin_port = origin_authority.port_u16().unwrap_or(default_port);
    match host_authority.port_u16() {
        Some(host_port) => origin_port == host_port,
        None => origin_port == default_port,
    }
}

pub(crate) fn is_allowed_origin_for_local_request(origin: &str, host: &str) -> bool {
    let origin_trimmed = origin.trim();
    if origin_trimmed.is_empty() {
        return false;
    }
    if origin_trimmed.eq_ignore_ascii_case("tauri://localhost")
        || origin_trimmed.eq_ignore_ascii_case("http://tauri.localhost")
        || origin_trimmed.eq_ignore_ascii_case("https://tauri.localhost")
    {
        return true;
    }
    let Some(authority) = parse_host_authority(host) else {
        return false;
    };
    is_loopback_host(&authority) && is_same_origin_for_host(origin_trimmed, host)
}

pub(crate) fn local_request<B>(req: &Request<B>) -> bool {
    let headers = req.headers();
    let Ok(Some(host)) = single_header(headers, "host") else {
        return false;
    };
    let Some(authority) = parse_host_authority(host) else {
        return false;
    };
    let (Ok(origin), Ok(site)) = (
        single_header(headers, "origin"),
        single_header(headers, "sec-fetch-site"),
    ) else {
        return false;
    };
    if site.is_some_and(|s| s.trim().eq_ignore_ascii_case("cross-site")) && origin.is_none() {
        return false;
    }
    is_loopback_host(&authority)
        && origin.is_none_or(|value| is_allowed_origin_for_local_request(value, host))
        && is_json_content_type(req)
}

pub(crate) fn remote_request<B>(req: &Request<B>) -> bool {
    let headers = req.headers();
    let Ok(Some(host)) = single_header(headers, "host") else {
        return false;
    };
    if parse_host_authority(host).is_none() {
        return false;
    }
    let (Ok(origin), Ok(site)) = (
        single_header(headers, "origin"),
        single_header(headers, "sec-fetch-site"),
    ) else {
        return false;
    };
    if site.is_some_and(|s| s.trim().eq_ignore_ascii_case("cross-site")) {
        return false;
    }
    origin.is_none_or(|value| is_same_origin_for_host(value, host)) && is_json_content_type(req)
}

#[cfg(test)]
mod tests;

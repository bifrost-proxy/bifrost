mod cli;
mod toolbox;
pub use toolbox::toolbox;
#[cfg(test)]
mod cli_tests;
use super::*;
pub(crate) use cli::cli;
use serde_json::{json, Value};
use std::{io::Write, rc::Rc};
use tokio::task::JoinHandle;

#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Selection {
    profile: String,
    mode: String,
    direct: Vec<String>,
    auto: bool,
    outbound_only: bool,
    listen_tcp: Vec<u16>,
    listen_udp: Vec<u16>,
}
fn default_mode(dir: &Path, name: &str) -> io::Result<&'static str> {
    Ok(if profile::load(dir, name)?.keys.is_some() {
        "private"
    } else {
        "profile"
    })
}
impl Selection {
    fn command(&self, dir: &Path) -> io::Result<Command> {
        let p = profile::load(dir, &self.profile)?;
        p.peers.validate_mode(&self.mode)?;
        if (self.mode != "smart" && !self.direct.is_empty())
            || !matches!(&*self.mode, "global" | "private" | "smart" | "profile")
            || (self.mode != "private"
                && !(p.peers.wide && self.mode == "global")
                && p.gateway.is_none()
                && (p.keys.is_some() || self.mode != "profile"))
            || (self.mode == "private" && p.keys.is_none())
            || self.direct.len() > 128
            || self.listen_tcp.len() + self.listen_udp.len() > 128
            || self
                .listen_tcp
                .iter()
                .chain(&self.listen_udp)
                .any(|v| *v == 0)
            || (self.outbound_only && (!self.listen_tcp.is_empty() || !self.listen_udp.is_empty()))
        {
            return Err(invalid("Invalid mode, profile or port list"));
        }
        let direct = self
            .direct
            .iter()
            .map(|v| v.parse().map_err(|_| invalid("Invalid direct network")))
            .collect::<io::Result<_>>()?;
        Ok(Command::Connect {
            profile: self.profile.clone(),
            mode: self.mode.clone(),
            direct,
            options: Options {
                service: ["http:tcp", "https:tcp", "sill:tcp", "ssh:tcp"]
                    .map(String::from)
                    .to_vec(),
                ..Default::default()
            },
            outbound_only: self.outbound_only,
            listen_tcp: self.listen_tcp.clone(),
            listen_udp: self.listen_udp.clone(),
        })
    }
}
fn options_path(dir: &Path, name: &str) -> io::Result<PathBuf> {
    Ok(profile::path(dir, name)?.with_extension("settings.json"))
}

fn saved_options(dir: &Path, name: &str) -> io::Result<Option<Selection>> {
    let file = options_path(dir, name)?;
    if !file.try_exists()? {
        return Ok(None);
    }
    let settings: Selection = serde_json::from_slice(&profile::bytes(&file)?)?;
    if settings.profile != name {
        return Err(invalid("Mismatched saved profile"));
    }
    Ok(Some(settings))
}

fn write_settings(dir: &Path, dest: PathBuf, config: &Selection) -> io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&serde_json::to_vec(config)?)?;
    temp.as_file().sync_all()?;
    temp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}

fn profiles(dir: &Path) -> io::Result<Vec<Value>> {
    let mut list = Vec::new();
    let current = read_selection(dir)?;
    for file in fs::read_dir(dir)? {
        let file = file?;
        let file_name = file.file_name();
        if let Some(name) = file_name
            .to_str()
            .and_then(|v| v.strip_prefix("profile-"))
            .and_then(|v| v.strip_suffix(".bpf"))
        {
            if file.file_type()?.is_file() {
                if let Ok(p) = profile::load(dir, name) {
                    let settings = match current.as_ref().filter(|c| c.profile == name) {
                        Some(c) => Some(c.clone()),
                        None => saved_options(dir, name)?,
                    };
                    list.push(json!({"name":name,"settings":settings,"ip":p.ip,"protocol":p.gateway.as_ref().map(|g|g.protocol.name()).or_else(||p.keys.is_none().then_some("direct")),"private":p.keys.is_some(),"detour":p.detour}));
                }
            }
        }
    }
    list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(list)
}
struct Manager {
    root: PathBuf,
    journal: flows::Journal,
    selected: Option<Selection>,
    running: Option<JoinHandle<io::Result<String>>>,
    failure: Option<String>,
    system: bool,
}
fn read_selection(root: &Path) -> io::Result<Option<Selection>> {
    let path = root.join("connection.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&profile::bytes(&path)?)?))
}
// A foreground client owns the adapter lock but has no managed selection.
// Never infer its profile from a saved selection or trust a stale descriptor.
fn foreground_active(dir: &Path) -> io::Result<bool> {
    Ok(dir.join("session.json").try_exists()? && try_session_lock(dir)?.is_none())
}

async fn foreground_action(dir: &Path, path: &str, online: bool) -> io::Result<Value> {
    let command = match path {
        "/state" => {
            let status: Value = serde_json::from_str(&request(dir, Command::Status).await?)?;
            return Ok(json!({
                "manager_online":online, "foreground":true, "system":false,
                "running":true, "selection":null, "profiles":profiles(dir)?,
                "status":status, "error":null
            }));
        }
        "/metrics" => {
            let diagnostics: Value = serde_json::from_str(&request(dir, Command::Metrics).await?)?;
            return Ok(json!({
                "manager_online": online,
                "foreground": true,
                "system": false,
                "running": true,
                "diagnostics": diagnostics
            }));
        }
        "/disconnect" => Command::Disconnect,
        "/reconnect" => Command::Reconnect,
        _ => return Err(invalid("Disconnect the foreground VPN first")),
    };
    request(dir, command).await?;
    Ok(json!({"ok":true}))
}

impl Manager {
    fn start(&mut self, config: &Selection) -> io::Result<()> {
        if self.running.is_some() {
            return Err(invalid("Disconnect first"));
        }
        let dir = self.root.clone();
        let cmd = config.command(&dir)?;
        self.failure = None;
        self.running = Some(tokio::task::spawn_local(
            flows::CURRENT.scope(self.journal.clone(), async move {
                Box::pin(execute(cmd, &dir)).await
            }),
        ));
        Ok(())
    }
    async fn stop(&mut self) {
        if let Some(task) = self.running.take() {
            task.abort();
            let _ = task.await;
        }
        self.failure = None;
    }
    async fn check(&mut self) {
        if self.running.as_ref().is_some_and(|t| t.is_finished()) {
            let r = self.running.take().unwrap().await;
            self.failure = match r {
                Ok(Ok(_)) => None,
                Ok(Err(e)) if !self.system && e.kind() == io::ErrorKind::PermissionDenied => {
                    Some("VPN service required".into())
                }
                Ok(Err(e)) if e.kind() == io::ErrorKind::InvalidInput => Some(e.to_string()),
                _ => Some("VPN stopped. Check adapter permissions and routes.".into()),
            }
        }
    }
    async fn action(&mut self, path: &str, data: &[u8]) -> io::Result<Value> {
        self.check().await;
        if !self.system
            && self.running.is_none()
            && path != "/flows"
            && foreground_active(&self.root)?
        {
            return foreground_action(&self.root, path, true).await;
        }
        self.apply(path, data).await
    }

    async fn apply(&mut self, path: &str, data: &[u8]) -> io::Result<Value> {
        let dir = &self.root;
        match path {
            "/flows" => return Ok(serde_json::to_value(self.journal.snapshot())?),
            "/metrics" => {
                let diagnostics = if self.running.is_some() {
                    request(dir, Command::Metrics)
                        .await
                        .ok()
                        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                } else {
                    None
                };
                return Ok(json!({
                    "manager_online": true,
                    "running": self.running.is_some(),
                    "system": self.system,
                    "diagnostics": diagnostics
                }));
            }
            "/state" => {
                let status = if self.running.is_some() {
                    request(dir, Command::Status)
                        .await
                        .ok()
                        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                } else {
                    None
                };
                return Ok(
                    json!({"manager_online":true,"profiles":profiles(dir)?,"selection":self.selected,"running":self.running.is_some(),"status":status,"error":self.failure,"system":self.system}),
                );
            }
            "/save" | "/connect" | "/start" | "/switch" => {
                if self.running.is_some() && path != "/switch" {
                    return Err(invalid("Disconnect before editing"));
                }
                let config: Selection = if matches!(path, "/start" | "/switch") {
                    let requested: Option<String> = serde_json::from_slice(data)?;
                    match requested {
                        Some(name) if self.selected.as_ref().is_none_or(|c| c.profile != name) => {
                            match saved_options(dir, &name)? {
                                Some(saved) => saved,
                                None => Selection {
                                    mode: default_mode(dir, &name)?.into(),
                                    profile: name,
                                    ..Default::default()
                                },
                            }
                        }
                        _ => self
                            .selected
                            .clone()
                            .ok_or_else(|| invalid("No saved profile"))?,
                    }
                } else {
                    serde_json::from_slice(data)?
                };
                config.command(dir)?;
                // connection.json is the only startup selection. Remember the previous
                // profile's routing and inbound restrictions independently on switch.
                if let Some(old) = self
                    .selected
                    .as_ref()
                    .filter(|c| c.profile != config.profile)
                {
                    write_settings(dir, options_path(dir, &old.profile)?, old)?;
                }
                write_settings(dir, dir.join("connection.json"), &config)?;
                self.failure = None;
                self.selected = Some(config.clone());
                if path == "/switch" {
                    self.stop().await;
                }
                if path != "/save" {
                    self.start(&config)?
                }
            }
            "/setup" if !self.system && self.running.is_none() && data.is_empty() => {
                startup::open().await?;
            }
            _ if self.running.is_some()
                && (path == "/refresh-rules" || path.starts_with("/rules/")) =>
            {
                let action = if path == "/refresh-rules" {
                    crate::RulesAction::Refresh
                } else {
                    parse_rules_path(path)?
                };
                let raw = request(dir, Command::Rules { action }).await?;
                return Ok(serde_json::from_str(&raw)?);
            }
            "/disconnect" => self.stop().await,
            "/reconnect" => {
                let config = self
                    .selected
                    .clone()
                    .ok_or_else(|| invalid("No selection"))?;
                self.stop().await;
                self.start(&config)?;
            }
            _ if path.starts_with("/import/") => {
                let dest = profile::path(dir, &path[8..])?;
                profile::parse(data)?;
                profile::persist(dir, &dest, data)?;
            }
            _ if path.starts_with("/remove/") => {
                let name = &path[8..];
                let dest = profile::path(dir, name)?;
                if self.running.is_some() {
                    return Err(invalid("Disconnect first"));
                }
                if !dest.is_file() {
                    return Err(invalid("Missing profile"));
                }
                let saved = options_path(dir, name)?;
                if saved.try_exists()? {
                    fs::remove_file(saved)?;
                }
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.profile.eq_ignore_ascii_case(name))
                {
                    fs::remove_file(dir.join("connection.json"))?;
                    self.selected = None;
                    self.failure = None;
                }
                crate::internet::sync::remove(&dest)?;
                fs::remove_file(dest)?;
            }
            _ => return Err(invalid("Unknown action")),
        }
        Ok(json!({"ok":true}))
    }
}
fn parse_rules_path(path: &str) -> io::Result<crate::RulesAction> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let idx = |s: &str| s.parse::<usize>().map_err(|_| invalid("Invalid index"));
    let flag = |s: &str| s.parse::<bool>().map_err(|_| invalid("Invalid flag"));
    Ok(match parts.as_slice() {
        ["rules", "refresh"] => crate::RulesAction::Refresh,
        ["rules", "test"] => crate::RulesAction::Test,
        ["rules", "rule", i, on] => crate::RulesAction::Rule {
            index: idx(i)?,
            enabled: flag(on)?,
        },
        ["rules", "node", i, on] => crate::RulesAction::Node {
            index: idx(i)?,
            enabled: flag(on)?,
        },
        ["rules", "select", g, m] => crate::RulesAction::Select {
            group: idx(g)?,
            member: idx(m)?,
        },
        _ => return Err(invalid("Unknown rules action")),
    })
}
type Shared = Rc<tokio::sync::Mutex<Manager>>;
fn response(code: u16, mime: &str, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder().status(code).header("Content-Type",mime)
    .header("Cache-Control","no-store").header("X-Content-Type-Options","nosniff")
    .header("Referrer-Policy","no-referrer")
    .header("Content-Security-Policy","default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
    .body(Full::new(body.into())).unwrap()
}
async fn handle<B: hyper::body::Body<Data = Bytes>>(
    local: Local,
    manager: Shared,
    r: Request<B>,
) -> Result<Response<Full<Bytes>>, Infallible>
where
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let path = r.uri().path().to_owned();
    let h = r.headers();
    let no = || Ok(response(403, "text/plain", "Forbidden"));
    if h.get(HOST).is_none_or(|v| v != local.host().as_str())
        || h.get(ORIGIN).is_some_and(|v| v != local.url().as_str())
    {
        return no();
    }
    if path == "/" && r.method() == "GET" {
        return Ok(response(
            200,
            "text/html; charset=utf-8",
            include_str!("../manager.html"),
        ));
    }
    if r.method() != "POST"
        || h.get(AUTHORIZATION)
            .is_none_or(|v| v != local.auth().as_str())
    {
        return no();
    }
    let limit = if path.starts_with("/import/") {
        1024 * 1024
    } else {
        16384
    };
    let Ok(data) = http_body_util::Limited::new(r.into_body(), limit)
        .collect()
        .await
    else {
        return Ok(response(413, "text/plain", "Invalid upload"));
    };
    let Ok(mut guard) = timeout(Duration::from_secs(3), manager.lock()).await else {
        return Ok(response(409, "text/plain", "Manager busy. Retry shortly."));
    };
    Ok(match guard.action(&path, &data.to_bytes()).await {
        Ok(v) => response(200, "application/json", v.to_string()),
        Err(e) => response(
            400,
            "text/plain; charset=utf-8",
            match e.kind() {
                _ if path == "/setup" => {
                    "系统授权已取消，或服务未能启动。请检查系统授权和服务状态。"
                }
                io::ErrorKind::AlreadyExists => "同名配置已存在。请更换本地名称后重试。",
                io::ErrorKind::InvalidInput if path.starts_with("/import/") => {
                    "配置不兼容，请检查协议、WireGuard、路由和 DNS 设置。暂不支持脚本和扩展。"
                }
                io::ErrorKind::InvalidInput => "Check profile, mode and access settings",
                _ => "Operation failed. Check file and permissions.",
            },
        ),
    })
}
pub fn url(dir: &Path) -> io::Result<String> {
    profile::prepare(dir)?;
    let local: Local = serde_json::from_slice(&profile::bytes(&dir.join("manager.json"))?)?;
    Ok(format!("{}/#{}", local.url(), local.token))
}
/// Only the local Core collector calls this. The WebUI action enum deliberately
/// does not accept a log retrieval command or a manager address.
pub async fn client_flows(root: &Path) -> io::Result<Vec<flows::Flow>> {
    let dir = root.join("vpn");
    let system = dir.join("use-service").try_exists()?;
    let endpoint = if system {
        startup::access::endpoint(&startup::root())
    } else {
        dir.join("manager.json")
    };
    if !endpoint.try_exists()? {
        return Ok(vec![]);
    }
    let local: Local = serde_json::from_slice(&profile::bytes(&endpoint)?)?;
    uuid::Uuid::parse_str(&local.token).map_err(|_| invalid("Invalid VPN service"))?;
    let reply = match cli::send(&local, "/flows", vec![]).await {
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Ok(vec![]),
        result => result?,
    };
    Ok(serde_json::from_str(&reply)?)
}
fn manager_lock(dir: &Path) -> io::Result<fs::File> {
    fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("manager.lock"))
}
pub async fn run(dir: &Path, system: bool) -> io::Result<String> {
    profile::prepare(dir)?;
    let lock = manager_lock(dir)?;
    lock.try_lock()
        .map_err(|_| invalid("Use vpn dashboard to access the running manager"))?;
    serve_locked(dir, system, lock, None, Default::default()).await
}

// An embedded manager starts only on an explicit connection request. It must
// neither print its capability to proxy logs nor connect a previously saved profile.
async fn serve_locked(
    dir: &Path,
    system: bool,
    _lock: fs::File,
    ready: Option<tokio::sync::oneshot::Sender<Local>>,
    journal: flows::Journal,
) -> io::Result<String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let local = Local {
        port: listener.local_addr()?.port(),
        token: uuid::Uuid::new_v4().to_string(),
    };
    let file = dir.join("manager.json");
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&serde_json::to_vec(&local)?)?;
    tmp.persist(&file).map_err(|e| e.error)?;
    let _lease = Lease(file);
    if system {
        startup::access::renew(dir)?;
    }
    let selected = read_selection(dir)?;
    let embedded = ready.is_some();
    if let Some(ready) = ready {
        ready
            .send(local.clone())
            .map_err(|_| invalid("VPN request cancelled"))?;
    } else if !system {
        println!("{}", url(dir)?)
    }
    let mut state = Manager {
        journal,
        root: dir.into(),
        selected: selected.clone(),
        running: None,
        failure: None,
        system,
    };
    let tasks = tokio::task::LocalSet::new();
    tasks.run_until(async move{
        if let Some(c)=selected.filter(|c|c.auto && !embedded){
            if state.start(&c).is_err(){state.failure=Some("Check startup profile".into())}
        }
        let shared=Rc::new(tokio::sync::Mutex::new(state));
        let mut clients=tokio::task::JoinSet::new();
        loop{tokio::select!{
            _=tokio::signal::ctrl_c()=>break,
            Some(_)=clients.join_next()=>{},
            accepted=listener.accept(),if clients.len()<16=>{
                let (socket,_)=accepted?;
                let shared=shared.clone();
                let local=local.clone();
                clients.spawn_local(async move{
                    let serve=hyper::service::service_fn(move|r|handle(local.clone(),shared.clone(),r));
                    let _=timeout(Duration::from_secs(120),hyper::server::conn::http1::Builder::new()
                        .keep_alive(false).serve_connection(TokioIo::new(socket),serve)).await;
                });
            }
        }}
        shared.lock().await.stop().await;
        Ok(String::new())
    }).await
}

#[cfg(test)]
pub(crate) async fn serve_journal(dir: &Path, journal: flows::Journal) {
    profile::prepare(dir).unwrap();
    let lock = manager_lock(dir).unwrap();
    lock.try_lock().unwrap();
    let (tx, _rx) = tokio::sync::oneshot::channel();
    serve_locked(dir, false, lock, Some(tx), journal)
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn proxy() -> Value {
        json!({"outbounds":[{"type":"trojan","tag":"gateway","server":"127.0.0.1","server_port":1,"password":"secret-for-test","tls":{"enabled":true,"server_name":"localhost"}}]})
    }
    #[tokio::test]
    async fn selection_and_manager_lifecycle() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path().join("vpn");
                profile::prepare(&dir).unwrap();
                let mut manager = Manager {
                    journal: Default::default(),
                    root: dir.clone(),
                    selected: read_selection(&dir).unwrap(),
                    system: false,
                    failure: None,
                    running: None,
                };
                let config = json!({"profile":"example","mode":"smart","direct":["192.0.2.0/24"]})
                    .to_string();
                assert!(manager.action("/reconnect", b"").await.is_err());
                let file = proxy().to_string();
                manager
                    .action("/import/example", file.as_bytes())
                    .await
                    .unwrap();
                assert!(manager
                    .action("/import/example", file.as_bytes())
                    .await
                    .is_err());
                assert!(manager
                    .action("/import/../other", file.as_bytes())
                    .await
                    .is_err());
                for bad in [
                    json!({"mode":"private"}),
                    json!({"mode":"global","listen_tcp":[0]}),
                    json!({"mode":"smart","direct":["bad"]}),
                    json!({"mode":"smart","outbound_only":true,"listen_udp":[2]}),
                ] {
                    let mut bad = bad;
                    bad["profile"] = json!("example");
                    assert!(manager
                        .action("/save", bad.to_string().as_bytes())
                        .await
                        .is_err())
                }
                manager.action("/save", config.as_bytes()).await.unwrap();
                assert!(read_selection(&dir).unwrap() == manager.selected);
                let state = manager.action("/state", b"").await.unwrap();
                assert_eq!(state["profiles"][0]["protocol"], "trojan");
                assert!(!state.to_string().contains("secret-for-test"));
                // Never allow a TUN to be opened, including on a privileged CI host.
                let _locked = control::lock(&dir).unwrap();
                manager.action("/connect", config.as_bytes()).await.unwrap();
                assert!(manager.action("/remove/example", b"").await.is_err());
                assert!(manager.action("/save", config.as_bytes()).await.is_err());
                assert_eq!(
                    manager.action("/state", b"").await.unwrap()["running"],
                    true
                );
                manager.action("/reconnect", b"").await.unwrap();
                tokio::task::yield_now().await;
                manager.check().await;
                assert!(manager.failure.is_some());
                manager.action("/disconnect", b"").await.unwrap();
                manager.action("/remove/example", b"").await.unwrap();
                assert!(profiles(&dir).unwrap().is_empty());
                assert!(manager.action("/unknown", b"").await.is_err());
                manager.running = Some(tokio::task::spawn_local(async {
                    Err(io::ErrorKind::PermissionDenied.into())
                }));
                tokio::task::yield_now().await;
                manager.check().await;
                assert_eq!(manager.failure.as_deref(), Some("VPN service required"));
            })
            .await
    }
    #[tokio::test]
    async fn loopback_management_requires_capability() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vpn");
        assert!(client_flows(tmp.path()).await.unwrap().is_empty());
        let check = async {
            while !dir.join("manager.json").exists() {
                tokio::task::yield_now().await
            }
            let local: Local =
                serde_json::from_slice(&fs::read(dir.join("manager.json")).unwrap()).unwrap();
            assert_eq!(
                execute(Command::Dashboard, &dir).await.unwrap(),
                url(&dir).unwrap()
            );
            assert!(client_flows(tmp.path()).await.unwrap().is_empty());
            for (method, path, origin, auth, code) in [
                ("GET", "/", "", false, 200),
                ("POST", "/flows", "", false, 403),
                ("POST", "/flows", "http://example.org", true, 403),
                ("POST", "/state", "", false, 403),
                ("POST", "/state", "http://example.org", true, 403),
                ("POST", "/state", "", true, 200),
                ("POST", "/save", "", true, 400),
                ("POST", "/import/test", "", true, 200),
                ("POST", "/import/test", "", true, 400),
            ] {
                let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local.port))
                    .await
                    .unwrap();
                let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
                    .await
                    .unwrap();
                tokio::spawn(conn);
                let mut r = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(HOST, local.host());
                if auth {
                    r = r.header(AUTHORIZATION, local.auth())
                }
                if !origin.is_empty() {
                    r = r.header(ORIGIN, origin)
                }
                let res = tx
                    .send_request(r.body(Full::new(Bytes::from(proxy().to_string()))).unwrap())
                    .await
                    .unwrap();
                assert_eq!(res.status(), code)
            }
        };
        tokio::select! {r=run(&dir,true)=>panic!("{r:?}"),r=timeout(Duration::from_secs(5),check)=>r.unwrap()}
    }

    #[tokio::test]
    async fn manager_forwards_live_rule_requests_to_active_session() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vpn");
        profile::prepare(&dir).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let local = Local {
            port: listener.local_addr().unwrap().port(),
            token: uuid::Uuid::new_v4().to_string(),
        };
        profile::persist(
            &dir,
            &dir.join("session.json"),
            &serde_json::to_vec(&local).unwrap(),
        )
        .unwrap();
        let serve = async {
            for expected in [
                "/rules/refresh",
                "/rules/select/2/1",
                "/metrics",
                "/metrics",
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let svc = hyper::service::service_fn(
                    move |r: Request<hyper::body::Incoming>| async move {
                        assert_eq!(r.uri().path(), expected);
                        Ok::<_, Infallible>(response(
                            200,
                            "application/json",
                            json!({"path":expected}).to_string(),
                        ))
                    },
                );
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(socket), svc)
                    .await
                    .unwrap();
            }
        };
        let mut manager = Manager {
            journal: Default::default(),
            root: dir,
            selected: None,
            running: Some(tokio::spawn(std::future::pending())),
            failure: None,
            system: true,
        };
        let check = async {
            assert_eq!(
                manager.action("/refresh-rules", &[]).await.unwrap()["path"],
                "/rules/refresh"
            );
            assert_eq!(
                manager.action("/rules/select/2/1", &[]).await.unwrap()["path"],
                "/rules/select/2/1"
            );
            assert!(manager.action("/rules/invalid", &[]).await.is_err());
            let metrics = manager.action("/metrics", &[]).await.unwrap();
            assert_eq!(metrics["running"], true);
            assert_eq!(metrics["diagnostics"]["path"], "/metrics");
            manager.stop().await;
            let stopped_metrics = manager.action("/metrics", &[]).await.unwrap();
            assert_eq!(stopped_metrics["running"], false);
            assert!(stopped_metrics["diagnostics"].is_null());
            let fg_metrics = foreground_action(&manager.root, "/metrics", true)
                .await
                .unwrap();
            assert_eq!(fg_metrics["foreground"], true);
            assert_eq!(fg_metrics["diagnostics"]["path"], "/metrics");
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(serve, check);
        })
        .await
        .unwrap();
    }
}

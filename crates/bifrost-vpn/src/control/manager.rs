use super::*;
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
impl Selection {
    fn command(&self, dir: &Path) -> io::Result<Command> {
        let p = profile::load(dir, &self.profile)?;
        if !matches!(&*self.mode, "global" | "private" | "smart" | "profile")
            || (self.mode != "private" && p.gateway.is_none())
            || (self.mode == "private" && p.keys.is_none())
            || (self.mode != "smart" && !self.direct.is_empty())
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
fn profiles(dir: &Path) -> io::Result<Vec<Value>> {
    let mut list = Vec::new();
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
                    list.push(json!({"name":name,"ip":p.ip,"protocol":p.gateway.as_ref().map(|g|g.protocol.name()),"private":p.keys.is_some(),"detour":p.detour}));
                }
            }
        }
    }
    list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(list)
}
struct Manager {
    root: PathBuf,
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
impl Manager {
    fn start(&mut self, config: &Selection) -> io::Result<()> {
        if self.running.is_some() {
            return Err(invalid("Disconnect first"));
        }
        let dir = self.root.clone();
        let cmd = config.command(&dir)?;
        self.failure = None;
        self.running = Some(tokio::task::spawn_local(async move {
            Box::pin(execute(cmd, &dir)).await
        }));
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
                Ok(Err(e)) if e.kind() == io::ErrorKind::InvalidInput => Some(e.to_string()),
                _ => Some("VPN stopped. Check adapter permissions and routes.".into()),
            }
        }
    }
    async fn action(&mut self, path: &str, data: &[u8]) -> io::Result<Value> {
        self.check().await;
        let dir = &self.root;
        match path {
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
                    json!({"profiles":profiles(dir)?,"selection":self.selected,"running":self.running.is_some(),"status":status,"error":self.failure,"system":self.system}),
                );
            }
            "/save" | "/connect" => {
                if self.running.is_some() {
                    return Err(invalid("Disconnect before editing"));
                }
                let config: Selection = serde_json::from_slice(data)?;
                config.command(dir)?;
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                temp.write_all(&serde_json::to_vec(&config)?)?;
                temp.as_file().sync_all()?;
                temp.persist(dir.join("connection.json"))
                    .map_err(|e| e.error)?;
                self.selected = Some(config.clone());
                if path == "/connect" {
                    self.start(&config)?
                }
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
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.profile.eq_ignore_ascii_case(name))
                {
                    fs::remove_file(dir.join("connection.json"))?;
                    self.selected = None;
                }
                fs::remove_file(dest)?;
            }
            _ => return Err(invalid("Unknown action")),
        }
        Ok(json!({"ok":true}))
    }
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
    if !h.get(HOST).is_some_and(|v| v == local.host().as_str())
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
        || !h
            .get(AUTHORIZATION)
            .is_some_and(|v| v == local.auth().as_str())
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
    let mut guard = manager.lock().await;
    Ok(match guard.action(&path, &data.to_bytes()).await {
        Ok(v) => response(200, "application/json", v.to_string()),
        Err(e) => response(
            400,
            "text/plain; charset=utf-8",
            match e.kind() {
                io::ErrorKind::AlreadyExists => "Profile already exists",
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
pub async fn run(dir: &Path, system: bool) -> io::Result<String> {
    profile::prepare(dir)?;
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("manager.lock"))?;
    lock.try_lock()
        .map_err(|_| invalid("Use vpn dashboard to access the running manager"))?;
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
    if !system {
        println!("{}", url(dir)?)
    }
    let selected = read_selection(dir)?;
    let mut state = Manager {
        root: dir.into(),
        selected: selected.clone(),
        running: None,
        failure: None,
        system,
    };
    let tasks = tokio::task::LocalSet::new();
    tasks.run_until(async move{
        if let Some(c)=selected.filter(|c|c.auto){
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
                    let _=timeout(Duration::from_secs(8),hyper::server::conn::http1::Builder::new()
                        .keep_alive(false).serve_connection(TokioIo::new(socket),serve)).await;
                });
            }
        }}
        shared.lock().await.stop().await;
        Ok(String::new())
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn proxy() -> Value {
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
            })
            .await
    }
    #[tokio::test]
    async fn loopback_management_requires_capability() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vpn");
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
            for (method, path, origin, auth, code) in [
                ("GET", "/", "", false, 200),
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
}

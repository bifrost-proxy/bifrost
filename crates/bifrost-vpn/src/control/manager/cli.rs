use super::*;

pub(crate) async fn cli(cmd: Command, dir: &Path) -> io::Result<String> {
    profile::prepare(dir)?;
    let (path, data) = match cmd {
        Command::List => return Ok(serde_json::to_string_pretty(&profiles(dir)?)?),
        Command::State => ("/state".into(), Vec::new()),
        Command::Remove { profile: name } => {
            profile::path(dir, &name)?;
            (format!("/remove/{name}"), Vec::new())
        }
        Command::Save(s) => {
            let config = Selection {
                mode: match s.mode {
                    Some(mode) => mode,
                    None => default_mode(dir, &s.profile)?.into(),
                },
                profile: s.profile,
                auto: s.auto,
                direct: s.direct.iter().map(ToString::to_string).collect(),
                outbound_only: s.outbound_only,
                listen_tcp: s.listen_tcp,
                listen_udp: s.listen_udp,
            };
            config.command(dir)?;
            ("/save".into(), serde_json::to_vec(&config)?)
        }
        Command::Start { profile } => ("/start".into(), serde_json::to_vec(&profile)?),
        Command::Switch { profile } => ("/switch".into(), serde_json::to_vec(&profile)?),
        Command::Disconnect => ("/disconnect".into(), Vec::new()),
        Command::Reconnect => ("/reconnect".into(), Vec::new()),
        _ => return Err(invalid("Unknown management command")),
    };
    dispatch(dir, path, data, false).await
}

pub(super) async fn dispatch(
    dir: &Path,
    path: String,
    data: Vec<u8>,
    embedded: bool,
) -> io::Result<String> {
    // Offline writes must never race a running manager's in-memory selection.
    let lock = manager_lock(dir)?;
    // A competing offline CLI or a manager still publishing its endpoint can
    // hold the lock without an address. Wait briefly instead of reading a missing file.
    let endpoint = dir.join("manager.json");
    let mut retries = 20;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::Error(e)) => return Err(e),
            Err(fs::TryLockError::WouldBlock) if endpoint.try_exists()? => {
                let local: Local = serde_json::from_slice(&profile::bytes(&endpoint)?)?;
                return send(&local, &path, data).await;
            }
            Err(_) if retries == 0 => return Err(invalid("VPN manager busy, retry shortly")),
            Err(_) => {
                retries -= 1;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    let system = dir == startup::root().join("vpn");
    if !system && foreground_active(dir)? {
        return Ok(foreground_action(dir, &path, false).await?.to_string());
    }
    if embedded && matches!(path.as_str(), "/connect" | "/switch") {
        let local = toolbox::launch(dir.to_owned(), lock).await?;
        return send(&local, &path, data).await;
    }
    if !matches!(path.as_str(), "/save" | "/state" | "/metrics" | "/setup")
        && !path.starts_with("/remove/")
    {
        return Err(invalid(
            "Start vpn manage or install the system service first",
        ));
    }
    let _session = control::lock(dir)?;
    let mut offline = Manager {
        journal: Default::default(),
        root: dir.to_owned(),
        selected: read_selection(dir)?,
        running: None,
        failure: None,
        system,
    };
    let mut result = offline.apply(&path, &data).await?;
    if matches!(path.as_str(), "/state" | "/metrics") {
        result["manager_online"] = json!(false);
    }
    Ok(result.to_string())
}

pub(super) async fn send(local: &Local, path: &str, body: Vec<u8>) -> io::Result<String> {
    let seconds = if path == "/setup" { 120 } else { 6 };
    timeout(Duration::from_secs(seconds), send_inner(local, path, body)).await?
}

async fn send_inner(local: &Local, path: &str, body: Vec<u8>) -> io::Result<String> {
    let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local.port)).await?;
    let (mut client, conn) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(conn);
    let req = Request::post(path)
        .header(HOST, local.host())
        .header(AUTHORIZATION, local.auth())
        .body(Full::new(Bytes::from(body)))
        .map_err(io::Error::other)?;
    let res = client.send_request(req).await.map_err(io::Error::other)?;
    if !res.status().is_success() {
        return Err(invalid(
            "Manager refused the operation. Check the profile, settings and current connection.",
        ));
    }
    let bytes = http_body_util::Limited::new(res.into_body(), 1024 * 1024)
        .collect()
        .await
        .map_err(io::Error::other)?
        .to_bytes();
    let value: Value = serde_json::from_slice(&bytes)?;
    Ok(value.to_string())
}

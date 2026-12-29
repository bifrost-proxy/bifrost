use super::tests::proxy;
use super::*;

fn parse(args: &str) -> Command {
    #[derive(clap::Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: Command,
    }
    use clap::Parser;
    TestCli::try_parse_from(std::iter::once("vpn").chain(args.split_whitespace()))
        .unwrap()
        .command
}

#[tokio::test]
async fn offline_management_keeps_profiles_private() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("vpn");
    assert_eq!(cli(Command::List, dir).await.unwrap(), "[]");
    let other = manager_lock(dir).unwrap();
    other.try_lock().unwrap();
    assert!(cli(Command::State, dir)
        .await
        .unwrap_err()
        .to_string()
        .contains("busy"));
    let release = async {
        tokio::time::sleep(Duration::from_millis(40)).await;
        drop(other);
    };
    let (result, ()) = tokio::join!(cli(Command::State, dir), release);
    assert!(result.is_ok());
    let file = tmp.path().join("config.json");
    fs::write(&file, proxy().to_string()).unwrap();
    let import = Command::Import {
        file: file.clone(),
        name: Some("sg".into()),
        connect: true,
    };
    let err = execute(import, dir).await.unwrap_err();
    assert!(err.to_string().contains("Imported sg"));
    let list = execute(Command::List, dir).await.unwrap();
    assert!(list.contains("sg") && !list.contains("secret-for-test"));
    execute(
        parse("save sg --mode smart --direct 192.0.2.0/24 --auto --listen-tcp 7455"),
        dir,
    )
    .await
    .unwrap();
    let state: Value = serde_json::from_str(&execute(Command::State, dir).await.unwrap()).unwrap();
    assert_eq!(state["selection"]["mode"], "smart");
    assert_eq!(state["selection"]["auto"], true);
    assert_eq!(state["profiles"][0]["settings"], state["selection"]);
    assert_eq!(state["manager_online"], false);
    for bad in [
        "start sg",
        "switch sg",
        "save sg --mode private",
        "save sg --direct 192.0.2.0/24",
        "remove ../sg",
    ] {
        assert!(execute(parse(bad), dir).await.is_err());
    }
    assert!(read_selection(dir).unwrap().unwrap().auto);
    execute(parse("save sg"), dir).await.unwrap();
    assert_eq!(read_selection(dir).unwrap().unwrap().mode, "profile");
    let guard = control::lock(dir).unwrap();
    assert!(execute(parse("remove sg"), dir).await.is_err());
    drop(guard);
    execute(parse("remove sg"), dir).await.unwrap();
    assert!(read_selection(dir).unwrap().is_none());
    assert!(file.exists());
    assert!(run_scoped(Command::Manage, tmp.path().to_owned(), true).is_err());
}

#[tokio::test]
async fn online_manager_accepts_cli_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("vpn");
    assert!(client_flows(tmp.path()).await.unwrap().is_empty());
    let check = async {
        while !dir.join("manager.json").is_file() {
            tokio::task::yield_now().await
        }
        assert!(client_flows(tmp.path()).await.unwrap().is_empty());
        let _locked = control::lock(dir).unwrap();
        let file = tmp.path().join("config.json");
        fs::write(&file, proxy().to_string()).unwrap();
        for name in ["a", "b"] {
            execute(
                Command::Import {
                    file: file.clone(),
                    name: Some(name.into()),
                    connect: false,
                },
                dir,
            )
            .await
            .unwrap();
        }
        let call = |args: &'static str| execute(parse(args), dir);
        assert!(call("start").await.is_err());
        call("save a --mode global --auto").await.unwrap();
        call("start").await.unwrap();
        let state: Value = serde_json::from_str(&call("state").await.unwrap()).unwrap();
        assert_eq!(state["manager_online"], true);
        assert_eq!(state["selection"]["mode"], "global");
        assert!(call("switch missing").await.is_err());
        assert_eq!(read_selection(dir).unwrap().unwrap().profile, "a");
        call("switch b").await.unwrap();
        assert_eq!(read_selection(dir).unwrap().unwrap().profile, "b");
        call("switch a").await.unwrap();
        let remembered = read_selection(dir).unwrap().unwrap();
        assert_eq!(remembered.mode, "global");
        assert!(remembered.auto);
        call("reconnect").await.unwrap();
        call("disconnect").await.unwrap();
        call("remove a").await.unwrap();
        call("remove b").await.unwrap();
        assert!(saved_options(dir, "a").unwrap().is_none());
        assert!(saved_options(dir, "b").unwrap().is_none());
    };
    tokio::select! {r=run(dir,false)=>panic!("{r:?}"),r=timeout(Duration::from_secs(8),check)=>r.unwrap()}
}

#[tokio::test]
async fn rejects_mismatched_settings_and_oversized_uploads() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("vpn");
    profile::prepare(&dir).unwrap();
    let local = Local {
        port: 1234,
        token: uuid::Uuid::new_v4().to_string(),
    };
    let manager = Rc::new(tokio::sync::Mutex::new(Manager {
        journal: Default::default(),
        root: dir.clone(),
        selected: None,
        running: None,
        failure: None,
        system: true,
    }));
    for (path, bytes, code) in [
        ("/setup", vec![], 400),
        ("/import/bad", b"{}".to_vec(), 400),
        ("/import/big", vec![0; 1024 * 1024 + 1], 413),
        ("/save", vec![0; 16385], 413),
    ] {
        let request = Request::post(path)
            .header(HOST, local.host())
            .header(AUTHORIZATION, local.auth())
            .body(Full::new(Bytes::from(bytes)))
            .unwrap();
        assert_eq!(
            handle(local.clone(), manager.clone(), request)
                .await
                .unwrap()
                .status(),
            code
        );
    }
    let mut manager = manager.lock().await;
    assert!(profiles(&dir).unwrap().is_empty());
    let file = proxy().to_string();
    manager.action("/import/b", file.as_bytes()).await.unwrap();
    let other = Selection {
        profile: "a".into(),
        mode: "profile".into(),
        ..Default::default()
    };
    write_settings(&dir, options_path(&dir, "b").unwrap(), &other).unwrap();
    assert!(manager.action("/switch", br#""b""#).await.is_err());
    assert!(read_selection(&dir).unwrap().is_none());
    manager.action("/remove/b", b"").await.unwrap();
    assert!(
        matches!(cli(Command::Manage, &dir).await, Err(e) if e.kind()==io::ErrorKind::InvalidInput)
    );
}

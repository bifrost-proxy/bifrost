use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    State,
    Metrics,
    Import {
        name: String,
        content: String,
    },
    Save {
        settings: Selection,
    },
    Connect {
        settings: Selection,
    },
    Switch {
        name: String,
    },
    Remove {
        name: String,
    },
    Disconnect,
    Reconnect,
    Setup {
        #[serde(default)]
        settings: Option<Selection>,
        #[serde(default)]
        connect: bool,
    },
    Personal,
    RefreshRules,
    TestGroups,
    SelectMember {
        group: usize,
        member: usize,
    },
    SetRule {
        index: usize,
        enabled: bool,
    },
    SetNode {
        index: usize,
        enabled: bool,
    },
}

/// A local WebUI can manage the invoking user's profiles, but cannot supply
/// filesystem paths, manager addresses, credentials, or privileged commands.
pub async fn toolbox(root: PathBuf, input: Value) -> io::Result<Value> {
    manage(
        &root.join("vpn"),
        &startup::access::endpoint(&startup::root()),
        input,
        startup::pair,
    )
    .await
}

async fn system(endpoint: &Path) -> io::Result<(Local, Value)> {
    let local: Local = serde_json::from_slice(&profile::bytes(endpoint)?)?;
    uuid::Uuid::parse_str(&local.token).map_err(|_| invalid("Invalid service"))?;
    let state: Value = serde_json::from_str(&cli::send(&local, "/state", vec![]).await?)?;
    if state["system"] != true || state["manager_online"] != true {
        return Err(invalid("System service unavailable"));
    }
    Ok((local, state))
}

async fn personal(dir: &Path) -> io::Result<Value> {
    Ok(serde_json::from_str(
        &cli::dispatch(dir, "/state".into(), vec![], true).await?,
    )?)
}

// A concurrent process launch can briefly retain a duplicate of the open
// descriptor. Release the lock explicitly on every exit, including cancellation.
struct WriteGuard(fs::File);

impl WriteGuard {
    fn acquire(file: fs::File) -> io::Result<Self> {
        file.try_lock()
            .map_err(|_| invalid("VPN operation in progress"))?;
        Ok(Self(file))
    }
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

async fn manage<F: std::future::Future<Output = io::Result<()>>>(
    dir: &Path,
    endpoint: &Path,
    mut input: Value,
    pair: impl FnOnce() -> F,
) -> io::Result<Value> {
    let scope = input
        .as_object_mut()
        .and_then(|v| v.remove("system"))
        .map(serde_json::from_value::<bool>)
        .transpose()?;
    let action: Action = serde_json::from_value(input)?;
    profile::prepare(dir)?;
    let preference = dir.join("use-service");
    let enabled = preference.try_exists()?;
    if matches!(action, Action::State) {
        if !enabled {
            return personal(dir).await;
        }
        return Ok(system(endpoint)
            .await
            .map(|(_, state)| state)
            .unwrap_or_else(
                |_| json!({"system":true,"offline":true,"profiles":[],"running":false}),
            ));
    }
    if matches!(action, Action::Metrics) {
        if !enabled {
            return Ok(serde_json::from_str(
                &cli::dispatch(dir, "/metrics".into(), vec![], true).await?,
            )?);
        }
        return match system(endpoint).await {
            Ok((local, _)) => Ok(serde_json::from_str(
                &cli::send(&local, "/metrics", vec![]).await?,
            )?),
            Err(_) => Ok(json!({"system":true,"offline":true,"running":false,"diagnostics":null})),
        };
    }

    // Serialize scope changes and writes across tabs. Never reinterpret a
    // stale system operation as an edit to a same-named personal profile.
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("toolbox.lock"))?;
    let _guard = WriteGuard::acquire(lock)?;
    if scope.unwrap_or(false) != preference.try_exists()? {
        return Err(invalid("Refresh VPN scope"));
    }

    if let Action::Setup { settings, connect } = action {
        if (connect && settings.is_none())
            || (enabled && settings.is_some())
            || personal(dir).await?["running"] != false
        {
            return Err(invalid("Disconnect before switching"));
        }
        if let Some(ref config) = settings {
            config.command(dir)?;
        }
        let (local, state) = match system(endpoint).await {
            Ok(service) => service,
            Err(_) => {
                pair().await?;
                system(endpoint).await?
            }
        };
        if let Some(config) = settings {
            if state["running"] != false {
                return Err(invalid("Disconnect service before copying"));
            }
            let name = &config.profile;
            ensure_new(&state, name)?;
            let bytes = profile::bytes(&profile::path(dir, name)?)?;
            cli::send(&local, &format!("/import/{name}"), bytes).await?;
            // After import, stay on the service even if saving or starting fails.
            fs::write(&preference, [])?;
            cli::send(
                &local,
                if connect { "/connect" } else { "/save" },
                serde_json::to_vec(&config)?,
            )
            .await?;
        } else {
            fs::write(&preference, [])?;
        }
        return Ok(json!({"ok":true}));
    }
    if matches!(action, Action::Personal) {
        if system(endpoint)
            .await
            .is_ok_and(|(_, s)| s["running"] != false)
        {
            return Err(invalid("Disconnect first"));
        }
        fs::remove_file(&preference)?;
        return Ok(json!({"ok":true}));
    }
    let service = if enabled {
        Some(system(endpoint).await?)
    } else {
        None
    };
    let rules = match action {
        Action::RefreshRules => Some(("/rules/refresh".into(), crate::RulesAction::Refresh)),
        Action::TestGroups => Some(("/rules/test".into(), crate::RulesAction::Test)),
        Action::SetRule { index, enabled } => Some((
            format!("/rules/rule/{index}/{enabled}"),
            crate::RulesAction::Rule { index, enabled },
        )),
        Action::SetNode { index, enabled } => Some((
            format!("/rules/node/{index}/{enabled}"),
            crate::RulesAction::Node { index, enabled },
        )),
        Action::SelectMember { group, member } => Some((
            format!("/rules/select/{group}/{member}"),
            crate::RulesAction::Select { group, member },
        )),
        _ => None,
    };
    if let Some((rules_path, rules_action)) = rules {
        let raw = if let Some((local, _)) = service {
            cli::send(&local, &rules_path, vec![]).await?
        } else {
            crate::control::request(
                dir,
                Command::Rules {
                    action: rules_action,
                },
            )
            .await?
        };
        return Ok(serde_json::from_str(&raw)?);
    }
    let (path, data) = match action {
        Action::Import { name, content } => {
            let dest = profile::path(dir, &name)?;
            let bytes = STANDARD
                .decode(content)
                .map_err(|_| invalid("Invalid upload"))?;
            profile::parse(&bytes)?;
            if let Some((_, state)) = &service {
                ensure_new(state, &name)?;
                (format!("/import/{name}"), bytes)
            } else {
                profile::persist(dir, &dest, &bytes)?;
                return Ok(json!({"ok":true}));
            }
        }
        Action::Save { ref settings } | Action::Connect { ref settings } => {
            if service.is_none() {
                settings.command(dir)?;
            }
            let path = if matches!(action, Action::Save { .. }) {
                "/save"
            } else {
                "/connect"
            };
            (path.into(), serde_json::to_vec(settings)?)
        }
        Action::Switch { name } => {
            if service.is_none() {
                profile::load(dir, &name)?;
            }
            ("/switch".into(), serde_json::to_vec(&name)?)
        }
        Action::Remove { name } => {
            profile::path(dir, &name)?;
            (format!("/remove/{name}"), vec![])
        }
        Action::Disconnect => ("/disconnect".into(), vec![]),
        Action::Reconnect => ("/reconnect".into(), vec![]),
        _ => unreachable!(),
    };
    if let Some((local, _)) = service {
        cli::send(&local, &path, data).await?;
    } else {
        cli::dispatch(dir, path, data, true).await?;
    }
    Ok(json!({"ok":true}))
}

fn ensure_new(state: &Value, name: &str) -> io::Result<()> {
    if state["profiles"].as_array().is_some_and(|profiles| {
        profiles.iter().any(|p| {
            p["name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        })
    }) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    Ok(())
}

// The native adapter uses a LocalSet. Hand the exclusive manager lock to
// its thread before publishing the endpoint, so CLI and UI share one owner.
pub(super) async fn launch(dir: PathBuf, lock: fs::File) -> io::Result<Local> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("vpn-manager".into())
        .spawn(move || {
            let _ = rt.block_on(serve_locked(
                &dir,
                false,
                lock,
                Some(tx),
                Default::default(),
            ));
        })?;
    timeout(Duration::from_secs(5), rx)
        .await?
        .map_err(|_| invalid("VPN manager unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn toolbox_shares_cli_profiles_without_access_to_arbitrary_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vpn");
        let call = |input| toolbox(tmp.path().to_owned(), input);
        let state = json!({"action":"state"});
        assert_eq!(call(state.clone()).await.unwrap()["profiles"], json!([]));
        let metrics = call(json!({"action":"metrics"})).await.unwrap();
        assert_eq!(metrics["running"], false);
        assert!(metrics["diagnostics"].is_null());
        for bad in [
            json!({"action":"service"}),
            json!({"action":"import","file":"x"}),
            json!({"action":"import","name":"x","content":"!"}),
            json!({"action":"remove","name":"../x"}),
            json!({"action":"switch","name":"missing"}),
        ] {
            assert!(call(bad).await.is_err());
        }
        let file = json!({"action":"import","name":"sg","content":STANDARD.encode(super::super::tests::proxy().to_string())});
        call(file.clone()).await.unwrap();
        assert_eq!(
            call(file).await.unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let settings = json!({"profile":"sg","mode":"smart","direct":["192.0.2.0/24"]});
        call(json!({"action":"save","settings":settings}))
            .await
            .unwrap();
        let cli = control::manager::cli(Command::State, &dir).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&cli).unwrap()["selection"]["mode"],
            "smart"
        );
        assert!(!cli.contains("secret-for-test"));
        assert!(!dir.join("manager.json").exists());
        // Hold the adapter lock so even a privileged test cannot change networking.
        let _guard = control::lock(&dir).unwrap();
        call(json!({"action":"connect","settings":settings}))
            .await
            .unwrap();
        assert!(call(state).await.unwrap()["manager_online"] == true);
        for action in ["switch", "reconnect", "disconnect", "remove"] {
            let mut req = json!({"action":action});
            if matches!(action, "switch" | "remove") {
                req["name"] = json!("sg");
            }
            call(req).await.unwrap();
        }
        assert!(profiles(&dir).unwrap().is_empty());
    }
}

#[cfg(test)]
mod service_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn writes_unlock_even_when_a_descriptor_is_retained() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toolbox.lock");
        let file = fs::File::create(&path).unwrap();
        let _duplicate = file.try_clone().unwrap();
        let guard = WriteGuard::acquire(file).unwrap();
        let next = || WriteGuard::acquire(fs::File::options().write(true).open(&path).unwrap());
        assert!(next().is_err());
        drop(guard);
        assert!(next().is_ok());
    }

    #[tokio::test]
    async fn active_service_blocks_copy_and_switch_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("personal");
        let endpoint = tmp.path().join("grant");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let local = Local {
            port: listener.local_addr().unwrap().port(),
            token: uuid::Uuid::new_v4().to_string(),
        };
        fs::write(&endpoint, serde_json::to_vec(&local).unwrap()).unwrap();
        let serve = async {
            for _ in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let service =
                    hyper::service::service_fn(|_: Request<hyper::body::Incoming>| async {
                        Ok::<_, Infallible>(response(
                            200,
                            "application/json",
                            r#"{"system":true,"manager_online":true,"running":true}"#,
                        ))
                    });
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(socket), service)
                    .await
                    .unwrap();
            }
        };
        let check = async {
            let call = |v| manage(&dir, &endpoint, v, || async { panic!("already paired") });
            call(json!({"action":"import","name":"one","content":STANDARD.encode(super::super::tests::proxy().to_string())})).await.unwrap();
            let setup = json!({"action":"setup","settings":{"profile":"one","mode":"global"}});
            assert_eq!(
                call(setup).await.unwrap_err().to_string(),
                "Disconnect service before copying"
            );
            let preference = dir.join("use-service");
            assert!(!preference.exists());
            fs::write(&preference, []).unwrap();
            assert_eq!(
                call(json!({"action":"personal","system":true}))
                    .await
                    .unwrap_err()
                    .to_string(),
                "Disconnect first"
            );
            assert!(preference.exists());
        };
        timeout(Duration::from_secs(10), async {
            tokio::join!(serve, check);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn one_authorization_routes_all_operations_and_preserves_stores() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = tmp.path().join("machine/vpn");
        let dir = tmp.path().join("personal");
        let endpoint = tmp.path().join("grant");
        let prompts = Cell::new(0);
        let check = async {
            while !machine.join("manager.json").is_file() {
                tokio::task::yield_now().await;
            }
            let _guard = control::lock(&machine).unwrap();
            let request = |v| {
                manage(&dir, &endpoint, v, || async {
                    prompts.set(prompts.get() + 1);
                    fs::copy(machine.join("manager.json"), &endpoint)?;
                    Ok(())
                })
            };
            let state = || request(json!({"action":"state"}));
            let bytes = super::super::tests::proxy().to_string();
            let import = |name: &str, system: bool| {
                request(
                    json!({"action":"import","name":name,"content":STANDARD.encode(&bytes),"system":system}),
                )
            };
            let settings = json!({"profile":"one","mode":"smart","direct":["192.0.2.0/24"],"auto":true,"listen_tcp":[1234]});
            let setup = json!({"action":"setup","settings":settings,"connect":true});
            assert_eq!(state().await.unwrap()["system"], false);
            assert!(request(setup.clone()).await.is_err());
            assert!(request(json!({"action":"setup","connect":true}))
                .await
                .is_err());
            let fake = tmp.path().join("unprivileged");
            tokio::select! {
                r = run(&fake,false) => panic!("{r:?}"),
                _ = async {
                    while !fake.join("manager.json").is_file() {tokio::task::yield_now().await;}
                    assert!(system(&fake.join("manager.json")).await.is_err());
                } => {}
            }
            assert_eq!(prompts.get(), 0);
            import("one", false).await.unwrap();
            import("two", false).await.unwrap();
            assert!(manage(&dir, &endpoint, setup.clone(), || async {
                Err(invalid("Cancelled"))
            })
            .await
            .is_err());
            assert_eq!(state().await.unwrap()["system"], false);
            request(setup.clone()).await.unwrap();
            let snapshot = state().await.unwrap();
            assert_eq!(snapshot["system"], true);
            assert_eq!(snapshot["profiles"].as_array().unwrap().len(), 1);
            assert_eq!(snapshot["selection"]["auto"], true);
            assert_eq!(snapshot["selection"]["direct"], settings["direct"]);
            assert_eq!(snapshot["selection"]["listen_tcp"], settings["listen_tcp"]);
            assert!(!snapshot.to_string().contains("secret-for-test"));
            assert_eq!(
                fs::read_to_string(profile::path(&machine, "one").unwrap()).unwrap(),
                bytes
            );
            assert!(import("stale", false).await.is_err());
            request(json!({"action":"disconnect","system":true}))
                .await
                .unwrap();
            request(json!({"action":"setup","system":true}))
                .await
                .unwrap();
            assert_eq!(
                import("ONE", true).await.unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            import("three", true).await.unwrap();
            for action in ["save", "connect"] {
                request(json!({"action":action,"system":true,"settings":settings}))
                    .await
                    .unwrap();
            }
            request(json!({"action":"switch","system":true,"name":"three"}))
                .await
                .unwrap();
            for action in ["reconnect", "disconnect"] {
                request(json!({"action":action,"system":true}))
                    .await
                    .unwrap();
            }
            request(json!({"action":"remove","system":true,"name":"three"}))
                .await
                .unwrap();
            request(json!({"action":"personal","system":true}))
                .await
                .unwrap();
            assert_eq!(
                state().await.unwrap()["profiles"].as_array().unwrap().len(),
                2
            );
            assert_eq!(
                request(setup).await.unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            request(json!({"action":"setup"})).await.unwrap();
            assert_eq!(prompts.get(), 1);
            let sys_metrics = request(json!({"action":"metrics","system":true}))
                .await
                .unwrap();
            assert_eq!(sys_metrics["system"], true);
            fs::remove_file(&endpoint).unwrap();
            assert_eq!(state().await.unwrap()["offline"], true);
            assert_eq!(
                request(json!({"action":"metrics","system":true}))
                    .await
                    .unwrap()["offline"],
                true
            );
            assert!(
                request(json!({"action":"remove","system":true,"name":"one"}))
                    .await
                    .is_err()
            );
            assert_eq!(prompts.get(), 1);
            assert_eq!(profiles(&dir).unwrap().len(), 2);
        };
        tokio::select! {r=run(&machine,true)=>panic!("{r:?}"),r=timeout(Duration::from_secs(10),check)=>r.unwrap()}
    }

    #[tokio::test]
    async fn system_service_forwards_live_rule_actions_and_rejects_bad_paths() {
        assert!(parse_rules_path("/rules/unknown").is_err());
        assert!(parse_rules_path("/rules/rule/x/true").is_err());
        assert!(parse_rules_path("/rules/node/0/maybe").is_err());
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("personal");
        let endpoint = tmp.path().join("grant");
        profile::prepare(&dir).unwrap();
        fs::write(dir.join("use-service"), []).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let local = Local {
            port: listener.local_addr().unwrap().port(),
            token: uuid::Uuid::new_v4().to_string(),
        };
        fs::write(&endpoint, serde_json::to_vec(&local).unwrap()).unwrap();
        let expected = [
            "/rules/refresh",
            "/rules/test",
            "/rules/rule/0/false",
            "/rules/node/1/true",
            "/rules/select/2/1",
        ];
        let serve = async {
            for target in expected {
                for _ in 0..2 {
                    let (socket, _) = listener.accept().await.unwrap();
                    let service = hyper::service::service_fn(
                        move |r: Request<hyper::body::Incoming>| async move {
                            let path = r.uri().path();
                            let body = if path == "/state" {
                                json!({"system":true,"manager_online":true,"running":true,"profiles":[]})
                            } else {
                                assert_eq!(path, target);
                                assert!(parse_rules_path(path).is_ok());
                                json!({"forwarded":path})
                            };
                            Ok::<_, Infallible>(response(200, "application/json", body.to_string()))
                        },
                    );
                    hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(socket), service)
                        .await
                        .unwrap();
                }
            }
        };
        let check = async {
            let call = |v| manage(&dir, &endpoint, v, || async { Ok(()) });
            for (payload, target) in [
                (json!({"action":"refresh_rules","system":true}), expected[0]),
                (json!({"action":"test_groups","system":true}), expected[1]),
                (
                    json!({"action":"set_rule","index":0,"enabled":false,"system":true}),
                    expected[2],
                ),
                (
                    json!({"action":"set_node","index":1,"enabled":true,"system":true}),
                    expected[3],
                ),
                (
                    json!({"action":"select_member","group":2,"member":1,"system":true}),
                    expected[4],
                ),
            ] {
                let res = call(payload).await.unwrap();
                assert_eq!(res["forwarded"], target);
            }
        };
        timeout(Duration::from_secs(10), async {
            tokio::join!(serve, check);
        })
        .await
        .unwrap();
    }
}

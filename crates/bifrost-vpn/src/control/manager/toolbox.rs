use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    State,
    Import { name: String, content: String },
    Save { settings: Selection },
    Connect { settings: Selection },
    Switch { name: String },
    Remove { name: String },
    Disconnect,
    Reconnect,
    Setup,
    RefreshRules,
    TestGroups,
    SelectMember { group: usize, member: usize },
    SetRule { index: usize, enabled: bool },
    SetNode { index: usize, enabled: bool },
}

/// A local WebUI can manage the invoking user's profiles, but cannot supply
/// filesystem paths, manager addresses, credentials, or privileged commands.
pub async fn toolbox(root: PathBuf, input: Value) -> io::Result<Value> {
    let dir = root.join("vpn");
    let action: Action = serde_json::from_value(input)?;
    profile::prepare(&dir)?;
    let rules = match action {
        Action::RefreshRules => Some(crate::RulesAction::Refresh),
        Action::TestGroups => Some(crate::RulesAction::Test),
        Action::SetRule { index, enabled } => Some(crate::RulesAction::Rule { index, enabled }),
        Action::SetNode { index, enabled } => Some(crate::RulesAction::Node { index, enabled }),
        Action::SelectMember { group, member } => {
            Some(crate::RulesAction::Select { group, member })
        }
        _ => None,
    };
    if let Some(action) = rules {
        let raw = crate::control::request(&dir, Command::Rules { action }).await?;
        return Ok(serde_json::from_str(&raw)?);
    }
    let (path, data) = match action {
        Action::State => ("/state".into(), vec![]),
        Action::Import { name, content } => {
            let dest = profile::path(&dir, &name)?;
            let bytes = STANDARD
                .decode(content)
                .map_err(|_| invalid("Invalid upload"))?;
            profile::parse(&bytes)?;
            profile::persist(&dir, &dest, &bytes)?;
            return Ok(json!({"ok":true}));
        }
        Action::Save { ref settings } | Action::Connect { ref settings } => {
            settings.command(&dir)?;
            let path = if matches!(action, Action::Save { .. }) {
                "/save"
            } else {
                "/connect"
            };
            (path.into(), serde_json::to_vec(settings)?)
        }
        Action::Switch { name } => {
            profile::load(&dir, &name)?;
            ("/switch".into(), serde_json::to_vec(&name)?)
        }
        Action::Remove { name } => {
            profile::path(&dir, &name)?;
            (format!("/remove/{name}"), vec![])
        }
        Action::Disconnect => ("/disconnect".into(), vec![]),
        Action::Reconnect => ("/reconnect".into(), vec![]),
        Action::Setup => ("/setup".into(), vec![]),
        _ => unreachable!(),
    };
    let response = cli::dispatch(&dir, path, data, true).await?;
    Ok(serde_json::from_str(&response)?)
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
            let _ = rt.block_on(serve_locked(&dir, false, lock, Some(tx)));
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

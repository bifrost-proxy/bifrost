use super::port::PortApiClient;
use crate::cli::{PolicyCommands, PrivateNetworkCommands};
use bifrost_core::{BifrostError, Result};
use serde_json::{json, Value};
use std::path::Path;
const API: &str = "/_bifrost/api/policy";
const PRIVATE_API: &str = "/_bifrost/api/policy/private-network";
fn read(path: &Path) -> Result<Value> {
    serde_json::from_slice(&std::fs::read(path)?).map_err(|e| BifrostError::Config(e.to_string()))
}
fn update(mut doc: Value, kind: &str, entry: Value) -> Result<Value> {
    let keys: &[&str] = match kind {
        "bindings" | "assignments" => &["protocol", "user"],
        "routes" => &["set"],
        _ => &["id"],
    };
    if keys.iter().any(|key| entry[*key].as_str().is_none()) {
        return Err(BifrostError::Config("Missing entity identity".into()));
    }
    let list = doc[kind]
        .as_array_mut()
        .ok_or_else(|| BifrostError::Config("Invalid policy collection".into()))?;
    if let Some(v) = list
        .iter_mut()
        .find(|v| keys.iter().all(|k| v[*k] == entry[*k]))
    {
        *v = entry
    } else {
        list.push(entry)
    }
    Ok(doc)
}
fn private_network_body(revision: u64, policy: &Value, enabled: Option<bool>) -> Result<Value> {
    let enabled = enabled
        .or_else(|| policy["enabled"].as_bool())
        .ok_or_else(|| {
            BifrostError::Config("Private network policy needs an enabled boolean".into())
        })?;
    let rules = policy
        .get("rules")
        .filter(|value| value.is_array())
        .ok_or_else(|| BifrostError::Config("Private network policy needs a rules array".into()))?;
    let groups = policy
        .get("groups")
        .filter(|value| value.is_array())
        .ok_or_else(|| {
            BifrostError::Config("Private network policy needs a groups array".into())
        })?;
    Ok(json!({"revision": revision, "enabled": enabled, "rules": rules, "groups": groups}))
}

fn private_network_run(client: &PortApiClient, action: PrivateNetworkCommands) -> Result<Value> {
    match action {
        PrivateNetworkCommands::Show => client.get_json(PRIVATE_API),
        PrivateNetworkCommands::Apply { file, revision } => client.post_json(
            PRIVATE_API,
            &private_network_body(revision, &read(&file)?, None)?,
        ),
        PrivateNetworkCommands::Enable { revision }
        | PrivateNetworkCommands::Disable { revision } => {
            let enabled = matches!(action, PrivateNetworkCommands::Enable { .. });
            let current: Value = client.get_json(PRIVATE_API)?;
            if current["revision"].as_u64() != Some(revision) {
                return Err(BifrostError::Config(
                    "Private network policy changed; read the latest revision before updating"
                        .into(),
                ));
            }
            client.post_json(
                PRIVATE_API,
                &private_network_body(revision, &current, Some(enabled))?,
            )
        }
    }
}

pub fn run(action: PolicyCommands, port: u16) -> Result<()> {
    let client = PortApiClient::new(port);
    let current = || client.get_json::<Value>(API);
    let send = |body: Value| client.post_json::<_, Value>(API, &body);
    let response = match action {
        PolicyCommands::PrivateNetwork { action } => private_network_run(&client, action)?,
        PolicyCommands::Stats => client.get_json("/_bifrost/api/policy/stats")?,
        PolicyCommands::Show => current()?,
        PolicyCommands::History => {
            let v = current()?;
            json!({"revision":v["revision"],"previous":v["history"].as_array().into_iter().flatten().map(|r|&r[0]).collect::<Vec<_>>()})
        }
        PolicyCommands::Validate { file } => {
            send(json!({"action":"validate","document":read(&file)?}))?
        }
        PolicyCommands::Diff { file } => {
            let v = current()?;
            let next = read(&file)?;
            json!({"revision":v["revision"],"before":v["document"],"after":next})
        }
        PolicyCommands::Publish { file, revision } => {
            send(json!({"action":"publish","revision":revision,"document":read(&file)?}))?
        }
        PolicyCommands::Rollback { to, revision } => {
            send(json!({"action":"rollback","revision":revision,"to":to}))?
        }
        PolicyCommands::Explain {
            protocol,
            user,
            host,
        } => send(json!({"action":"explain","protocol":protocol,"user":user,"host":host}))?,
        PolicyCommands::Put {
            kind,
            file,
            revision,
        } => {
            let v = current()?;
            let doc = update(v["document"].clone(), &kind, read(&file)?)?;
            send(json!({"action":"publish","revision":revision,"document":doc}))?
        }
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&response).expect("JSON value")
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_network_replacement_retains_rules_and_group_membership() {
        let current = json!({"revision": 7, "enabled": true, "rules": [{"from":"a","to":"b","tcp":[443],"udp":[]}], "groups":[{"id":"home","members":["a","b"],"mutual":false,"tcp":[],"udp":[]}], "ha_mode":false});
        let disabled = private_network_body(7, &current, Some(false)).unwrap();
        assert_eq!(disabled["revision"], 7);
        assert_eq!(disabled["enabled"], false);
        assert_eq!(disabled["rules"], current["rules"]);
        assert_eq!(disabled["groups"], current["groups"]);
        assert!(disabled.get("ha_mode").is_none());
        assert_eq!(
            private_network_body(7, &current, None).unwrap()["enabled"],
            true
        );
        assert!(private_network_body(7, &json!({}), None).is_err());
        assert!(private_network_body(7, &json!({"enabled":true}), None).is_err());
        assert!(private_network_body(7, &json!({"enabled":true,"rules":[]}), None).is_err());
    }

    #[test]
    fn named_updates_do_not_replace_other_protocols() {
        let doc = json!({"bindings":[{"protocol":"ss","user":"phone"}],"nodes":[],"routes":[{"set":"x","group":"a"}]});
        let d = update(doc, "bindings", json!({"protocol":"trojan","user":"phone"})).unwrap();
        assert_eq!(d["bindings"].as_array().unwrap().len(), 2);
        let d = update(d, "routes", json!({"set":"x","group":"b"})).unwrap();
        assert_eq!(d["routes"][0]["group"], "b");
        assert!(update(d.clone(), "nodes", json!({})).is_err());
        assert!(update(d, "nodes", json!({"id":"sg"})).is_ok());
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use PolicyCommands::*;
    #[test]
    fn admin_client_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.json");
        std::fs::write(&path, r#"{"id":"edge"}"#).unwrap();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for action in [
                "get", "get", "get", "validate", "publish", "rollback", "explain", "get", "publish",
            ] {
                let (mut stream, _) = socket.accept().unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut size = 0;
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.contains("/_bifrost/api/policy "));
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                        size = n.trim().parse().unwrap()
                    }
                }
                if action != "get" {
                    let mut buf = vec![0; size];
                    reader.read_exact(&mut buf).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&buf).unwrap()["action"],
                        action
                    );
                }
                let body = r#"{"revision":2,"history":[[1,{}]],"document":{"nodes":[]}}"#;
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            }
        });
        for command in [
            Show,
            History,
            Diff { file: path.clone() },
            Validate { file: path.clone() },
            Publish {
                file: path.clone(),
                revision: 2,
            },
            Rollback { revision: 2, to: 1 },
            Explain {
                protocol: "ss".into(),
                user: "demo".into(),
                host: "demo.test".into(),
            },
            Put {
                kind: "nodes".into(),
                file: path,
                revision: 2,
            },
        ] {
            run(command, port).unwrap();
        }
        server.join().unwrap();
    }
}

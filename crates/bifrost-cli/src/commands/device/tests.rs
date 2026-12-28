use super::*;
use clap::Parser;
use std::io::{BufRead, BufReader, Read};

#[derive(Parser)]
struct Invocation {
    #[command(subcommand)]
    action: DeviceCommand,
}

fn parse(args: &str) -> DeviceCommand {
    Invocation::parse_from(std::iter::once("device").chain(args.split_whitespace())).action
}

fn snapshot() -> Value {
    json!({"revision":7,"created_id":"a","listeners":[{"protocol":"tuic","host":"gateway.test"},{"protocol":"wireguard","host":"192.168.1.5"}],"rows":[
        {"managed":true,"id":"a","name":"phone","protocol":"tuic","target":"auto","pair":{"id":"aa","network":{"tcp":[22]}}},
        {"managed":true,"id":"aa","protocol":"wireguard","name":"phone","owner_id":"a"},
        {"managed":true,"id":"b","name":"studio","protocol":"wireguard"},
        {"managed":true,"id":"c","name":"lan","protocol":"wireguard","private_only":true},
        {"managed":false,"name":"startup"}
    ]})
}

#[test]
fn device_selector_and_options() {
    let mut data = snapshot();
    assert_eq!(devices(&data).unwrap().len(), 3);
    assert!(resolve(&data, "startup").is_err());
    assert_eq!(identity(&data, "phone").unwrap(), "aa");
    assert_eq!(identity(&data, "aa").unwrap(), "aa");
    data["rows"][2]["name"] = json!("phone");
    assert!(resolve(&data, "phone").is_err());
    assert_eq!(identity(&data, "b").unwrap(), "b");
    for (args, expected) in [
        ("add a", Ok(Value::Null)),
        (
            "add a --private --system-interface",
            Ok(json!({"system_interface":true})),
        ),
        (
            "add a --private --userspace",
            Ok(json!({"system_interface":false})),
        ),
        ("add a --via-proxy", Err(())),
        ("add a --private --listen-tcp x", Err(())),
        (
            "add a --private --via-proxy --ip 10.77.0.7 --listen-tcp 22,8080 --listen-udp none",
            Ok(json!({"via_proxy":true,"ip":"10.77.0.7","tcp":[22,8080],"udp":[]})),
        ),
    ] {
        let DeviceCommand::Add { network, .. } = parse(args) else {
            unreachable!()
        };
        assert_eq!(network.settings(&Value::Null).map_err(|_| ()), expected);
    }
}

#[test]
fn device_client_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let mut writes = Vec::new();
        let mut policy = json!({"revision":4,"enabled":true,"groups":[{"id":"test","mutual":true,"members":["aa","b"],"tcp":[443],"udp":[]}],
            "rules":[{"from":"b","to":"aa","tcp":[55]},{"from":"aa","to":"b","tcp":[22]}]});
        for stream in socket.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.is_empty() {
                break;
            }
            let acl = line.contains(POLICY);
            let mut size = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                    size = n.trim().parse().unwrap();
                }
            }
            let mut response = if acl { policy.clone() } else { snapshot() };
            if size != 0 {
                let mut buf = vec![0; size];
                reader.read_exact(&mut buf).unwrap();
                let body: Value = serde_json::from_slice(&buf).unwrap();
                if acl {
                    assert_eq!(body["revision"], 4);
                    assert_eq!(body["groups"], policy["groups"]);
                    policy = body.clone();
                    response = body.clone();
                } else {
                    assert_eq!(body["revision"], 7);
                    if body["action"] == "export" || body["action"] == "export_private_wireguard" {
                        response = json!({"bpf":"AwEA"})
                    }
                }
                writes.push(body);
            }
            let body = response.to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        }
        writes
    });
    let path = dir.path().join("phone.bpf");
    for args in [
        "list",
        "show phone",
        "add phone",
        "update phone --direct --listen-udp 53",
        "disable phone",
        "enable phone",
        "rotate phone",
        "allow phone studio --tcp 22,80 --udp 53",
        "revoke phone studio --tcp 80",
        "revoke phone studio --tcp 22 --udp 53",
        "acl list",
        "delete phone",
    ] {
        run(parse(args), port).unwrap();
    }
    for args in [
        "allow phone studio",
        "allow phone phone --tcp 80",
        "allow phone studio --udp 0",
        "revoke phone studio --tcp 443",
        "revoke phone studio",
    ] {
        assert!(run(parse(args), port).is_err());
    }
    let DeviceCommand::Add {
        name,
        protocol,
        target,
        network,
        ..
    } = parse("add phone --private")
    else {
        unreachable!()
    };
    run(
        DeviceCommand::Add {
            name,
            protocol,
            target,
            network,
            host: None,
            export: Some(path.clone()),
        },
        port,
    )
    .unwrap();
    let export = || DeviceCommand::Export {
        device: "a".into(),
        output: path.clone(),
        host: Some("custom.test".into()),
    };
    assert!(run(export(), port).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), [3, 1, 0]);
    // Missing parent directory is rejected before creating a device.
    let missing_dir_out = dir.path().join("missing-dir").join("phone.bpf");
    assert!(run(
        DeviceCommand::Add {
            name: "phone".into(),
            protocol: "hysteria2".into(),
            target: "auto".into(),
            network: NetworkArgs {
                private: false,
                system_interface: false,
                userspace: false,
                ip: None,
                via_proxy: false,
                direct: false,
                listen_tcp: None,
                listen_udp: None,
            },
            host: None,
            export: Some(missing_dir_out),
        },
        port,
    )
    .is_err());
    std::fs::remove_file(&path).unwrap();
    run(export(), port).unwrap();
    let private_out = dir.path().join("lan.bpf");
    run(
        DeviceCommand::Export {
            device: "lan".into(),
            output: private_out.clone(),
            host: None,
        },
        port,
    )
    .unwrap();
    assert_eq!(std::fs::read(&private_out).unwrap(), [3, 1, 0]);
    run(parse("services"), port).unwrap();
    run(parse("advertise phone http:tcp:22 dns:udp:53"), port).unwrap();
    run(parse("advertise phone --clear"), port).unwrap();
    assert!(run(parse("advertise phone invalid"), port).is_err());
    assert!(run(parse("advertise phone http:tcp:x"), port).is_err());
    drop(std::net::TcpStream::connect(("127.0.0.1", port)).unwrap());
    let writes = server.join().unwrap();
    assert_eq!(
        writes[1]["network"],
        json!({"tcp":[22],"udp":[53],"via_proxy":false})
    );
    assert_eq!(writes[2]["enabled"], false);
    assert_eq!(writes[3]["enabled"], true);
    assert_eq!(writes[4]["action"], "rotate");
    assert_eq!(writes[5]["rules"][1]["tcp"], json!([22, 80]));
    assert_eq!(writes[6]["rules"][1]["udp"], json!([53]));
    assert_eq!(writes[7]["rules"].as_array().unwrap().len(), 1);
    assert_eq!(writes[13]["action"], "set_services");
    assert_eq!(writes[13]["id"], "aa");
    assert_eq!(
        writes[13]["services"][1],
        json!({"service":"dns","port":53,"transport":"udp"})
    );
    assert_eq!(writes[14]["services"], json!([]));
    assert_eq!(writes[8]["action"], "delete");
    assert_eq!(writes[10]["host"], "gateway.test");
    assert_eq!(writes[11]["host"], "custom.test");
    assert_eq!(writes[12]["action"], "export_private_wireguard");
    assert_eq!(writes[12]["host"], "192.168.1.5");
}

#[test]
fn mutual_grants_add_and_remove_without_losing_directional_rules() {
    assert!(
        Invocation::try_parse_from(["device", "allow", "a", "b", "--full", "--udp", "42"]).is_err()
    );
    let mut rules = Vec::new();
    let mut apply = |args: &str, groups: &[PrivateGroup]| {
        let (g, allow) = match parse(args) {
            DeviceCommand::Allow(g) => (g, true),
            DeviceCommand::Revoke(g) => (g, false),
            _ => unreachable!(),
        };
        update_grants(&mut rules, groups, g.from.clone(), g.to.clone(), g, allow)?;
        Ok::<_, bifrost_core::BifrostError>(rules.clone())
    };
    let ports = apply("allow a b --tcp 22", &[]).unwrap();
    let both = apply("allow b a --full", &[]).unwrap();
    assert_eq!(both.len(), 2);
    assert!(both[1].full_pair("a", "b"));
    assert_eq!(apply("allow a b --full", &[]).unwrap().len(), 2);
    assert!(apply("revoke b a --tcp 22", &[]).is_err());
    let groups: Vec<PrivateGroup> =
        serde_json::from_value(json!([{"members":["a","b"],"id":"all","mutual":true,"full":true}]))
            .unwrap();
    assert!(apply("revoke a b --full", &groups).is_err());
    assert_eq!(apply("revoke a b --full", &[]).unwrap(), ports);
}

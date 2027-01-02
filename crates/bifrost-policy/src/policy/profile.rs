//! Private sing-box templates are supplied locally, never through the admin API.
use super::*;
use http_body_util::Full;
use hyper::{body::Bytes, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use std::collections::BTreeMap;
use tokio::net::TcpListener;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Feed {
    pub device: String,
    pub token: String,
    pub accounts: BTreeMap<String, Value>,
    pub base: Value,
}

pub fn compile(doc: &Document, feed: &Feed) -> Result<Value, String> {
    doc.validate()?;
    let mut cfg = feed.base.clone();
    let mut choices = BTreeMap::new();
    let mut out = vec![json!({"type":"direct","tag":"local"})];
    for b in doc
        .bindings
        .iter()
        .filter(|b| b.device == feed.device && b.protocol == "trojan" && b.target != "deny")
    {
        let Some(mut entry) = feed.accounts.get(&b.user).cloned() else {
            continue;
        };
        if entry["type"] != "trojan"
            || entry["tls"]["enabled"] != true
            || entry["tls"]["insecure"] == true
            || entry["password"].as_str().is_none_or(str::is_empty)
        {
            return Err("Expected verified Trojan account".into());
        }
        if choices.insert(&b.target, b.user.as_str()).is_some() {
            return Err("Duplicate device target".into());
        }
        entry["tag"] = json!(b.target);
        out.push(entry);
    }
    if !choices.keys().any(|k| k.as_str() == "auto") {
        return Err("Device needs an auto binding".into());
    }
    for g in &doc.groups {
        if g.is_pool() {
            // Automatic routing happens at the ingress, including on legacy clients.
            // No private downstream credentials are exported.
            if !choices.contains_key(&g.id) {
                out.push(
                    json!({"type":"selector","tag":g.id,"outbounds":["auto"],"default":"auto"}),
                );
            }
            continue;
        }
        let options = if g.mode == "fixed" {
            std::slice::from_ref(&g.default)
        } else {
            &g.options
        };
        if options
            .iter()
            .any(|o| o != "local" && !choices.contains_key(o))
        {
            return Err(format!("Missing authorized exit for {}", g.id));
        }
        let mut group =
            json!({"type":"selector","tag":g.id,"outbounds":options,"default":g.default});
        if g.mode == "urltest" {
            group = json!({"type":"urltest","tag":g.id,"outbounds":options,"interval":"5m"})
        }
        out.push(group);
    }
    if !cfg.is_object() {
        return Err("Invalid profile base".into());
    }
    let mut sets = Vec::new();
    let mut rules = vec![
        json!({"port":53,"action":"hijack-dns"}),
        json!({"action":"sniff"}),
        json!({"ip_is_private":true,"action":"route","outbound":"local"}),
    ];
    let mut fake_sets = Vec::new();
    for r in &doc.routes {
        let s = doc
            .sets
            .iter()
            .find(|s| s.id == r.set)
            .expect("validated set");
        let mut names = vec![];
        if !s.entries.is_empty() {
            let mut domains = vec![];
            let mut nets = vec![];
            for item in &s.entries {
                if let Ok(ip) = item.parse::<std::net::IpAddr>() {
                    nets.push(ipnet::IpNet::from(ip).to_string())
                } else if item.contains('/') {
                    nets.push(item.clone())
                } else {
                    domains.push(item.trim_start_matches('.'))
                }
            }
            let mut entries = vec![];
            if !domains.is_empty() {
                entries.push(json!({"domain_suffix":domains}))
            }
            if !nets.is_empty() {
                entries.push(json!({"ip_cidr":nets}))
            }
            sets.push(json!({"type":"inline","tag":s.id,"rules":entries}));
            names.push(s.id.clone());
        }
        if let Some(url) = &s.srs {
            let tag = format!("remote:{}", s.id);
            sets.push(json!({"type":"remote","tag":tag,"format":"binary","url":url,"update_interval":"1h","http_client":"updates"}));
            names.push(tag);
        }
        let transport = r.transport.as_deref().unwrap_or("standard");
        if matches!(transport, "fakeip" | "fakeip-tcp") {
            fake_sets.extend(names.clone())
        }
        if matches!(transport, "tcp" | "fakeip-tcp") {
            rules.push(json!({"rule_set":names,"network":"udp","port":443,"action":"reject"}));
        }
        rules.push(json!({"rule_set":names,"action":"route","outbound":r.group}));
    }
    if !fake_sets.is_empty() {
        let dns = cfg
            .as_object_mut()
            .expect("validated object")
            .entry("dns")
            .or_insert_with(|| json!({}));
        let obj = dns.as_object_mut().ok_or("Invalid DNS base")?;
        let servers = obj
            .entry("servers")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid DNS servers")?;
        if servers.is_empty() {
            servers.push(json!({"type":"local","tag":"system"}))
        }
        servers.push(json!({"type":"fakeip","tag":"policy-fakeip","inet4_range":"198.18.0.0/15","inet6_range":"2001:2::/48"}));
        let rules = obj
            .entry("rules")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid DNS rules")?;
        rules.insert(0,json!({"rule_set":fake_sets,"query_type":["A","AAAA"],"action":"route","server":"policy-fakeip"}));
        rules.insert(1,json!({"rule_set":fake_sets,"query_type":["HTTPS","SVCB"],"action":"predefined","rcode":"NOERROR"}));
    }
    cfg["outbounds"] = json!(out);
    cfg["http_clients"] = json!([{"tag":"updates","detour":"auto"}]);
    if cfg["route"].is_null() {
        cfg["route"] = json!({})
    }
    if !cfg["route"].is_object() {
        return Err("Invalid route base".into());
    }
    let resolver = cfg["dns"]["servers"]
        .as_array()
        .and_then(|servers| {
            servers
                .iter()
                .find(|s| s["type"] != "fakeip" && s["tag"].is_string())
        })
        .map(|s| s["tag"].clone());
    let route = &mut cfg["route"];
    if route["default_domain_resolver"].is_null() {
        if let Some(tag) = resolver {
            route["default_domain_resolver"] = tag;
        }
    }
    if let Some(existing) = route["rules"].as_array() {
        rules.extend(existing.iter().cloned())
    }
    if let Some(existing) = route["rule_set"].as_array() {
        sets.extend(existing.iter().cloned())
    }
    route["rules"] = json!(rules);
    route["rule_set"] = json!(sets);
    route["final"] = json!("auto");
    Ok(cfg)
}

pub async fn serve(
    center: Arc<Center>,
    listener: TcpListener,
    path: PathBuf,
) -> std::io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(std::io::Error::other("Policy feeds must bind loopback"));
    }

    let limit = Arc::new(tokio::sync::Semaphore::new(16));
    loop {
        let permit = limit
            .clone()
            .acquire_owned()
            .await
            .expect("private semaphore");
        let (socket, _) = listener.accept().await?;
        let center = center.clone();
        let path = path.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let service = service_fn(move |req: Request<Incoming>| {
                let path = path.clone();
                let snapshot = center.view();
                async move {
                    let value = if req.method() == Method::GET && !snapshot.broken {
                        let bytes = tokio::fs::read(path).await.unwrap_or_default();
                        response(&snapshot.document, &bytes, req.uri().path())
                    } else {
                        None
                    };
                    let status = if value.is_some() {
                        StatusCode::OK
                    } else {
                        StatusCode::NOT_FOUND
                    };
                    let body = value.map(|v| v.to_string()).unwrap_or_default();
                    Ok::<_, std::convert::Infallible>(
                        Response::builder()
                            .status(status)
                            .header("cache-control", "private, no-store")
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(body)))
                            .unwrap(),
                    )
                }
            });
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(socket), service),
            )
            .await;
        });
    }
}
fn response(doc: &Document, bytes: &[u8], path: &str) -> Option<Value> {
    let feeds: Vec<Feed> = serde_json::from_slice(bytes).ok()?;
    let token = path.strip_prefix("/profiles/")?;
    if token.len() < 32 || !valid(token) {
        return None;
    }
    let mut matches = feeds.iter().filter(|f| f.token == token);
    let feed = matches.next()?;
    if matches.next().is_some() || !valid(&feed.device) {
        return None;
    }
    compile(doc, feed).ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_feed() {
        let mut doc = super::super::tests::fixture();
        doc.sets[0].srs = Some(
            "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-cn.srs"
                .into(),
        );
        doc.bindings.clear();
        let mut accounts = BTreeMap::new();
        for target in ["auto", "sg", "direct"] {
            let user = format!("phone-{target}");
            accounts.insert(
                user.clone(),
                json!({"type":"trojan","tls":{"enabled":true},"password":"test"}),
            );
            doc.bindings.push(Binding {
                user,
                device: "phone".into(),
                protocol: "trojan".into(),
                target: target.into(),
            });
        }
        let token = "a".repeat(40);
        let feed = json!({"device":"phone","accounts":accounts,"token":token,"base":{"route":{"rules":[],"rule_set":[]}}});
        let data = json!([feed]).to_string();
        let get = |doc: &Document| response(doc, data.as_bytes(), &format!("/profiles/{token}"));
        assert!(response(&doc, data.as_bytes(), "/profiles/wrong").is_none());
        assert!(response(
            &doc,
            data.as_bytes(),
            &format!("/profiles/{}", "b".repeat(40))
        )
        .is_none());
        doc.routes[0].transport = Some("fakeip-tcp".into());
        doc.groups[0].options.push("local".into());
        let v = get(&doc).unwrap();
        assert_eq!(v["route"]["default_domain_resolver"], "system");
        assert_eq!(v["dns"]["rules"][0]["server"], "policy-fakeip");
        assert_eq!(v["route"]["rules"][3]["action"], "reject");
        assert_eq!(v["outbounds"][4]["default"], "sg");
        assert_eq!(v["route"]["rule_set"][1]["http_client"], "updates");
        assert!(!v.to_string().contains(&token));
        let mut pooled = doc.clone();
        pooled.groups[0].mode = "least".into();
        pooled.groups[0].options = vec!["sg".into()];
        pooled.bindings.retain(|b| b.target == "auto");
        let cfg = get(&pooled).unwrap();
        assert_eq!(cfg["outbounds"][2]["outbounds"], json!(["auto"]));
        assert!(!cfg["outbounds"].to_string().contains("sg"));
        doc.groups[0].mode = "urltest".into();
        assert_eq!(get(&doc).unwrap()["outbounds"][4]["type"], "urltest");
        doc.groups[0].mode = "fixed".into();
        assert_eq!(
            get(&doc).unwrap()["outbounds"][4]["outbounds"],
            json!(["sg"])
        );
        doc.bindings[1].target = "deny".into();
        assert!(get(&doc).is_none());
    }
}

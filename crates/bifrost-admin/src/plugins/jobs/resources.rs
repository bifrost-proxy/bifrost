//! Resource strings are package constants. No URL, tool, file name, target
//! instance or authentication headers can be substituted by an action.
use super::*;
use crate::im_gateway::{
    owner_auth::redact_outbound_credentials, scheduler::ImScheduler, types::ScheduleTrigger,
};
use std::{net::IpAddr, time::Duration};
use url::{Host, Url};

pub(super) fn validate(cap: &Capability) -> Result<()> {
    let r = cap.resource.as_str();
    let valid = match cap.kind {
        Kind::Event | Kind::Schedule => id(r) && r != "job.completed",
        Kind::Http | Kind::Ai => endpoint(r).is_ok(),
        Kind::Storage => r.len() <= 160 && r.split('/').all(id),
        Kind::Tool => matches!(r, "text.sha256" | "text.qr"),
        Kind::Notify => r == "inbox",
        Kind::Plugin => r.split_once('/').is_some_and(|(i, a)| id(i) && id(a)),
    };
    ensure(valid, "invalid capability resource")
}

fn endpoint(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| Error::Invalid("invalid endpoint"))?;
    let local = matches!(url.host(),Some(Host::Ipv4(ip)) if ip==std::net::Ipv4Addr::LOCALHOST)
        && url.port().is_some_and(|p| p >= 1024 && p != 9900)
        && url.scheme() == "http";
    let remote = matches!(url.host(), Some(Host::Domain(_)))
        && url.scheme() == "https"
        && url.port().is_none();
    ensure(
        (local || remote)
            && url.as_str() == raw
            && raw.len() <= 512
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url
                .path()
                .split('/')
                .skip(1)
                .all(|part| part.is_empty() || id(part)),
        "endpoint not allowed",
    )?;
    Ok(url)
}

fn public_address(ip: IpAddr) -> bool {
    let IpAddr::V4(ip) = ip else { return false };
    let [a, b, _, _] = ip.octets();
    !(ip.is_private()
        || ip.is_link_local()
        || ip.is_loopback()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && matches!(b, 0 | 88))
        || (a == 198 && matches!(b, 18 | 19)))
}

pub(super) fn target(
    db: &Connection,
    actor: &Actor,
    source: &str,
    cap: &Capability,
    input: Option<&Value>,
) -> Result<(String, String, bool, String)> {
    let (instance, name) = cap.resource.split_once('/').ok_or(Error::Denied)?;
    let same_space: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM instances a JOIN instances b USING(space)
        WHERE a.instance=? AND b.instance=?)",
        params![source, instance],
        |r| r.get(0),
    )?;
    if !same_space || source == instance {
        return Err(Error::Denied);
    }
    let (m, epoch) = definition(db, instance)?;
    let action = m.action(name)?;
    actor.permits(db, instance, action)?;
    if let Some(input) = input {
        check(&action.input, input)?
    }
    Ok((
        instance.into(),
        name.into(),
        action.mode == Mode::Write,
        epoch,
    ))
}

pub(super) fn validate_input(cap: &Capability, v: &Value) -> Result<i64> {
    let fields = v.as_object().ok_or(Error::Invalid("object required"))?;
    ensure(encode(v)?.len() <= 8192, "job payload too large")?;
    let string = |name: &str| fields.len() == 1 && v[name].is_string();
    let mut due = now();
    let valid = match cap.kind {
        Kind::Http => fields.is_empty(),
        Kind::Ai => string("prompt"),
        Kind::Tool => string("text"),
        Kind::Storage => match v["op"].as_str() {
            Some("read" | "delete") => fields.len() == 1,
            Some("write") => fields.len() == 2 && v["content"].is_string(),
            _ => false,
        },
        Kind::Schedule => {
            due = v["at"].as_i64().ok_or(Error::Invalid("missing UTC time"))?;
            fields.len() == 2
                && v["payload"].is_object()
                && due > now()
                && due <= now() + 86400 * 30
        }
        Kind::Notify => string("message"),
        Kind::Event | Kind::Plugin => true,
    };
    ensure(valid, "invalid job parameters")?;
    Ok(due)
}

pub(super) fn preview(t: &Ticket) -> Result<Vec<u64>> {
    if t.cap.kind != Kind::Schedule {
        return Ok(vec![]);
    }
    let due = validate_input(&t.cap, &t.input)? as u64;
    let trigger = ScheduleTrigger::Once { run_at: due * 1000 };
    ImScheduler::preview_next_runs(&trigger, now() as u64 * 1000, 1)
        .map_err(|_| Error::Invalid("invalid schedule"))
}

pub(super) fn local(db: &Connection, job: &Job) -> Result<Value> {
    let t = &job.ticket;
    let r = &t.cap.resource;
    let i = &job.instance;
    match t.cap.kind {
        Kind::Event | Kind::Schedule => Ok(json!({"delivered":false})),
        Kind::Tool => {
            let text = t.input["text"].as_str().ok_or(Error::Denied)?;
            if r == "text.sha256" {
                use sha2::{Digest, Sha256};
                Ok(json!({"sha256":format!("{:x}",Sha256::digest(text.as_bytes()))}))
            } else {
                let qr =
                    qrcode::QrCode::new(text).map_err(|_| Error::Invalid("invalid QR data"))?;
                Ok(
                    json!({"width":qr.width(),"modules":qr.into_colors().iter().map(|c|if *c==qrcode::Color::Dark {'1'} else {'0'}).collect::<String>()}),
                )
            }
        }
        Kind::Notify => {
            db.execute(
                "INSERT INTO async_inbox VALUES(?,?,?,?)",
                params![
                    job.id,
                    i,
                    redact_outbound_credentials(
                        t.input["message"].as_str().ok_or(Error::Denied)?,
                        &[]
                    )
                    .as_ref(),
                    now()
                ],
            )?;
            Ok(json!({"delivered":true}))
        }
        Kind::Storage => {
            match t.input["op"].as_str() {
                Some("write") => {
                    db.execute(
                        "INSERT OR REPLACE INTO async_files VALUES(?,?,?)",
                        params![i, r, t.input["content"].as_str()],
                    )?;
                }
                Some("delete") => {
                    db.execute(
                        "DELETE FROM async_files WHERE instance=? AND path=?",
                        params![i, r],
                    )?;
                }
                Some("read") => {
                    let content: Option<String> = db
                        .query_row(
                            "SELECT content FROM async_files WHERE instance=? AND path=?",
                            params![i, r],
                            |r| r.get(0),
                        )
                        .optional()?;
                    return Ok(json!({"content":content}));
                }
                _ => return Err(Error::Denied),
            }
            Ok(json!({"ok":true}))
        }
        _ => Err(Error::Denied),
    }
}

pub(super) async fn network(job: &Job, db: &Connection) -> Result<Value> {
    let t = &job.ticket;
    let url = endpoint(&t.cap.resource)?;
    let mut client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8));
    if let Some(Host::Domain(name)) = url.host() {
        // Pin a validated A record for this request. Never fall back to a
        // second lookup, a proxy, a redirect or a private/translated address.
        let addr = tokio::net::lookup_host((name, 443))
            .await
            .map_err(|_| Error::Invalid("DNS failed"))?
            .find(|addr| public_address(addr.ip()))
            .ok_or(Error::Denied)?;
        client = client.resolve(name, addr);
    }
    let client = client
        .build()
        .map_err(|_| Error::Invalid("client unavailable"))?;
    let ai = t.cap.kind == Kind::Ai;
    let request = if ai {
        client.post(url).json(&json!({"model":"local","messages":[{"role":"user","content":t.input["prompt"]}],"max_tokens":256,"stream":false}))
    } else {
        client.get(url)
    };
    let failed = |_: reqwest::Error| Error::Invalid("endpoint unavailable");
    Auth::Job(job).check(db)?;
    let mut response = request
        .header("Idempotency-Key", &job.id)
        .send()
        .await
        .map_err(failed)?;
    let status = response.status();
    ensure(status.is_success(), "endpoint rejected or redirected")?;
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        ensure(bytes.len() + chunk.len() <= 12288, "response too large")?;
        bytes.extend_from_slice(&chunk);
    }
    let text = if ai {
        let value: Value = serde_json::from_slice(&bytes)?;
        value["choices"][0]["message"]["content"]
            .as_str()
            .ok_or(Error::Invalid("invalid AI response"))?
            .to_string()
    } else {
        String::from_utf8(bytes).map_err(|_| Error::Invalid("invalid UTF-8"))?
    };
    Ok(json!({"status":status.as_u16(),"text":redact_outbound_credentials(&text,&[])}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_rejects_local_link_private_and_mapped_addrs() {
        for ip in [
            "0.1.2.3",
            "127.0.0.1",
            "10.1.2.3",
            "172.16.8.9",
            "192.168.0.1",
            "100.64.22.16",
            "169.254.2.2",
            "::ffff:127.0.0.1",
            "198.18.1.2",
            "224.1.1.1",
        ] {
            assert!(!public_address(ip.parse().unwrap()));
        }
        assert!(public_address("1.1.1.1".parse().unwrap()));
        assert!(endpoint("https://example.test/a").is_ok());
    }
}

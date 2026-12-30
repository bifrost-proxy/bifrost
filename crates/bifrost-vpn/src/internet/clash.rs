//! Explicit, per-session, loopback-only Clash HTTP controller.
use super::*;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::{
    body::{Bytes, Frame, Incoming},
    header,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use tokio::net::TcpListener;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Controller {
    external_controller: SocketAddr,
    #[serde(default)]
    secret: String,
}
pub(crate) fn parse(v: &Value) -> io::Result<Controller> {
    let cfg: Controller = serde_json::from_value(v.clone())
        .map_err(|_| invalid("Invalid Clash API configuration"))?;
    if !cfg.external_controller.ip().is_loopback()
        || cfg.external_controller.port() == 0
        || cfg.secret.len() > 1024
        || !cfg.secret.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(invalid(
            "Clash API needs a loopback address, a port and a valid optional token",
        ));
    }
    Ok(cfg)
}

pub(super) async fn bind(plan: &policy::Plan) -> io::Result<Option<TcpListener>> {
    match &plan.controller {
        Some(c) => Ok(Some(TcpListener::bind(c.external_controller).await?)),
        None => Ok(None),
    }
}
type Body = UnsyncBoxBody<Bytes, Infallible>;
fn reply(code: StatusCode, value: Value) -> Response<Body> {
    let data = if code == StatusCode::NO_CONTENT {
        Bytes::new()
    } else {
        Bytes::from(value.to_string())
    };
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(data).boxed_unsync())
        .unwrap()
}
fn error(code: StatusCode) -> Response<Body> {
    reply(
        code,
        json!({"message":code.canonical_reason().unwrap_or("Error")}),
    )
}
fn traffic(j: flows::Journal) -> Response<Body> {
    let start = j.totals();
    let frames = futures_util::stream::unfold((j, start), |(j, (sent, received))| async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let next = j.totals();
        let line = json!({"up":next.0.saturating_sub(sent),"down":next.1.saturating_sub(received)});
        Some((Ok(Frame::data(Bytes::from(format!("{line}\n")))), (j, next)))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(header::CACHE_CONTROL, "no-store")
        .body(StreamBody::new(frames).boxed_unsync())
        .unwrap()
}
fn connections(j: &flows::Journal) -> Value {
    let (sent, received) = j.totals();
    let active=j.active().into_iter().map(|f|json!({
        "id":f.id,"upload":f.up,"download":f.down,"chains":[f.route],
        "metadata":{"sourceIP":f.source.ip(),"sourcePort":f.source.port().to_string(),"destinationIP":f.target.ip(),"destinationPort":f.target.port().to_string(),"host":f.host,"network":f.network.to_lowercase()}
    })).collect::<Vec<_>>();
    json!({"uploadTotal":sent,"downloadTotal":received,"connections":active})
}
fn proxies(plan: &policy::Plan) -> Value {
    let report = plan.paths.report();
    let rows = report.as_array().unwrap();
    let tag = |n: &Value| rows[n.as_u64().unwrap() as usize]["tag"].clone();
    let mut output = json!({});
    for row in rows {
        let name = row["tag"].as_str().unwrap();
        let kind = match row["type"].as_str().unwrap() {
            "selector" => "Selector",
            "urltest" => "URLTest",
            "hysteria2" => "Hysteria2",
            "tuic" => "Tuic",
            "trojan" => "Trojan",
            "shadowsocks" => "Shadowsocks",
            _ => "Direct",
        };
        let mut o = json!({"name":name,"type":kind,"udp":true,"alive":row["enabled"],"history":[]});
        if let Some(delay) = row["latency_ms"].as_u64() {
            o["history"] = json!([{"delay":delay}]);
        }
        if let Some(items) = row["members"].as_array() {
            o["all"] = Value::Array(items.iter().map(tag).collect());
            o["now"] = tag(&row["selected"]);
        }
        output[name] = o;
    }
    output
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    name: String,
}

struct State {
    exit: Arc<Exit>,
    journal: flows::Journal,
}
impl State {
    async fn respond(&self, req: Request<Incoming>) -> Response<Body> {
        let plan = &self.exit.plan;
        let cfg = plan.controller.as_ref().unwrap();
        let h = req.headers();
        if h.contains_key(header::ORIGIN)
            || h.contains_key("sec-fetch-site")
            || h.contains_key(header::UPGRADE)
            || h.get(header::HOST).and_then(|v| v.to_str().ok())
                != Some(cfg.external_controller.to_string().as_str())
        {
            return error(StatusCode::FORBIDDEN);
        }
        if !cfg.secret.is_empty()
            && h.get(header::AUTHORIZATION).map(|v| v.as_bytes())
                != Some(format!("Bearer {}", cfg.secret).as_bytes())
        {
            return error(StatusCode::UNAUTHORIZED);
        }
        let path = req.uri().path();
        if req.method() == Method::GET {
            match path {
                "/version" => {
                    return reply(
                        StatusCode::OK,
                        json!({"version":concat!("Bifrost ",env!("CARGO_PKG_VERSION"))}),
                    )
                }
                "/connections" => return reply(StatusCode::OK, connections(&self.journal)),
                "/traffic" => return traffic(self.journal.clone()),
                "/proxies" => return reply(StatusCode::OK, json!({"proxies":proxies(plan)})),
                _ => {}
            }
        }
        let Some(parts) = path.strip_prefix("/proxies/") else {
            return error(StatusCode::NOT_FOUND);
        };
        let (raw, delay) = parts
            .strip_suffix("/delay")
            .map_or((parts, false), |p| (p, true));
        let Ok(tag) = percent_encoding::percent_decode_str(raw).decode_utf8() else {
            return error(StatusCode::BAD_REQUEST);
        };
        let Ok(i) = plan.paths.index(&tag) else {
            return error(StatusCode::NOT_FOUND);
        };
        if req.method() == Method::GET {
            if !delay {
                return reply(StatusCode::OK, proxies(plan)[tag.as_ref()].take());
            }
            let mut limit = 8000;
            let mut address = None;
            for (k, v) in url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes()) {
                match k.as_ref() {
                    "url" if address.is_none() => address = Some(v.into_owned()),
                    "timeout" => limit = v.parse::<u64>().unwrap_or(0),
                    _ => return error(StatusCode::BAD_REQUEST),
                }
            }
            let Some(uri) = address
                .filter(|s| s.len() <= 2048 && !s.contains('#'))
                .and_then(|s| s.parse::<hyper::Uri>().ok())
            else {
                return error(StatusCode::BAD_REQUEST);
            };
            if limit == 0
                || !matches!(uri.scheme_str(), Some("http" | "https"))
                || uri.authority().is_none_or(|a| a.as_str().contains('@'))
            {
                return error(StatusCode::BAD_REQUEST);
            }
            // A controller without a token may inspect the session but cannot
            // create arbitrary outbound requests.
            if cfg.secret.is_empty() {
                return error(StatusCode::UNAUTHORIZED);
            }
            return match timeout(
                Duration::from_millis(limit.min(8000)),
                plan.paths.sample(i, &uri, self.exit.index),
            )
            .await
            {
                Ok(Some(ms)) => reply(StatusCode::OK, json!({"delay":ms})),
                _ => error(StatusCode::GATEWAY_TIMEOUT),
            };
        }
        if delay || req.method() != Method::PUT {
            return error(StatusCode::METHOD_NOT_ALLOWED);
        }
        if cfg.secret.is_empty() {
            return error(StatusCode::UNAUTHORIZED);
        }
        let Ok(body) = Limited::new(req.into_body(), 4096).collect().await else {
            return error(StatusCode::BAD_REQUEST);
        };
        let Ok(choice) = serde_json::from_slice::<Selection>(&body.to_bytes()) else {
            return error(StatusCode::BAD_REQUEST);
        };
        let Ok(m) = plan.paths.index(&choice.name) else {
            return error(StatusCode::BAD_REQUEST);
        };
        if plan.change(&format!("/rules/select/{i}/{m}")).is_err() {
            return error(StatusCode::BAD_REQUEST);
        }
        reply(StatusCode::NO_CONTENT, Value::Null)
    }
}
pub(super) async fn run(
    listener: Option<TcpListener>,
    exit: Arc<Exit>,
    journal: flows::Journal,
) -> io::Result<String> {
    let Some(listener) = listener else {
        return std::future::pending().await;
    };
    let state = Arc::new(State { exit, journal });
    let mut workers = JoinSet::new();
    loop {
        tokio::select! {
            item=listener.accept(),if workers.len()<32=>{
                let (stream,_)=item?;
                let state=state.clone();
                workers.spawn(async move{
                    let service=service_fn(move|req|{
                        let state=state.clone();
                        async move {Ok::<_,Infallible>(state.respond(req).await)}
                    });
                    let conn=hyper::server::conn::http1::Builder::new()
                        .timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(Duration::from_secs(5))
                        .keep_alive(false).max_buf_size(16384).serve_connection(TokioIo::new(stream),service);
                    let _=timeout(Duration::from_secs(300),conn).await;
                });
            }
            Some(_)=workers.join_next()=>{}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn request(addr: SocketAddr, method: &str, path: &str, auth: &str, body: &str) -> String {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let req=format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        while buf.len() < 16384 {
            let mut data = [0; 2048];
            let n = timeout(Duration::from_secs(4), s.read(&mut data))
                .await
                .unwrap()
                .unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&data[..n]);
            if path == "/traffic" && buf.contains(&b'{') {
                break;
            }
        }
        String::from_utf8(buf).unwrap()
    }
    #[tokio::test]
    async fn authorized_controller_is_shared_and_non_destructive() {
        for v in [
            json!({"external_controller":"0.0.0.0:9088"}),
            json!({"external_controller":"127.0.0.1:0"}),
            json!({"external_controller":"127.0.0.1:9001","secret":"bad\nkey"}),
            json!({"external_controller":"127.0.0.1:9001","external_ui":"."}),
        ] {
            assert!(parse(&v).is_err());
        }
        let mut p = profile::parse(br#"{"outbounds":[{"type":"direct","tag":"one"}]}"#).unwrap();
        let mut exit = Exit::open(
            &mut p,
            routes::Split::new(false, vec![]).unwrap(),
            "profile",
        )
        .await
        .unwrap();
        assert!(bind(&exit.plan).await.unwrap().is_none());
        let tmp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tmp.local_addr().unwrap();
        let cfg = json!({"outbounds":[{"type":"direct","tag":"one"},{"type":"direct","tag":"two"},{"type":"selector","tag":"pick me","outbounds":["one","two"]}],"experimental":{"clash_api":{"external_controller":addr,"secret":"token"}}});
        exit.index = routes::uplink(addr).unwrap();
        let mut parsed = policy::Plan::parse(&cfg).unwrap();
        parsed.paths = crate::paths::Graph::parse(cfg["outbounds"].as_array().unwrap()).unwrap();
        exit.plan = Arc::new(parsed);
        assert!(bind(&exit.plan).await.is_err());
        drop(tmp);
        let socket = bind(&exit.plan).await.unwrap();
        let plan = exit.plan.clone();
        let journal = flows::Journal::default();
        let meter = journal.begin(addr, addr, "TCP", "Direct");
        meter.label("example.org", None);
        meter.count(123, 456);
        let task = tokio::spawn(run(socket, Arc::new(exit), journal.clone()));
        let get = |path| request(addr, "GET", path, "token", "");
        assert!(request(addr, "GET", "/version", "bad", "")
            .await
            .contains("401 Unauthorized"));
        assert!(request(
            addr,
            "GET",
            "/version",
            "token\r\nOrigin: https://site.test",
            ""
        )
        .await
        .contains("403 Forbidden"));
        assert!(get("/version").await.contains("Bifrost"));
        assert!(get("/connections").await.contains("example.org"));
        assert!(get("/proxies").await.contains("Selector"));
        let path = "/proxies/pick%20me";
        assert!(get(path).await.contains("\"now\":\"one\""));
        assert!(request(addr, "PUT", path, "token", r#"{"name":"two"}"#)
            .await
            .contains("204 No Content"));
        assert_eq!(plan.paths.report()[2]["selected"], 1);
        plan.change("/rules/select/2/0").unwrap();
        assert!(get(path).await.contains("\"now\":\"one\""));
        for body in ["?", r#"{"name":"bad"}"#, r#"{"name":"pick me"}"#] {
            assert!(request(addr, "PUT", path, "token", body)
                .await
                .contains("400 Bad Request"));
        }
        assert!(request(addr, "DELETE", path, "token", "")
            .await
            .contains("405"));
        for url in ["/unknown", "/proxies/no-such-name"] {
            assert!(get(url).await.contains("404"));
        }
        for url in [
            "/proxies/one/delay",
            "/proxies/one/delay?url=file:///x",
            "/proxies/one/delay?foo=x",
        ] {
            assert!(get(url).await.contains("400"));
        }
        let test = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dst = test.local_addr().unwrap();
        let url = format!("/proxies/one/delay?url=http://{dst}/test&timeout=2000");
        let server = async {
            let mut peer = test.accept().await.unwrap().0;
            // Closing a socket with unread request headers can reset the connection.
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                assert!(buf.len() < 4096);
                buf.push(peer.read_u8().await.unwrap());
            }
            assert!(buf.starts_with(b"GET /test HTTP/1.1\r\n"));
            peer.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
        };
        let (reply, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(get(&url), server)
        })
        .await
        .unwrap();
        assert!(reply.contains("\"delay\""));
        drop(test);
        assert!(get(&url).await.contains("504"));
        assert!(get("/proxies/one/delay?url=http://example.test&timeout=x")
            .await
            .contains("400"));
        assert!(get("/proxies/%FF").await.contains("400"));
        assert!(request(addr, "PUT", path, "token", &"x".repeat(4097))
            .await
            .contains("400"));
        assert!(get("/traffic").await.contains("\"down\""));
        drop(meter);
        let rows = get("/connections").await;
        assert!(rows.contains("\"connections\":[]") && rows.contains("\"uploadTotal\":123"));
        assert_eq!(journal.snapshot().len(), 1);
        task.abort();
    }

    #[tokio::test]
    async fn tokenless_controller_is_read_only() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let cfg = json!({"outbounds":[{"type":"direct","tag":"one"}],"experimental":{"clash_api":{"external_controller":addr}}});
        let mut p = profile::parse(cfg.to_string().as_bytes()).unwrap();
        let exit = Exit::open(
            &mut p,
            routes::Split::new(false, vec![]).unwrap(),
            "profile",
        )
        .await
        .unwrap();
        let task = tokio::spawn(run(Some(l), Arc::new(exit), flows::Journal::default()));
        assert!(request(addr, "GET", "/proxies/one", "", "")
            .await
            .contains("Direct"));
        for (method, path) in [
            ("PUT", "/proxies/one"),
            ("GET", "/proxies/one/delay?url=http://example.test"),
        ] {
            assert!(request(addr, method, path, "", "{}").await.contains("401"));
        }
        task.abort();
    }
}

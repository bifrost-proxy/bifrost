use super::*;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Empty};
use hyper::{
    body::{Bytes, Incoming},
    header,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
type Body = UnsyncBoxBody<Bytes, hyper::Error>;

fn response(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(Empty::new().map_err(|x| match x {}).boxed_unsync());
    *r.status_mut() = code;
    r
}
fn target(uri: &hyper::Uri, connect: bool) -> io::Result<Destination> {
    let a = uri
        .authority()
        .ok_or_else(|| invalid("Expected proxy authority"))?;
    if a.as_str().contains('@')
        || (a.as_str() != a.host() && a.port_u16().is_none())
        || if connect {
            uri.scheme().is_some() || a.port_u16().is_none()
        } else {
            uri.scheme_str() != Some("http")
        }
    {
        return Err(invalid("Invalid proxy URI"));
    }
    Ok(Destination {
        host: a.host().trim_matches(['[', ']']).to_ascii_lowercase(),
        port: a.port_u16().unwrap_or(80),
    })
}
fn strip(headers: &mut header::HeaderMap) {
    let remove: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|k| header::HeaderName::from_bytes(k.trim().as_bytes()).ok())
        .collect();
    for key in remove {
        headers.remove(key);
    }
    for key in [
        "proxy-authorization",
        "proxy-authenticate",
        "proxy-connection",
        "connection",
        "upgrade",
        "keep-alive",
        "te",
        "transfer-encoding",
        "trailer",
    ] {
        headers.remove(key);
    }
}
pub(super) async fn serve(
    socket: TcpStream,
    src: SocketAddr,
    exit: Arc<Inbound>,
) -> io::Result<()> {
    let tunnel = std::sync::Mutex::new(None);
    let driver = std::sync::Mutex::new(JoinSet::new());
    let service = service_fn(|mut req: Request<Incoming>| async {
        if !exit.listener.users.is_empty() && !authorized(&exit.listener, req.headers()) {
            let mut res = response(StatusCode::PROXY_AUTHENTICATION_REQUIRED);
            res.headers_mut().insert(
                header::PROXY_AUTHENTICATE,
                header::HeaderValue::from_static("Basic realm=\"Bifrost\""),
            );
            return Ok(res);
        }
        let connect = req.method() == Method::CONNECT;
        let Ok(dest) = target(req.uri(), connect) else {
            return Ok::<_, io::Error>(response(StatusCode::BAD_REQUEST));
        };
        let Ok(Ok(up)) = timeout(Duration::from_secs(15), dest.connect(&exit, src, "http")).await
        else {
            return Ok(response(StatusCode::BAD_GATEWAY));
        };
        if connect {
            *tunnel.lock().unwrap() = Some(up);
            return Ok(response(StatusCode::OK));
        }
        let host = header::HeaderValue::from_str(req.uri().authority().unwrap().as_str())
            .map_err(io::Error::other)?;
        *req.uri_mut() = req
            .uri()
            .path_and_query()
            .map_or("/", |p| p.as_str())
            .parse()
            .map_err(io::Error::other)?;
        strip(req.headers_mut());
        req.headers_mut().insert(header::HOST, host);
        req.headers_mut().insert(
            header::CONNECTION,
            header::HeaderValue::from_static("close"),
        );
        let Upstream {
            stream,
            mut route,
            meter,
            exit: up_exit,
            protocol: up_proto,
            _active_tcp,
            _proto_active,
        } = up;
        let (a, mut b) = tokio::io::duplex(32768);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(a))
            .await
            .map_err(io::Error::other)?;
        driver.lock().unwrap().spawn(async move {
            let _keep_tcp = _active_tcp;
            let _keep_proto = _proto_active;
            let mut server = meter.stream(stream);
            let transfer = tokio::io::copy_bidirectional(&mut b, &mut server);
            let ok = tokio::select! {
                _ = route.interrupted() => false,
                (_, res) = async { tokio::join!(conn, transfer) } => res.is_ok(),
            };
            record_local_outcome(&up_exit, &route, up_proto, ok);
        });
        let mut res = sender.send_request(req).await.map_err(io::Error::other)?;
        strip(res.headers_mut());
        Ok(res.map(BodyExt::boxed_unsync))
    });
    let parts = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .max_buf_size(32768)
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .serve_connection(TokioIo::new(socket), service)
        .without_shutdown()
        .await
        .map_err(io::Error::other)?;
    let up = tunnel.lock().unwrap().take();
    if let Some(mut up) = up {
        up.meter
            .stream(&mut up.stream)
            .write_all(&parts.read_buf)
            .await?;
        return up.forward(parts.io.into_inner()).await;
    }
    Ok(())
}

fn authorized(listener: &Listener, headers: &header::HeaderMap) -> bool {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let Some((scheme, token)) = headers
        .get(header::PROXY_AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
    else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("Basic") {
        return false;
    }
    let Ok(credentials) = STANDARD.decode(token) else {
        return false;
    };
    let Some(i) = credentials.iter().position(|b| *b == b':') else {
        return false;
    };
    listener.authenticated(&credentials[..i], &credentials[i + 1..])
}

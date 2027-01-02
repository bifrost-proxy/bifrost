//! Strict origin-form admin HTTP over an operator-supplied TLS identity.
//! This listener never enters protocol detection, the proxy or the MITM path.
use super::*;
use std::net::IpAddr;
use tokio_rustls::TlsAcceptor;

pub(super) const SETTINGS: [&str; 4] = [
    "BIFROST_ADMIN_HTTPS_LISTEN",
    "BIFROST_ADMIN_HTTPS_NAME",
    "BIFROST_ADMIN_HTTPS_CERT",
    "BIFROST_ADMIN_HTTPS_KEY",
];

pub struct AdminHttps {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    origin: Arc<AdminOrigin>,
}

fn invalid(reason: &str) -> BifrostError {
    BifrostError::Config(format!("Admin HTTPS: {reason}"))
}

// Evaluate ACLs on the same open descriptor as the owner, mode and contents.
// Treat any extended access ACL or unrecognized result as a configuration error.
#[cfg(target_os = "linux")]
fn no_key_acl(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: the fd is live, the name is NUL-terminated, and a zero-length
    // query does not write to the null output buffer.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"system.posix_acl_access".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    size < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENODATA)
}

#[cfg(target_os = "macos")]
fn no_key_acl(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // Darwin's acl_get_fd reads ACL_TYPE_EXTENDED. Additional grants are
    // independent of the Unix group permission bits on this platform.
    unsafe extern "C" {
        fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }
    // SAFETY: the borrowed fd remains open for this query.
    let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
    if acl.is_null() {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT);
    }
    // SAFETY: release only the ACL returned by acl_get_fd, exactly once.
    unsafe { acl_free(acl) };
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_pem(path: &str, private: bool) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const LIMIT: u64 = 1024 * 1024;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| invalid("cannot open PEM file"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return Err(invalid("expected a regular PEM file up to 1 MiB"));
    }
    // Check the opened descriptor, not a second lookup of the path.
    // SAFETY: geteuid takes no arguments and has no preconditions.
    if private
        && (!matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || !no_key_acl(&file))
    {
        return Err(invalid(
            "key must be service-owned, 0400 or 0600, with no other links or extended ACLs",
        ));
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(invalid("oversized PEM file"));
    }
    Ok(data)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_pem(_: &str, _: bool) -> Result<Vec<u8>> {
    Err(invalid(
        "cannot verify owner-only key permissions on this platform",
    ))
}

struct AdminOrigin {
    name: String,
    authority: String,
    default_host: Option<String>,
}

impl AdminOrigin {
    fn new(name: &str, port: u16) -> Result<Self> {
        let name = match name.parse::<IpAddr>() {
            Ok(ip) if ip.is_unspecified() || ip.is_multicast() => {
                return Err(invalid("invalid IP name"))
            }
            Ok(ip) => ip.to_string(),
            Err(_)
                if !name.ends_with('.')
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
                    && rustls::pki_types::DnsName::try_from(name).is_ok() =>
            {
                name.to_ascii_lowercase()
            }
            Err(_) => return Err(invalid("expected one bare IP or DNS name")),
        };
        let host = if name.contains(':') {
            format!("[{name}]")
        } else {
            name.clone()
        };
        Ok(Self {
            name,
            authority: format!("{host}:{port}"),
            default_host: (port == 443).then_some(host),
        })
    }

    fn matches(&self, host: &str) -> bool {
        host.eq_ignore_ascii_case(&self.authority)
            || self
                .default_host
                .as_ref()
                .is_some_and(|h| h.eq_ignore_ascii_case(host))
    }

    fn permits<T>(&self, req: &Request<T>) -> bool {
        if matches!(*req.method(), Method::CONNECT | Method::TRACE)
            || req.uri().scheme().is_some()
            || req.uri().authority().is_some()
        {
            return false;
        }
        let Some(path) = req.uri().path().strip_prefix(ADMIN_PATH_PREFIX) else {
            return false;
        };
        // Bootstrap, cross-origin sharing and injected page bridges belong
        // only to their existing transports, not the remote admin origin.
        if !path.starts_with('/')
            || path.starts_with("/public/")
            || path.starts_with("/share/")
            || path.starts_with("/share-env/")
            || path.starts_with("/api/devtools/bridge/")
            // Some legacy local-only routes accept an absent peer. Never
            // dispatch these operations through a remote-only listener.
            || path.starts_with("/api/mobile-devices")
            || path.starts_with("/api/cert/install")
            || matches!(path, "/tp" | "/api/rules/share-env/exit")
        {
            return false;
        }
        let mut hosts = req.headers().get_all(HOST).iter();
        if !hosts
            .next()
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| self.matches(h))
            || hosts.next().is_some()
        {
            return false;
        }
        let mut origins = req.headers().get_all(hyper::header::ORIGIN).iter();
        if let Some(origin) = origins.next() {
            return origins.next().is_none()
                && origin
                    .to_str()
                    .ok()
                    .and_then(|s| s.strip_prefix("https://"))
                    .is_some_and(|h| self.matches(h));
        }
        true
    }

    async fn handle(
        &self,
        mut req: Request<Incoming>,
        peer: SocketAddr,
        state: Arc<AdminState>,
        push: Option<SharedPushManager>,
    ) -> Response<BoxBody> {
        if !self.permits(&req) {
            return error_response(403, "Admin HTTPS access denied");
        }
        let headers = req.headers_mut();
        for key in [
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-host",
            "x-forwarded-proto",
            "x-real-ip",
            "proxy-authorization",
            "x-bifrost-peer-ip",
        ] {
            headers.remove(key);
        }
        headers.insert(
            "x-bifrost-peer-ip",
            HeaderValue::from_str(&peer.ip().to_string()).expect("IP header"),
        );
        // Preserve the actual peer for audit, but even a local connection to
        // this listener must use the remote login and local-only API rules.
        let mut resp = state.handle_admin_https(req, push, peer).await;
        for (header, value) in resp.headers_mut().iter_mut() {
            if header == hyper::header::SET_COOKIE {
                let mut bytes = value.as_bytes().to_vec();
                bytes.extend_from_slice(b"; Secure");
                *value = HeaderValue::from_bytes(&bytes).expect("valid cookie with Secure suffix");
                value.set_sensitive(true);
            }
        }
        convert_admin_response(resp)
    }
}

// Time out dispatch (including body reads), not streaming responses or upgraded sockets.
async fn dispatch(
    timeout: Duration,
    request: impl std::future::Future<Output = Response<BoxBody>>,
) -> Response<BoxBody> {
    tokio::time::timeout(timeout, request)
        .await
        .unwrap_or_else(|_| {
            let mut resp = error_response(408, "Admin request timed out");
            resp.headers_mut()
                .insert(hyper::header::CONNECTION, HeaderValue::from_static("close"));
            resp
        })
}

impl AdminHttps {
    pub async fn bind(read: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let values = SETTINGS.map(read);
        if values.iter().all(Option::is_none) {
            return Ok(None);
        }
        let [Some(listen), Some(name), Some(cert), Some(key)] = values else {
            return Err(invalid(
                "set BIFROST_ADMIN_HTTPS_LISTEN, _NAME, _CERT and _KEY together",
            ));
        };
        let addr = listen
            .parse::<SocketAddr>()
            .map_err(|_| invalid("invalid listen address"))?;
        if addr.port() == 0 || addr.ip().is_unspecified() || addr.ip().is_multicast() {
            return Err(invalid("bind one specific IP and a nonzero port"));
        }
        let origin = Arc::new(AdminOrigin::new(&name, addr.port())?);
        crate::ensure_crypto_provider();
        let config = bifrost_tls::admin_server_config(
            &origin.name,
            &read_pem(&cert, false)?,
            &read_pem(&key, true)?,
        )?;
        Ok(Some(Self {
            listener: TcpListener::bind(addr).await?,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            origin,
        }))
    }

    pub async fn serve(self, server: &ProxyServer) -> Result<()> {
        const TIMEOUT: Duration = Duration::from_secs(10);
        let state = server
            .admin_state()
            .ok_or_else(|| invalid("admin state unavailable"))?;
        let request_timeout = Duration::from_secs(match server.config().timeout_secs {
            0 => 30,
            secs => secs,
        });
        let mut clients = tokio::task::JoinSet::new();
        info!("Admin HTTPS listening on {}", self.listener.local_addr()?);
        loop {
            let (stream, peer) = tokio::select! {
                _ = clients.join_next(), if !clients.is_empty() => continue,
                result = accept_proxy_client(&self.listener), if clients.len() < 128 => match result {
                    Ok(connection) => connection,
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset) => continue,
                    Err(e) if is_fd_limit_error(&e) => {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                },
            };
            let origin = self.origin.clone();
            let acceptor = self.acceptor.clone();
            let state = state.clone();
            let push = server.push_manager().cloned();
            clients.spawn(async move {
                let Ok(Ok(stream)) = tokio::time::timeout(TIMEOUT, acceptor.accept(stream)).await
                else {
                    return;
                };
                if stream
                    .get_ref()
                    .1
                    .server_name()
                    .is_some_and(|s| !s.eq_ignore_ascii_case(&origin.name))
                {
                    return;
                }
                let service = service_fn(move |req| {
                    let (origin, state, push) = (origin.clone(), state.clone(), push.clone());
                    async move {
                        Ok::<_, std::convert::Infallible>(
                            dispatch(request_timeout, origin.handle(req, peer, state, push)).await,
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .timer(hyper_util::rt::TokioTimer::new())
                    .header_read_timeout(TIMEOUT)
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn admin_https_request_deadline_ends_before_the_response_stream() {
        let response = dispatch(Duration::from_secs(3), std::future::pending()).await;
        assert_eq!(response.status(), 408);
        assert_eq!(response.headers()["connection"], "close");
    }

    #[test]
    fn exact_admin_origin() {
        for bad in [
            "",
            "0.0.0.0",
            "::",
            "224.0.0.1",
            "*.test",
            "host:9443",
            "demo.",
            "https://host",
            "host/path",
            "bad host",
            "[::1]",
        ] {
            assert!(AdminOrigin::new(bad, 9443).is_err(), "{bad}");
        }
        let v6 = AdminOrigin::new("0:0:0:0:0:0:0:1", 443).unwrap();
        assert!(v6.matches("[::1]") && v6.matches("[::1]:443"));
        let origin = AdminOrigin::new("Admin.Test", 9443).unwrap();
        let build = || {
            Request::builder()
                .uri("/_bifrost/api/push")
                .header(HOST, "admin.test:9443")
        };
        assert!(origin.permits(&build().body(()).unwrap()));
        assert!(origin.permits(
            &build()
                .header("origin", "https://ADMIN.test:9443")
                .body(())
                .unwrap()
        ));
        for bad in [
            "http://admin.test:9443",
            "https://localhost:9443",
            "https://admin.test",
            "https://admin.test:9443/",
            "null",
        ] {
            assert!(!origin.permits(&build().header("origin", bad).body(()).unwrap()));
        }
        let good = "https://admin.test:9443";
        assert!(!origin.permits(
            &build()
                .header("origin", good)
                .header("origin", good)
                .body(())
                .unwrap()
        ));
        assert!(!origin.permits(&build().header(HOST, "admin.test:9443").body(()).unwrap()));
        assert!(!origin.permits(&Request::builder().uri("/_bifrost/").body(()).unwrap()));
        for host in [
            "admin.test",
            "admin.test:80",
            "localhost:9443",
            "admin.test.:9443",
        ] {
            assert!(!origin.permits(
                &Request::builder()
                    .uri("/_bifrost/")
                    .header(HOST, host)
                    .body(())
                    .unwrap()
            ));
        }
        for path in [
            "/",
            "/_bifrost-other",
            "https://admin.test:9443/_bifrost/",
            "/_bifrost/public/cert",
            "/_bifrost/tp",
            "/_bifrost/share/rule",
            "/_bifrost/share-env/exit",
            "/_bifrost/api/rules/share-env/exit",
            "/_bifrost/api/devtools/bridge/test/ws",
            "/_bifrost/api/mobile-devices",
            "/_bifrost/api/cert/install/",
        ] {
            assert!(!origin.permits(&build().uri(path).body(()).unwrap()));
        }
        for method in [Method::CONNECT, Method::TRACE] {
            assert!(!origin.permits(&build().method(method).body(()).unwrap()));
        }
    }

    #[tokio::test]
    async fn opt_in_requires_complete_configuration() {
        assert!(AdminHttps::bind(&|_| None).await.unwrap().is_none());
        for key in SETTINGS {
            assert!(AdminHttps::bind(&|k| (k == key).then(|| "value".into()))
                .await
                .is_err());
        }
        for address in [
            "",
            "localhost:1234",
            "0.0.0.0:9443",
            "[::]:9443",
            "127.0.0.1:0",
            "224.0.0.1:9443",
            "127.0.0.1:9443",
        ] {
            let read = |k: &str| {
                Some(
                    if k == SETTINGS[0] {
                        address
                    } else if k == SETTINGS[1] {
                        "localhost"
                    } else {
                        ""
                    }
                    .to_owned(),
                )
            };
            assert!(AdminHttps::bind(&read).await.is_err());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn private_key_requires_owner_only_regular_file() {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("bifrost-admin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let key = dir.join("key");
        let path = key.to_str().unwrap();
        assert!(read_pem(dir.to_str().unwrap(), true).is_err());
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&key)
            .unwrap();
        assert!(read_pem(path, true).is_ok());
        let link = dir.join("other");
        std::fs::hard_link(&key, &link).unwrap();
        assert!(read_pem(path, true).is_err());
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&key, &link).unwrap();
        assert!(read_pem(link.to_str().unwrap(), true).is_err());
        file.set_permissions(std::fs::Permissions::from_mode(0o400))
            .unwrap();
        assert!(read_pem(path, true).is_ok());
        file.set_permissions(std::fs::Permissions::from_mode(0o640))
            .unwrap();
        assert!(read_pem(path, true).is_err());
        assert!(read_pem(path, false).is_ok());
        file.set_len(1024 * 1024 + 1).unwrap();
        assert!(read_pem(path, false).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn admin_https_never_grants_local_access_and_rechecks_settings() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        crate::ensure_crypto_provider();
        let dir = std::env::temp_dir().join(format!("admin-tls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        std::fs::write(dir.join("leaf.crt"), cert.cert.pem()).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("leaf.key"))
            .unwrap()
            .write_all(cert.signing_key.serialize_pem().as_bytes())
            .unwrap();

        let addr = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let settings = [
            addr.to_string(),
            "localhost".into(),
            dir.join("leaf.crt").display().to_string(),
            dir.join("leaf.key").display().to_string(),
        ];
        let read = |key: &str| {
            SETTINGS
                .iter()
                .position(|&k| k == key)
                .map(|i| settings[i].clone())
        };
        let listener = AdminHttps::bind(&read).await.unwrap().unwrap();
        assert!(AdminHttps::bind(&read).await.is_err());
        struct StubHttpsAdmin;

        #[async_trait::async_trait]
        impl bifrost_traffic::AdminRequestHandler for StubHttpsAdmin {
            async fn handle_http(
                &self,
                _req: Request<Incoming>,
                _push: Option<SharedPushManager>,
                _peer: Option<SocketAddr>,
            ) -> Response<bifrost_traffic::AdminBoxBody> {
                unreachable!()
            }

            async fn handle_https(
                &self,
                req: Request<Incoming>,
                _push: Option<SharedPushManager>,
                _peer: SocketAddr,
            ) -> Response<bifrost_traffic::AdminBoxBody> {
                let path = req.uri().path().to_string();
                let (status, cookie, body) = match (req.method().as_str(), path.as_str()) {
                    ("GET", "/_bifrost/api/auth/status") => {
                        (200, None, r#"{"auth_required":true}"#)
                    }
                    ("GET", "/_bifrost/api/config/performance") => {
                        (401, None, r#"{"error":"unauthorized"}"#)
                    }
                    ("POST", "/_bifrost/api/auth/logout") => (
                        200,
                        Some("bifrost_token=; HttpOnly; SameSite=Strict"),
                        r#"{"ok":true}"#,
                    ),
                    _ => (403, None, r#"{"error":"forbidden"}"#),
                };
                let mut builder = Response::builder()
                    .status(status)
                    .header("Content-Type", "application/json");
                if let Some(c) = cookie {
                    builder = builder.header("Set-Cookie", c);
                }
                builder
                    .body(
                        http_body_util::Full::new(Bytes::from_static(body.as_bytes()))
                            .map_err(|never| match never {})
                            .boxed(),
                    )
                    .unwrap()
            }

            async fn handle_sync_login_callback(
                &self,
                _req: Request<Incoming>,
            ) -> Response<bifrost_traffic::AdminBoxBody> {
                unreachable!()
            }

            async fn handle_trust_probe_proxy_configured(
                &self,
                _req: Request<Incoming>,
                _peer: SocketAddr,
                _push: Option<&SharedPushManager>,
            ) -> Response<bifrost_traffic::AdminBoxBody> {
                unreachable!()
            }

            fn is_active_trust_probe_target(&self, _host: &str, _port: u16) -> bool {
                false
            }

            fn remote_http_admin_enabled(&self) -> bool {
                false
            }

            fn badge_rules_json(&self) -> String {
                "{}".to_string()
            }
        }

        let state = AdminState::new(addr.port()).with_admin_handler(Arc::new(StubHttpsAdmin));
        let server = ProxyServer::new(ProxyConfig::default()).with_admin_state(state);
        let task = tokio::spawn(async move { listener.serve(&server).await });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let client = tokio_rustls::TlsConnector::from(Arc::new(
            bifrost_tls::client_config_builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        ));
        let request = |method: &'static str, path: &'static str| {
            let client = client.clone();
            async move {
                let socket = TcpStream::connect(addr).await.unwrap();
                let mut tls = client
                    .connect("localhost".try_into().unwrap(), socket)
                    .await
                    .unwrap();
                let payload = format!(
                    "{method} /_bifrost/api/{path} HTTP/1.1
Host: localhost:{}
Connection: close
Content-Length: 0

",
                    addr.port()
                );
                tls.write_all(payload.as_bytes()).await.unwrap();
                let mut reply = String::new();
                tls.read_to_string(&mut reply).await.unwrap();
                reply
            }
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            assert!(request("GET", "auth/status")
                .await
                .contains("\"auth_required\":true"));
            assert!(request("GET", "config/performance")
                .await
                .starts_with("HTTP/1.1 401"));
            assert!(request("POST", "auth/logout")
                .await
                .contains("SameSite=Strict; Secure"));
            assert!(request("GET", "unknown").await.starts_with("HTTP/1.1 403"));
        })
        .await
        .unwrap();
        task.abort();
        let _ = task.await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}

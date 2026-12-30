pub(crate) mod manager;
use super::*;
use crate::{profile::Profile, tunnel::Status};
use http_body_util::{BodyExt, Full};
use hyper::{
    body::Bytes,
    header::{AUTHORIZATION, HOST, ORIGIN},
    Request, Response,
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use std::{convert::Infallible, fs, net::Ipv4Addr};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::{sleep, timeout},
};

// A concurrent process launch can briefly retain a duplicate of the open
// descriptor. Release the lock explicitly on every exit.
pub struct Lock(fs::File);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn lock(dir: &Path) -> io::Result<Lock> {
    try_session_lock(dir)?
        .ok_or_else(|| invalid("Another VPN session is active in this data directory"))
}
fn try_session_lock(dir: &Path) -> io::Result<Option<Lock>> {
    profile::prepare(dir)?;
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("session.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => Err(err),
    }
}
#[derive(Serialize, Deserialize, Clone)]
struct Local {
    port: u16,
    token: String,
}
impl Local {
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
    fn url(&self) -> String {
        format!("http://{}", self.host())
    }
    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }
}
struct Lease(PathBuf);
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
#[derive(Clone, Copy)]
enum Action {
    Stop,
    Refresh,
}
#[derive(Clone)]
struct Panel {
    plan: Option<std::sync::Arc<policy::Plan>>,
    local: Local,
    status: watch::Receiver<Status>,
    control: mpsc::Sender<Action>,
}

impl Panel {
    async fn respond<B>(&self, r: Request<B>) -> Result<Response<Full<Bytes>>, Infallible> {
        let path = r.uri().path();
        let host = r
            .headers()
            .get(HOST)
            .is_some_and(|h| h == self.local.host().as_str());
        let origin = r
            .headers()
            .get(ORIGIN)
            .is_none_or(|v| v == self.local.url().as_str());
        let auth = r
            .headers()
            .get(AUTHORIZATION)
            .is_some_and(|h| h == self.local.auth().as_str());
        let (code, mime, body) = if !host || !origin {
            (403, "text/plain", "Forbidden".into())
        } else if path == "/" && r.method() == "GET" {
            (
                200,
                "text/html; charset=utf-8",
                include_str!("dashboard.html").to_string(),
            )
        } else if !auth {
            (403, "text/plain", "Forbidden".into())
        } else if path.starts_with("/rules") {
            match &self.plan {
                Some(plan) if path == "/rules" && r.method() == "GET" => {
                    (200, "application/json", plan.report().to_string())
                }
                Some(plan) if r.method() == "POST" && plan.change(path).is_ok() => {
                    (202, "application/json", plan.report().to_string())
                }
                _ => (409, "text/plain", "Policy action unavailable".into()),
            }
        } else if path == "/metrics" && r.method() == "GET" {
            (200, "application/json", {
                let current = self.status.borrow();
                crate::metrics::build_diagnostics(&current, self.plan.as_deref()).to_string()
            })
        } else if path == "/status" && r.method() == "GET" {
            (200, "application/json", {
                let current = self.status.borrow();
                let mut value = serde_json::json!(&*current);
                if let Some(plan) = &self.plan {
                    value["policy"] = plan.report();
                }
                value["diagnostics"] =
                    crate::metrics::build_diagnostics(&current, self.plan.as_deref());
                value.to_string()
            })
        } else if r.method() == "POST" && matches!(path, "/disconnect" | "/reconnect") {
            let action = if path == "/disconnect" {
                Action::Stop
            } else {
                Action::Refresh
            };
            if self.control.try_send(action).is_ok() {
                (202, "text/plain", "Accepted".into())
            } else {
                (409, "text/plain", "Busy".into())
            }
        } else {
            (404, "text/plain", "Unknown action".into())
        };
        Ok(Response::builder().status(code)
            .header("Content-Type",mime)
            .header("Cache-Control","no-store")
            .header("X-Content-Type-Options","nosniff")
            .header("Referrer-Policy","no-referrer")
            .header("Content-Security-Policy","default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
            .body(Full::new(Bytes::from(body))).unwrap())
    }
}

pub async fn request(dir: &Path, cmd: Command) -> io::Result<String> {
    profile::prepare(dir)?;
    let local: Local = serde_json::from_reader(
        fs::File::open(dir.join("session.json"))
            .map_err(|_| invalid("No active VPN for this data directory"))?,
    )?;
    if matches!(cmd, Command::Dashboard) {
        return Ok(format!("{}/#{}", local.url(), local.token));
    }
    let owned;
    let (method, path) = match cmd {
        Command::Rules {
            action: RulesAction::Status,
        } => ("GET", "/rules"),
        Command::Rules { ref action } => {
            owned = match action {
                RulesAction::Status => unreachable!(),
                RulesAction::Refresh => "/rules/refresh".into(),
                RulesAction::Test => "/rules/test".into(),
                RulesAction::Rule { index, enabled } => format!("/rules/rule/{index}/{enabled}"),
                RulesAction::Node { index, enabled } => format!("/rules/node/{index}/{enabled}"),
                RulesAction::Select { group, member } => format!("/rules/select/{group}/{member}"),
            };
            ("POST", owned.as_str())
        }
        Command::Reconnect => ("POST", "/reconnect"),
        Command::Disconnect => ("POST", "/disconnect"),
        Command::Metrics => ("GET", "/metrics"),
        _ => ("GET", "/status"),
    };
    timeout(Duration::from_secs(3), async {
        let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local.port)).await?;
        let (mut client, conn) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(conn);
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, local.host())
            .header(AUTHORIZATION, local.auth())
            .body(http_body_util::Empty::<Bytes>::new())
            .map_err(io::Error::other)?;
        let res = client.send_request(req).await.map_err(io::Error::other)?;
        if !res.status().is_success() {
            return Err(invalid("VPN control request refused"));
        }
        if method == "POST" && !path.starts_with("/rules/") {
            return Ok("Accepted".to_string());
        }
        let data = http_body_util::Limited::new(res.into_body(), 2 * 1024 * 1024)
            .collect()
            .await
            .map_err(io::Error::other)?
            .to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&data)?;
        Ok(match cmd {
            Command::Peers => value["peers"].to_string(),
            Command::Services => value["services"].to_string(),
            _ => value.to_string(),
        })
    })
    .await?
}

/// Advance consecutive failure state and compute the reconnect delay: fast
/// retry (150ms) after a previously healthy session, exponential backoff
/// (1s..16s) across consecutive failed attempts.
pub(crate) fn next_reconnect_backoff(
    was_connected: bool,
    consecutive_failures: &mut u32,
) -> Duration {
    if was_connected {
        *consecutive_failures = 0;
        Duration::from_millis(150)
    } else {
        let delay = Duration::from_secs(1 << (*consecutive_failures).min(4));
        *consecutive_failures = consecutive_failures.saturating_add(1);
        delay
    }
}

pub async fn serve<L: tunnel::Link>(
    dir: &Path,
    p: &Profile,
    options: &Options,
    dev: &L,
    name: &str,
) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let local = Local {
        port: listener.local_addr()?.port(),
        token: uuid::Uuid::new_v4().to_string(),
    };
    let path = dir.join("session.json");
    if path.try_exists()? {
        fs::remove_file(&path)?
    }
    profile::persist(dir, &path, &serde_json::to_vec(&local)?)?;
    let _lease = Lease(path);
    let (tx, status) = watch::channel(Status::new(p, name));
    let (control, mut actions) = mpsc::channel(4);
    let panel = Panel {
        plan: p.uplink.map(|_| p.plan.clone()),
        local,
        status,
        control,
    };
    let mut workers = tokio::task::JoinSet::new();

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut metrics_tick = tokio::time::interval(Duration::from_secs(1));
    metrics_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut consecutive_failures = 0u32;
    'reconnect: for retry in 0u64.. {
        tx.send_modify(|s| {
            *s = Status::new(p, name);
            s.reconnects = retry;
        });
        let run = async {
            let err = tunnel::session(p, options, dev, &tx, retry).await.err();
            let was_connected = tx.borrow().state == "connected";
            if let Some(err) = err {
                eprintln!("Private link unavailable ({}) · retrying", err.kind());
            }
            tx.send_modify(|s| {
                *s = Status::new(p, name);
                s.state = "reconnecting";
                s.reconnects = retry;
            });
            let delay = next_reconnect_backoff(was_connected, &mut consecutive_failures);
            sleep(delay).await;
        };
        tokio::pin!(run);
        loop {
            tokio::select! {
                _ = &mut ctrl_c => break 'reconnect,
                _ = &mut run => break,
                _ = metrics_tick.tick() => {
                    crate::metrics::sample_plane(&p.plane, panel.plan.as_deref().map(|pl| &pl.paths));
                },
                action = actions.recv() => match action {
                    Some(Action::Refresh) => {
                        if let Some(plan) = &panel.plan {
                            plan.updates.request("reconnect");
                        }
                        break;
                    },
                    _ => {
                        // Let the control connection finish its short acknowledgement.
                        sleep(Duration::from_millis(80)).await;
                        break 'reconnect;
                    }
                },
                Some(_) = workers.join_next() => {},
                accepted = listener.accept(), if workers.len() < 16 => {
                    let (socket, _) = accepted?;
                    workers.spawn(handle(socket, panel.clone()));
                }
            }
        }
    }
    Ok(())
}

async fn handle(socket: TcpStream, panel: Panel) {
    let service = hyper::service::service_fn(move |r| {
        let view = panel.clone();
        async move { view.respond(r).await }
    });
    let conn = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(socket), service);
    let _ = timeout(Duration::from_secs(4), conn).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn local_origin_and_capability_required_for_control() {
        let p = crate::tests::test_profile();
        let (_tx, status) = watch::channel(Status::new(&p, "test"));
        let (control, _actions) = mpsc::channel(1);
        let local = Local {
            port: 12345,
            token: "test-only".into(),
        };
        let panel = Panel {
            plan: Some(p.plan.clone()),
            local: local.clone(),
            control,
            status,
        };
        let request = |method: &str, path: &str, host: &str, origin: &str, token: &str| {
            Request::builder()
                .method(method)
                .uri(path)
                .header(HOST, host)
                .header(ORIGIN, origin)
                .header(AUTHORIZATION, token)
                .body(())
                .unwrap()
        };
        let host = local.host();
        let origin = local.url();
        let token = local.auth();
        let home = panel
            .respond(request("GET", "/", &host, &origin, ""))
            .await
            .unwrap();
        assert_eq!(home.status(), 200);
        assert_eq!(home.headers()["Cache-Control"], "no-store");
        for (auth, h, o) in [
            ("wrong", &host, &origin),
            (&token, &"example.org".to_owned(), &origin),
            (&token, &host, &"null".to_owned()),
        ] {
            let res = panel
                .respond(request("POST", "/disconnect", h, o, auth))
                .await
                .unwrap();
            assert_eq!(res.status(), 403);
        }
        let metrics_res = panel
            .respond(request("GET", "/metrics", &host, &origin, &token))
            .await
            .unwrap();
        assert_eq!(metrics_res.status(), 200);
        let metrics_json: serde_json::Value =
            serde_json::from_slice(&metrics_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(metrics_json["tun"].is_object());
        assert!(metrics_json["connections"].is_object());
        assert_eq!(metrics_json["overload"]["level"], "normal");
        assert!(metrics_json["routing"]["outbounds"].is_array());
        assert!(metrics_json["time_series"].is_array());

        let status_res = panel
            .respond(request("GET", "/status", &host, &origin, &token))
            .await
            .unwrap();
        assert_eq!(status_res.status(), 200);
        let status_json: serde_json::Value =
            serde_json::from_slice(&status_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(status_json["diagnostics"]["tun"].is_object());
        assert!(status_json["policy"]["routing_decisions"].is_array());
        assert!(status_json["policy"]["routing_summary"].is_object());

        for (method, path, expected) in [
            ("GET", "/status", 200),
            ("GET", "/metrics", 200),
            ("GET", "/rules", 200),
            ("POST", "/rules/refresh", 202),
            ("POST", "/rules/node/99/false", 409),
            ("GET", "/disconnect", 404),
            ("POST", "/reconnect", 202),
            ("POST", "/disconnect", 409),
        ] {
            assert_eq!(
                panel
                    .respond(request(method, path, &host, &origin, &token))
                    .await
                    .unwrap()
                    .status(),
                expected
            );
        }
    }

    #[test]
    fn session_lock_unlocks_even_when_a_descriptor_is_retained() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("vpn");
        let guard = lock(&dir).unwrap();
        let duplicate = guard.0.try_clone().unwrap();
        assert!(lock(&dir).is_err());
        drop(guard);
        let _reacquired = lock(&dir).unwrap();
        drop(duplicate);
    }

    #[test]
    fn reconnect_delay_resets_after_connected_session_and_caps_backoff() {
        let mut failures = 0u32;
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(2)
        );
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(4)
        );
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(8)
        );
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(16)
        );
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(16)
        );
        assert_eq!(
            next_reconnect_backoff(true, &mut failures),
            Duration::from_millis(150)
        );
        assert_eq!(failures, 0);
        assert_eq!(
            next_reconnect_backoff(false, &mut failures),
            Duration::from_secs(1)
        );
    }
}

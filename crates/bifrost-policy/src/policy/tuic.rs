//! Read-only sing-box source rule sets on an already authenticated TUIC stream.
//! This service never opens a socket or forwards a request to the admin API.
use super::{Center, Document};
use http_body_util::Full;
use hyper::{
    body::Bytes, header, server::conn::http1, service::service_fn, Method, Request, Response,
    StatusCode,
};
use hyper_util::rt::TokioIo;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    convert::Infallible,
    io,
    net::IpAddr,
    sync::Arc,
};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Clone)]
pub struct TuicRuleFeed {
    center: Arc<Center>,
    protocol: &'static str,
    user: Arc<str>,
    account: Option<super::devices::Account>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Query {
    client: Client,
    format: Format,
    policy: Option<String>,
    rule: Option<Rule>,
    set: Option<String>,
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
enum Client {
    #[default]
    SingBox,
}
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    Source,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Rule {
    Gateway,
    Local,
    Tcp,
    Fakeip,
    Ipv4,
}

impl Rule {
    fn includes(&self, local: bool, mode: &str) -> bool {
        match self {
            Self::Gateway => !local,
            Self::Local => local,
            Self::Tcp => !local && matches!(mode, "tcp" | "fakeip-tcp"),
            Self::Fakeip => !local && matches!(mode, "fakeip" | "fakeip-tcp"),
            Self::Ipv4 => !local && mode == "tcp",
        }
    }
}

#[derive(Default)]
struct Entries {
    domains: BTreeSet<String>,
    networks: BTreeSet<String>,
}

impl Entries {
    fn add(&mut self, entry: &str, include_networks: bool) {
        if let Ok(ip) = entry.parse::<IpAddr>() {
            if include_networks {
                self.networks.insert(ipnet::IpNet::from(ip).to_string());
            }
        } else if entry.contains('/') {
            if include_networks {
                self.networks.insert(entry.to_owned());
            }
        } else {
            self.domains
                .insert(entry.trim_start_matches('.').to_ascii_lowercase());
        }
    }

    fn sing_box_source(self) -> Vec<u8> {
        // Domain and IP matches must be alternatives, not an AND condition.
        let mut rules = Vec::new();
        if !self.domains.is_empty() {
            rules.push(json!({"domain_suffix":self.domains}));
        }
        if !self.networks.is_empty() {
            rules.push(json!({"ip_cidr":self.networks}));
        }
        json!({"version":3,"rules":rules}).to_string().into_bytes()
    }
}

pub(super) fn render(
    doc: &Document,
    uri: &hyper::Uri,
    protocol: &str,
    user: &str,
) -> Result<(String, Vec<u8>), StatusCode> {
    use StatusCode as Status;
    if uri.path() != "/v1/rules" {
        return Err(Status::NOT_FOUND);
    }
    let q: Query = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| Status::BAD_REQUEST)?;
    if let Some(role) = q.policy {
        if q.rule.is_some() || q.set.is_some() {
            return Err(Status::BAD_REQUEST);
        }
        let bytes = doc
            .project(protocol, user, &role)
            .ok_or(Status::BAD_REQUEST)?;
        return Ok((format!("policy:{role}"), bytes));
    }
    let mut entries = Entries::default();
    let role = match (q.rule, q.set) {
        (None, Some(name)) => {
            let set = doc
                .sets
                .iter()
                .find(|s| s.id == name && doc.routes.iter().any(|r| r.set == name))
                .ok_or(Status::NOT_FOUND)?;
            if set.srs.is_some() {
                return Err(Status::UNPROCESSABLE_ENTITY);
            }
            for e in &set.entries {
                entries.add(e, true);
            }
            "named".to_string()
        }
        (Some(rule), None) => {
            let groups: HashMap<_, _> = doc
                .groups
                .iter()
                .map(|g| (&g.id, g.default == "local"))
                .collect();
            let sets: HashMap<_, _> = doc.sets.iter().map(|s| (&s.id, &s.entries)).collect();
            // Published snapshots have already passed reference validation.
            for route in &doc.routes {
                if rule.includes(
                    groups[&route.group],
                    route.transport.as_deref().unwrap_or("standard"),
                ) {
                    for e in sets[&route.set] {
                        entries.add(e, false);
                    }
                }
            }
            format!(
                "shared:{}",
                match rule {
                    Rule::Gateway => "gateway",
                    Rule::Local => "local",
                    Rule::Tcp => "tcp",
                    Rule::Fakeip => "fakeip",
                    Rule::Ipv4 => "ipv4",
                }
            )
        }
        _ => return Err(Status::BAD_REQUEST),
    };
    Ok((
        role,
        match (q.client, q.format) {
            (Client::SingBox, Format::Source) => entries.sing_box_source(),
        },
    ))
}
impl TuicRuleFeed {
    pub fn new(center: Arc<Center>, user: &str) -> Self {
        Self::for_protocol(center, "tuic", user)
    }
    pub fn for_protocol(center: Arc<Center>, protocol: &'static str, user: &str) -> Self {
        Self {
            protocol,
            center,
            user: Arc::from(user),
            account: None,
        }
    }

    pub fn authenticated(mut self, account: &super::devices::Account) -> Self {
        if !account.rules_only && account.id == self.user.as_ref() {
            self.account = Some(account.clone());
        }
        self
    }
    fn response<B>(&self, req: &Request<B>) -> Response<Full<Bytes>> {
        if req.uri().path().starts_with("/v1/profile/") {
            let body = self.account.as_ref().and_then(|a| {
                super::profile_sync::Request::from_http(req)
                    .and_then(|query| self.center.sync_response(self.protocol, a, &query))
            });
            let status = if body.is_some() { 200 } else { 404 };
            return Response::builder()
                .status(status)
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(body.unwrap_or_default())))
                .unwrap();
        }
        let view = self.center.view();
        let doc = &view.document;
        let allowed = !view.broken
            && req.method() == Method::GET
            && match self.center.devices.target(self.protocol, &self.user) {
                Some(t) => t != "deny",
                None => doc.startup_feed(self.protocol, &self.user).is_some(),
            };
        let mut res = Response::new(Full::default());
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("private, no-cache"),
        );
        if !allowed {
            *res.status_mut() = StatusCode::NOT_FOUND;
            return res;
        };
        let (role, body) = match render(doc, req.uri(), self.protocol, &self.user) {
            Ok(body) => body,
            Err(status) => {
                *res.status_mut() = status;
                return res;
            }
        };
        self.center
            .record_fetch(self.protocol, &self.user, &role, view.revision);
        let tag = format!("\"{}\"", hex::encode(Sha256::digest(&body)));
        res.headers_mut()
            .insert(header::ETAG, tag.parse().expect("hex digest"));
        if req
            .headers()
            .get(header::IF_NONE_MATCH)
            .is_some_and(|s| s == tag.as_str())
        {
            *res.status_mut() = StatusCode::NOT_MODIFIED;
        } else {
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json"),
            );
            *res.body_mut() = Full::new(Bytes::from(body));
        }
        res
    }

    /// The caller bounds the lifetime like other TUIC handshakes.
    pub async fn serve(self, stream: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
        http1::Builder::new()
            .keep_alive(false)
            .max_buf_size(16 * 1024)
            .serve_connection(
                TokioIo::new(stream),
                service_fn(move |req| std::future::ready(Ok::<_, Infallible>(self.response(&req)))),
            )
            .await
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests;

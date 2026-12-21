//! One immutable HTML resource. There is no filesystem, outbound client,
//! policy resolver, or admin service on the public request path.
use super::{invalid, Http3, HANDSHAKE};
use crate::proxy::http::format_connection_endpoint;
use bytes::Bytes;
use hyper::{Method, Request, Response};
use std::{io, time::Duration};
use tokio::{sync::Semaphore, time::timeout};

// Reserve most of the existing connection budget for authenticated tunnels.
const PERSISTENT_VISITORS: usize = 16;

type Stream = h3::server::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>;

pub(crate) struct Site {
    authority: String,
    default_host: Option<String>,
    html: Bytes,
    visitors: Semaphore,
}

impl Site {
    pub(crate) fn new(host: &str, port: u16, html: String) -> io::Result<Self> {
        if html.len() > 64 * 1024 || html.trim().is_empty() {
            return Err(invalid());
        }
        let authority = format_connection_endpoint(host, port);
        Ok(Self {
            default_host: authority.strip_suffix(":443").map(str::to_owned),
            authority,
            html: Bytes::from(html),
            visitors: Semaphore::new(PERSISTENT_VISITORS),
        })
    }

    fn accepts(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case(&self.authority)
            || self
                .default_host
                .as_ref()
                .is_some_and(|host| name.eq_ignore_ascii_case(host))
    }
}

// Only continue with HTTP/3 requests after the first public response. Limit
// keep-alive separately, without a queue or any permit on the relay path.
pub(super) async fn serve(site: &Site, mut http: Http3) -> io::Result<()> {
    let _visitor = site
        .visitors
        .try_acquire()
        .map_err(|_| io::ErrorKind::WouldBlock)?;
    timeout(Duration::from_secs(30), async {
        for _ in 1..32 {
            let Some(next) = timeout(HANDSHAKE, http.accept())
                .await?
                .map_err(io::Error::other)?
            else {
                break;
            };
            let (req, stream) = next.resolve_request().await.map_err(io::Error::other)?;
            respond(select(Some(site), req), stream).await?;
        }
        Ok(())
    })
    .await?
}

fn public_request(req: &Request<()>, site: &Site) -> bool {
    let uri = req.uri();
    matches!(*req.method(), Method::GET | Method::HEAD)
        && uri.scheme_str() == Some("https")
        && matches!(uri.path(), "/" | "/index.html")
        && uri.query().is_none()
        && !req.headers().keys().any(|key| {
            matches!(
                key.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "x-api-key"
            ) || key.as_str().starts_with("hysteria-")
                || key.as_str().starts_with("x-bifrost-")
        })
        && uri.authority().is_some_and(|a| site.accepts(a.as_str()))
}

pub(super) struct Page {
    body: Bytes,
    head: bool,
}

// Consume and discard the request at the protocol boundary. The responder
// only receives an immutable resource or a generic miss.
pub(super) fn select(site: Option<&Site>, req: Request<()>) -> Option<Page> {
    site.filter(|site| public_request(&req, site))
        .map(|site| Page {
            body: site.html.clone(),
            head: req.method() == Method::HEAD,
        })
}

pub(super) async fn respond(page: Option<Page>, mut stream: Stream) -> io::Result<()> {
    let response = if let Some(Page { body, head }) = &page {
        // Content-Length is optional on HEAD. Some h3 clients check it
        // against the absent DATA frames and close the entire connection.
        let mut response = Response::builder();
        if !head {
            response = response.header("content-length", body.len());
        }
        response
            .header("content-type", "text/html; charset=utf-8")
            .header("cache-control", "no-store")
            .header("x-content-type-options", "nosniff")
            .header("referrer-policy", "no-referrer")
            .header("content-security-policy",
                "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")
    } else {
        Response::builder().status(404)
    };
    stream
        .send_response(response.body(()).map_err(io::Error::other)?)
        .await
        .map_err(io::Error::other)?;
    if let Some(Page { body, head: false }) = page {
        stream.send_data(body).await.map_err(io::Error::other)?;
    }
    stream.finish().await.map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_resource_is_bounded_and_rejects_credentials_and_other_authorities() {
        for html in ["".to_string(), "  ".into(), "a".repeat(65537)] {
            assert!(Site::new("localhost", 443, html).is_err());
        }
        let site = Site::new("localhost", 443, "x".repeat(65536)).unwrap();
        let uri = "https://LOCALHOST/";
        assert!(public_request(&Request::get(uri).body(()).unwrap(), &site));
        assert!(public_request(
            &Request::head("https://localhost:443/index.html")
                .body(())
                .unwrap(),
            &site
        ));
        let v6 = Site::new("::1", 8445, "ok".into()).unwrap();
        assert!(public_request(
            &Request::get("https://[::1]:8445/").body(()).unwrap(),
            &v6
        ));
        assert!(!public_request(
            &Request::get("https://[::1]/").body(()).unwrap(),
            &v6
        ));
        for url in [
            "https://localhost/auth",
            "https://localhost/_bifrost/api/config",
            "https://localhost/%2e%2e",
            "https://localhost/?x=1",
            "http://localhost/",
            "https://user@localhost/",
            "https://localhost:444/",
            "https://localhost:99999/",
            "https://localhost:bad/",
            "https://other/",
        ] {
            assert!(
                !public_request(&Request::get(url).body(()).unwrap(), &site),
                "{url}"
            );
        }
        for key in [
            "authorization",
            "proxy-authorization",
            "x-api-key",
            "x-bifrost-csrf",
            "hysteria-auth",
            "Hysteria-CC-RX",
            "cookie",
        ] {
            assert!(!public_request(
                &Request::get(uri).header(key, "private").body(()).unwrap(),
                &site
            ));
        }
        assert!(!public_request(
            &Request::post(uri).body(()).unwrap(),
            &site
        ));
    }
}

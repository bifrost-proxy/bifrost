//! Blocking Admin API transport. Always connect directly and keep non-success
//! responses available to callers that decode the server's JSON diagnostics.
use std::{io::Read, time::Duration};
use ureq::http;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("HTTP {0}")]
    Status(u16, Response),
    #[error(transparent)]
    Transport(#[from] ureq::Error),
}

pub struct AgentBuilder(ureq::config::ConfigBuilder<ureq::typestate::AgentScope>);

impl Default for AgentBuilder {
    fn default() -> Self {
        Self(
            ureq::Agent::config_builder()
                .proxy(None)
                .http_status_as_error(false),
        )
    }
}

impl AgentBuilder {
    pub fn timeout(self, duration: Duration) -> Self {
        Self(self.0.timeout_global(Some(duration)))
    }

    pub fn timeout_connect(self, duration: Duration) -> Self {
        Self(self.0.timeout_connect(Some(duration)))
    }

    pub fn timeout_read(self, duration: Duration) -> Self {
        Self(self.0.timeout_per_read(Some(duration)))
    }

    pub fn redirects(self, count: u32) -> Self {
        Self(self.0.max_redirects(count))
    }

    pub fn build(self) -> Agent {
        Agent(self.0.build().into())
    }
}

#[derive(Clone)]
pub struct Agent(ureq::Agent);

impl Agent {
    pub fn request(&self, method: &str, url: &str) -> Request {
        Request(
            self.0.clone(),
            http::Request::builder().method(method).uri(url),
        )
    }

    pub fn get(&self, url: &str) -> Request {
        self.request("GET", url)
    }

    pub fn put(&self, url: &str) -> Request {
        self.request("PUT", url)
    }

    pub fn delete(&self, url: &str) -> Request {
        self.request("DELETE", url)
    }
    pub fn post(&self, url: &str) -> Request {
        self.request("POST", url)
    }
}

pub struct Request(ureq::Agent, http::request::Builder);

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.1.headers_ref()?.get(name)?.to_str().ok()
    }

    pub fn set(self, name: &str, value: &str) -> Self {
        Self(self.0, self.1.header(name, value))
    }

    fn run(self, body: impl ureq::AsSendBody) -> Result<Response, Error> {
        let request = self.1.body(body).map_err(ureq::Error::from)?;
        let response = Response(Box::new(self.0.run(request)?));
        match response.status() {
            status @ 400..=599 => Err(Error::Status(status, response)),
            _ => Ok(response),
        }
    }

    pub fn call(self) -> Result<Response, Error> {
        // With (), ureq 3 frames even an empty PUT as chunked. A server
        // replying at the end of the headers may reset the connection while
        // the terminating chunk is in flight. Declare the known zero length.
        match self.1.method_ref() {
            Some(&http::Method::POST | &http::Method::PUT | &http::Method::PATCH) => {
                self.send_bytes(b"")
            }
            _ => self.run(()),
        }
    }

    pub fn send_string(self, body: &str) -> Result<Response, Error> {
        self.run(body)
    }

    pub fn send_bytes(self, body: &[u8]) -> Result<Response, Error> {
        self.run(body)
    }

    pub fn send_json(self, body: impl serde::Serialize) -> Result<Response, Error> {
        let data = serde_json::to_vec(&body).map_err(ureq::Error::from)?;
        if self
            .1
            .headers_ref()
            .is_some_and(|headers| headers.contains_key(http::header::CONTENT_TYPE))
        {
            self.run(data)
        } else {
            self.set("content-type", "application/json").run(data)
        }
    }
}

#[derive(Debug)]
pub struct Response(Box<http::Response<ureq::Body>>);

impl Response {
    pub fn status(&self) -> u16 {
        self.0.status().as_u16()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.0.headers().get(name)?.to_str().ok()
    }

    pub fn into_reader(self) -> impl Read + Send + 'static {
        self.0.into_body().into_reader()
    }

    pub fn into_string(self) -> std::io::Result<String> {
        self.0
            .into_body()
            .into_with_config()
            .limit(10 * 1024 * 1024)
            .read_to_string()
            .map_err(std::io::Error::other)
    }

    pub fn into_json<T: serde::de::DeserializeOwned>(self) -> std::io::Result<T> {
        serde_json::from_reader(self.into_reader()).map_err(std::io::Error::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn direct_requests_preserve_verbs_bodies_and_error_diagnostics() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/admin?q=test", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for (method, body, status) in [
                ("GET", "", "200 OK"),
                ("DELETE", "", "403 Forbidden"),
                ("POST", r#"{"key":1}"#, "200 OK"),
                ("PUT", "hello", "200 OK"),
                ("PATCH", "abc", "200 OK"),
                ("POST", "null", "200 OK"),
                ("POST", "", "200 OK"),
                ("PUT", "", "200 OK"),
                ("PATCH", "", "200 OK"),
            ] {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                }
                assert!(headers.starts_with(&format!("{method} /admin?q=test HTTP/1.1\r\n")));
                if body.is_empty() {
                    let headers = headers.to_ascii_lowercase();
                    assert!(!headers.contains("transfer-encoding:"));
                    if matches!(method, "POST" | "PUT" | "PATCH") {
                        assert!(headers.contains("\r\ncontent-length: 0\r\n"));
                    }
                } else if method == "POST" {
                    let headers = headers.to_ascii_lowercase();
                    assert_eq!(headers.matches("content-type:").count(), 1);
                    assert!(headers.contains(if body == "null" {
                        "application/problem+json"
                    } else {
                        "application/json"
                    }));
                }
                let mut received = vec![0; body.len()];
                reader.read_exact(&mut received).unwrap();
                assert_eq!(received, body.as_bytes());
                write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: 7\r\nConnection: close\r\nX-Test: yes\r\n\r\n{{\"a\":1}}").unwrap();
            }
        });
        let agent = AgentBuilder::default()
            .timeout(Duration::from_secs(5))
            .timeout_connect(Duration::from_secs(2))
            .timeout_read(Duration::from_secs(2))
            .redirects(0)
            .build();
        let response = agent.get(&url).call().unwrap();
        assert_eq!(response.header("X-Test"), Some("yes"));
        assert_eq!(response.header("Missing"), None);
        assert_eq!(response.into_json::<serde_json::Value>().unwrap()["a"], 1);
        let Error::Status(403, response) = agent.delete(&url).call().unwrap_err() else {
            panic!("expected HTTP status with body")
        };
        assert_eq!(response.into_string().unwrap(), r#"{"a":1}"#);
        assert_eq!(
            agent
                .post(&url)
                .send_json(serde_json::json!({"key":1}))
                .unwrap()
                .status(),
            200
        );
        assert_eq!(agent.put(&url).send_string("hello").unwrap().status(), 200);
        assert_eq!(
            agent
                .request("PATCH", &url)
                .send_bytes(b"abc")
                .unwrap()
                .status(),
            200
        );
        let request = agent
            .post(&url)
            .set("Content-Type", "application/problem+json");
        assert_eq!(
            request.header("Content-Type"),
            Some("application/problem+json")
        );
        assert_eq!(request.send_json(()).unwrap().status(), 200);
        for method in ["POST", "PUT", "PATCH"] {
            assert_eq!(agent.request(method, &url).call().unwrap().status(), 200);
        }
        server.join().unwrap();
        assert!(matches!(
            agent.get("http://").call(),
            Err(Error::Transport(_))
        ));
    }
}

use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_proxy::vpn_egress::ech;
use serde_json::Value;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Default)]
pub(crate) struct Source {
    query: Option<String>,
    config: Arc<OnceLock<ech::Config>>,
}
impl Source {
    pub(super) fn parse(tls: &Value, name: &str) -> Option<Self> {
        let Some(value) = tls.get("ech") else {
            return Some(Self::default());
        };
        if !value
            .as_object()?
            .keys()
            .all(|k| matches!(k.as_str(), "enabled" | "config" | "query_server_name"))
        {
            return None;
        }
        if !value.get("enabled")?.as_bool()? {
            return (value.as_object()?.len() == 1).then(Self::default);
        }
        let domain = |s: &str| profile::valid_host(s) && s.parse::<std::net::IpAddr>().is_err();
        if !domain(name) {
            return None;
        }
        let mut source = Self::default();
        if let Some(pem) = value.get("config") {
            if value.get("query_server_name").is_some() {
                return None;
            }
            let text = match pem {
                Value::String(v) => v.to_owned(),
                Value::Array(lines) => lines
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()?
                    .join("\n"),
                _ => return None,
            };
            let body = text
                .trim()
                .strip_prefix("-----BEGIN ECH CONFIGS-----")?
                .strip_suffix("-----END ECH CONFIGS-----")?;
            let bytes = STANDARD
                .decode(body.split_ascii_whitespace().collect::<String>())
                .ok()?;
            source.config.set(ech::Config::parse(&bytes).ok()?).ok()?;
        } else {
            let q = match value.get("query_server_name") {
                None => name,
                Some(q) => q.as_str()?,
            };
            if !domain(q) {
                return None;
            }
            source.query = Some(q.into());
        }
        Some(source)
    }
    pub(crate) async fn prepare(&self) -> io::Result<()> {
        if let Some(name) = &self.query {
            if self.config.get().is_none() {
                let _ = self.config.set(ech::discover(name).await?);
            }
        }
        Ok(())
    }
    pub(crate) fn inherit(&self, previous: &Self) -> io::Result<()> {
        if self.query.is_some() {
            if previous.query != self.query {
                return Err(invalid("A changed ECH query needs a fresh connection"));
            }
            let _ = self.config.set(
                previous
                    .get()?
                    .ok_or_else(|| invalid("Missing ECH state"))?,
            );
        }
        Ok(())
    }
    pub(crate) fn get(&self) -> io::Result<Option<ech::Config>> {
        let c = self.config.get().cloned();
        if self.query.is_some() && c.is_none() {
            return Err(invalid("ECH lookup required before routing"));
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const CONFIG: &str = "-----BEGIN ECH CONFIGS-----
AEb+DQBCAAAgACAKBd3IWxN8r8tM7M84drdS0l5+DD2oMWxNFwZzWIGkYAAMAAEA
AQABAAIAAQADAAtwdWJsaWMudGVzdAAA
-----END ECH CONFIGS-----";

    #[tokio::test]
    async fn ech_source_validates_and_reuses_only_the_same_lookup() {
        let parse = |v: Value| Source::parse(&json!({"ech":v}), "private.test");
        let invalid_lookup = Source {
            query: Some("x".repeat(256)),
            ..Default::default()
        };
        assert!(invalid_lookup.prepare().await.is_err());
        assert!(invalid_lookup.get().is_err());
        let disabled = parse(json!({"enabled":false})).unwrap();
        assert!(disabled.get().unwrap().is_none());
        for v in [
            json!({"enabled":true,"config":CONFIG}),
            json!({"enabled":true,"config":CONFIG.lines().collect::<Vec<_>>()}),
        ] {
            let s = parse(v).unwrap();
            s.prepare().await.unwrap();
            assert!(s.get().unwrap().is_some());
            let auto = parse(json!({"enabled":true})).unwrap();
            assert!(auto.get().is_err());
            assert!(auto.inherit(&s).is_err());
            auto.config.set(s.get().unwrap().unwrap()).unwrap();
            let next = parse(json!({"enabled":true,"query_server_name":"private.test"})).unwrap();
            next.inherit(&auto).unwrap();
            next.prepare().await.unwrap();
            assert!(next.get().unwrap().is_some());
        }
        for v in [
            json!({"enabled":true,"query_server_name":"127.0.0.1"}),
            json!({"enabled":true,"config":"bogus"}),
            json!({"enabled":true,"config":false}),
            json!({"enabled":true,"config":CONFIG,"query_server_name":"public.test"}),
            json!({"enabled":false,"other":true}),
            json!({"config":[]}),
        ] {
            assert!(parse(v).is_none());
        }
        assert!(Source::parse(&json!({"ech":{"enabled":true}}), "127.0.0.1").is_none());
    }
}

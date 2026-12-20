//! Shared grammar for DNS rule validation and the network resolver.
use crate::{BifrostError, Result};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DnsServerType {
    Standard { addr: SocketAddr },
    Tcp { addr: SocketAddr },
    DoT { addr: SocketAddr, hostname: String },
    DoH { url: String },
    Quic { addr: SocketAddr, hostname: String },
    H3 { url: String },
}
fn address(input: &str, port: u16) -> Result<SocketAddr> {
    let addr = input
        .parse::<SocketAddr>()
        .or_else(|_| input.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, port)))
        .map_err(|_| {
            BifrostError::Config("DNS requires an IP address with optional port".into())
        })?;
    if addr.port() == 0 {
        return Err(BifrostError::Config("DNS port must be positive".into()));
    }
    Ok(addr)
}

impl DnsServerType {
    pub fn parse(server: &str) -> Result<Self> {
        let (kind, value) = server.split_once("://").unwrap_or(("udp", server));
        match kind {
            "udp" => Ok(Self::Standard {
                addr: address(value, 53)?,
            }),
            "tcp" => Ok(Self::Tcp {
                addr: address(value, 53)?,
            }),
            "tls" | "quic" => {
                let (endpoint, name) = value
                    .split_once("?name=")
                    .map_or((value, None), |(a, b)| (a, Some(b)));
                let addr = address(endpoint, 853).map_err(|_| {
                    BifrostError::Config("DoT requires IP address and optional port".into())
                })?;
                let hostname = name
                    .map(str::to_owned)
                    .unwrap_or_else(|| addr.ip().to_string());
                if !valid_name(&hostname) && hostname.parse::<IpAddr>().is_err() {
                    return Err(BifrostError::Config("Invalid resolver name".into()));
                }
                Ok(if kind == "tls" {
                    Self::DoT { addr, hostname }
                } else {
                    Self::Quic { addr, hostname }
                })
            }
            "https" | "h3" => {
                let url = format!("https://{value}");
                Self::https_params(&url)?;
                Ok(if kind == "https" {
                    Self::DoH { url }
                } else {
                    Self::H3 { url }
                })
            }
            _ => Err(BifrostError::Config("Unsupported DNS transport".into())),
        }
    }

    /// A named resolver must not depend on the OS resolver to bootstrap itself.
    pub fn https_target(url: &str) -> Result<(String, SocketAddr, String)> {
        let (name, port, path, ip) = Self::https_params(url)?;
        let ip = ip.ok_or_else(|| {
            BifrostError::Config(
                "Named DoH endpoints require ?ip=<bootstrap IP> to avoid local DNS".into(),
            )
        })?;
        Ok((name, SocketAddr::new(ip, port), path))
    }

    pub fn validate(server: &str) -> Result<()> {
        match Self::parse(server)? {
            Self::DoH { url } | Self::H3 { url } => Self::https_target(&url).map(|_| ()),
            _ => Ok(()),
        }
    }

    /// A named HTTPS resolver can carry an out-of-band bootstrap address.
    pub fn https_params(url: &str) -> Result<(String, u16, String, Option<IpAddr>)> {
        let bad = || BifrostError::Config("Invalid DNS HTTPS endpoint".into());
        let url = url::Url::parse(url).map_err(|_| bad())?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.port() == Some(0)
        {
            return Err(bad());
        }
        let host = url
            .host_str()
            .ok_or_else(bad)?
            .trim_matches(['[', ']'])
            .to_string();
        let ip = host.parse::<IpAddr>().ok();
        let bootstrap = match url.query() {
            Some(q) if ip.is_none() => Some(
                q.strip_prefix("ip=")
                    .ok_or_else(bad)?
                    .parse()
                    .map_err(|_| bad())?,
            ),
            Some(_) => return Err(bad()),
            None => ip,
        };
        let path = if url.path() == "/" {
            "/dns-query"
        } else {
            url.path()
        };
        Ok((host, url.port().unwrap_or(443), path.to_string(), bootstrap))
    }
}
fn valid_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dns_transports_have_explicit_bootstrap_and_valid_ports() {
        for input in [
            "tcp://[::1]:5353",
            "udp://127.0.0.1",
            "::1",
            "tls://127.0.0.1?name=example.test",
            "quic://[::1]:8853",
            "h3://[::1]:8853/dns-query",
            "https://dns.test/dns-query?ip=::1",
        ] {
            DnsServerType::parse(input).unwrap();
        }
        for input in [
            "tcp://host",
            "127.0.0.1:0",
            "127.0.0.1:99999",
            "tls://127.0.0.1?name=",
            "https://host:0",
            "https://user@host",
            "https://host?ip=no",
            "https://127.0.0.1?ip=::1",
            "http://host",
        ] {
            assert!(DnsServerType::parse(input).is_err(), "{input}");
        }
        assert_eq!(
            DnsServerType::https_params("https://dns.test:8443?ip=127.0.0.1").unwrap(),
            (
                "dns.test".into(),
                8443,
                "/dns-query".into(),
                Some("127.0.0.1".parse().unwrap())
            )
        );
    }
}

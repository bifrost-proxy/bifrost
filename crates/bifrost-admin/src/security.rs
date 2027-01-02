pub use bifrost_core::{is_cert_public_request, is_valid_admin_request, AdminSecurityConfig};

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::Request;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn create_request(uri: &str, host: Option<&str>) -> Request<()> {
        let mut builder = Request::builder().uri(uri);
        if let Some(h) = host {
            builder = builder.header("Host", h);
        }
        builder.body(()).unwrap()
    }

    #[test]
    fn test_valid_admin_request() {
        let config = AdminSecurityConfig::new(9900);
        let peer_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 12345);
        let req = create_request("/_bifrost/api/rules", Some("127.0.0.1:9900"));
        assert!(is_valid_admin_request(&req, peer_addr, &config, false));
    }

    #[test]
    fn test_reject_non_loopback() {
        let config = AdminSecurityConfig::new(9900);
        let peer_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)), 12345);
        let req = create_request("/_bifrost/api/rules", Some("127.0.0.1:9900"));
        assert!(!is_valid_admin_request(&req, peer_addr, &config, false));
        assert!(is_valid_admin_request(&req, peer_addr, &config, true));
    }

    #[test]
    fn test_reject_proxy_request() {
        let config = AdminSecurityConfig::new(9900);
        let peer_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 12345);
        let req = create_request(
            "http://127.0.0.1:9900/_bifrost/api/rules",
            Some("127.0.0.1:9900"),
        );
        assert!(!is_valid_admin_request(&req, peer_addr, &config, false));
        assert!(!is_valid_admin_request(&req, peer_addr, &config, true));
    }

    #[test]
    fn test_accept_public_paths() {
        for uri in [
            "http://127.0.0.1:9900/_bifrost/public/cert",
            "http://127.0.0.1:9900/_bifrost/public/mobile/ios-profile.mobileconfig",
            "http://127.0.0.1:9900/_bifrost/public/proxy/qrcode?ip=192.168.1.2",
            "http://127.0.0.1:9900/_bifrost/public/trust-probe/00000000-0000-0000-0000-000000000000?t=token",
            "http://127.0.0.1:9900/_bifrost/tp",
        ] {
            let req = create_request(uri, Some("127.0.0.1:9900"));
            assert!(is_cert_public_request(&req), "expected public: {uri}");
        }
    }

    #[test]
    fn test_reject_wrong_or_missing_host_and_wrong_path() {
        let config = AdminSecurityConfig::new(9900);
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 12345);
        let remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 25)), 12345);
        assert!(!is_valid_admin_request(
            &create_request("/_bifrost/api/rules", Some("evil.com:9900")),
            loopback,
            &config,
            true,
        ));
        assert!(is_valid_admin_request(
            &create_request("/_bifrost/api/rules", Some("admin.internal:9900")),
            remote,
            &config,
            true,
        ));
        assert!(!is_valid_admin_request(
            &create_request("/_bifrost/api/rules", None),
            loopback,
            &config,
            true,
        ));
        assert!(is_valid_admin_request(
            &create_request("/_bifrost/api/rules", Some("localhost:9900")),
            loopback,
            &config,
            false,
        ));
        assert!(!is_valid_admin_request(
            &create_request("/api/rules", Some("127.0.0.1:9900")),
            loopback,
            &config,
            true,
        ));
    }
}

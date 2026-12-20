use bifrost_proxy::VpnProfile;
use bifrost_storage::{ListenerMode, VpnConfig};
use std::{net::IpAddr, path::Path};

#[derive(Debug, Clone, Default, clap::Args)]
pub struct ListenerArgs {
    /// Start authenticated HTTPS, Shadowsocks, Trojan, Hysteria 2, TUIC and WireGuard listeners
    #[arg(long)]
    pub vpn: bool,
    /// Start the HTTPS proxy (saved port, initially 8443)
    #[arg(
        long, num_args = 0..=1, value_parser = clap::value_parser!(u16).range(1..),
        value_name = "PORT"
    )]
    pub https: Option<Option<u16>>,
    /// Bind managed listeners (initially 0.0.0.0). The main listener defaults to loopback
    #[arg(long)]
    pub vpn_bind: Option<IpAddr>,
    /// Server name on listener certificates (initially bifrost.local)
    #[arg(long)]
    pub vpn_name: Option<String>,
    #[arg(long, visible_alias = "shadowsocks-port", requires = "vpn", value_parser = clap::value_parser!(u16).range(1..))]
    pub ss_port: Option<u16>,
    #[arg(long, requires = "vpn", value_parser = clap::value_parser!(u16).range(1..))]
    pub trojan_port: Option<u16>,
    #[arg(long, requires = "vpn", value_parser = clap::value_parser!(u16).range(1..))]
    pub hysteria2_port: Option<u16>,
    #[arg(long, requires = "vpn", value_parser = clap::value_parser!(u16).range(1..))]
    pub tuic_port: Option<u16>,
    #[arg(long, requires = "vpn", value_parser = clap::value_parser!(u16).range(1..))]
    pub wireguard_port: Option<u16>,
}

impl ListenerArgs {
    pub fn enabled(&self) -> bool {
        self.vpn || self.https.is_some()
    }
    pub fn profile(
        self,
        dir: &Path,
        stored: Option<VpnConfig>,
    ) -> bifrost_core::Result<Option<VpnProfile>> {
        if !self.enabled() {
            if self.vpn_bind.is_some() || self.vpn_name.is_some() {
                return Err(bifrost_core::BifrostError::Config(
                    "Use --vpn-bind/--vpn-name with --vpn or --https".into(),
                ));
            }
            return Ok(None);
        }
        let mut cfg = stored.unwrap_or_default();
        cfg.bind = self.vpn_bind.unwrap_or(cfg.bind);
        cfg.server_name = self.vpn_name.unwrap_or(cfg.server_name);
        let ports = &mut cfg.ports;
        ports.https_port = self.https.flatten().unwrap_or(ports.https_port);
        ports.ss_port = self.ss_port.unwrap_or(ports.ss_port);
        ports.trojan_port = self.trojan_port.unwrap_or(ports.trojan_port);
        ports.hysteria2_port = self.hysteria2_port.unwrap_or(ports.hysteria2_port);
        ports.tuic_port = self.tuic_port.unwrap_or(ports.tuic_port);
        ports.wireguard_port = self.wireguard_port.unwrap_or(ports.wireguard_port);
        let mode = if self.vpn {
            ListenerMode::Vpn
        } else {
            ListenerMode::Https
        };
        VpnProfile::new(dir, mode, cfg).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[derive(Parser)]
    struct Options {
        #[command(flatten)]
        args: ListenerArgs,
    }
    #[test]
    fn listener_options() {
        let tmp = tempfile::tempdir().unwrap();
        let parse = |args: &str| Options::try_parse_from(args.split_whitespace()).map(|o| o.args);
        for args in [
            "start --ss-port 1",
            "start --https 0",
            "start --https 65536",
        ] {
            assert!(parse(args).is_err())
        }
        assert!(parse("start")
            .unwrap()
            .profile(tmp.path(), None)
            .unwrap()
            .is_none());
        assert!(parse("start --vpn-bind ::1")
            .unwrap()
            .profile(tmp.path(), None)
            .is_err());
        let all = concat!(
            "start --vpn --https 8888 --ss-port 8488 --trojan-port 8890 ",
            "--hysteria2-port 8891 --tuic-port 8892 --wireguard-port 8893 ",
            "--vpn-name test.local --vpn-bind 127.0.0.1"
        );
        for args in ["start --https", all] {
            let a = parse(args).unwrap();
            let vpn = a.vpn;
            let profile = a.profile(tmp.path(), None).unwrap().unwrap();
            assert_eq!(profile.mode == ListenerMode::Vpn, vpn);
            assert!(profile.proxy_auth().enabled);
        }
    }
}

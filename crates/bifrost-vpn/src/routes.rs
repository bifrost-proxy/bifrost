//! Only add routes tied to our ephemeral adapter. Never replace a default.
use super::*;
mod strict;
use socket2::Socket;
use std::{
    env::consts::OS,
    net::{IpAddr, SocketAddr},
    process::Command as Process,
};

pub fn uplink(dst: SocketAddr) -> io::Result<u32> {
    let socket = std::net::UdpSocket::bind(if dst.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    socket.connect(dst)?;
    let source = socket.local_addr()?.ip();
    getifaddrs::getifaddrs()?
        .find_map(|v| {
            (v.address.ip_addr() == Some(source))
                .then_some(v.index)
                .flatten()
        })
        .filter(|i| *i != 0)
        .ok_or_else(|| invalid("Cannot determine uplink"))
}
#[cfg(not(windows))]
pub fn bind(socket: &Socket, index: u32, v6: bool) -> io::Result<()> {
    let index = std::num::NonZeroU32::new(index).ok_or_else(|| invalid("Missing interface"))?;
    if v6 {
        socket.bind_device_by_index_v6(Some(index))
    } else {
        socket.bind_device_by_index_v4(Some(index))
    }
}
#[cfg(windows)]
pub fn bind(socket: &Socket, index: u32, v6: bool) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        setsockopt, WSAGetLastError, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, IP_UNICAST_IF,
        SOCKET_ERROR,
    };
    let (level, opt, value) = if v6 {
        (IPPROTO_IPV6, IPV6_UNICAST_IF, index)
    } else {
        (IPPROTO_IP, IP_UNICAST_IF, index.to_be())
    };
    // SAFETY: the socket and a four-byte interface index live throughout setsockopt.
    if unsafe {
        setsockopt(
            socket.as_raw_socket() as _,
            level,
            opt,
            (&value as *const u32).cast(),
            4,
        )
    } == SOCKET_ERROR
    {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    Ok(())
}
pub fn pin_udp(s: &std::net::UdpSocket, index: u32) -> io::Result<()> {
    bind(&socket2::SockRef::from(s), index, s.local_addr()?.is_ipv6())
}
const NETWORKS: [&str; 4] = ["0.0.0.0/1", "128.0.0.0/1", "::/1", "8000::/1"];
pub(crate) fn change(dev: &str, net: &str, add: bool) -> io::Result<()> {
    let (program, args) = command(OS, dev, net, add);
    run_route(Process::new(program).args(args), OS, dev, net, add)
}

fn run_route(cmd: &mut Process, os: &str, dev: &str, net: &str, add: bool) -> io::Result<()> {
    let output = cmd.output()?;
    // Darwin route(8) can exit zero after a routing socket write error.
    if !output.status.success() || (os == "macos" && !output.stderr.is_empty()) {
        let action = if add { "add" } else { "delete" };
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "Cannot {action} route {net} on {dev} ({})",
            if diagnostic.is_empty() {
                output.status.to_string()
            } else {
                diagnostic.trim().to_owned()
            }
        )));
    }
    Ok(())
}

fn command<'a>(os: &str, dev: &'a str, net: &'a str, add: bool) -> (&'static str, Vec<&'a str>) {
    let action = if add { "add" } else { "delete" };
    let v6 = net.contains(':');
    if os == "macos" {
        (
            "/sbin/route",
            vec![
                "-n",
                action,
                if v6 { "-inet6" } else { "-inet" },
                "-net",
                net,
                "-interface",
                dev,
            ],
        )
    } else if os == "windows" {
        (
            r"C:\Windows\System32\netsh.exe",
            vec![
                "interface",
                if v6 { "ipv6" } else { "ipv4" },
                action,
                "route",
                net,
                dev,
                "store=active",
            ],
        )
    } else {
        (
            if Path::new("/usr/sbin/ip").exists() {
                "/usr/sbin/ip"
            } else {
                "/sbin/ip"
            },
            vec![
                if v6 { "-6" } else { "-4" },
                "route",
                if add { "add" } else { "del" },
                net,
                "dev",
                dev,
            ],
        )
    }
}
pub struct Routes {
    _strict: Option<strict::Guard>,
    dev: String,
    installed: Vec<String>,
    apply: fn(&str, &str, bool) -> io::Result<()>,
}
impl Routes {
    pub fn install(
        dev: String,
        plan: Option<&crate::policy::adapters::Adapter>,
        apply: fn(&str, &str, bool) -> io::Result<()>,
    ) -> io::Result<Self> {
        let networks = match plan {
            Some(a) => a.routes.iter().map(ToString::to_string).collect(),
            None => NETWORKS.map(String::from).to_vec(),
        };
        let guard = strict::install(&dev, plan)?;
        let mut routes = Self::with(dev, networks, apply)?;
        routes._strict = guard;
        Ok(routes)
    }
    pub(super) fn with(
        dev: String,
        networks: Vec<String>,
        apply: fn(&str, &str, bool) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut guard = Self {
            _strict: None,
            dev,
            installed: vec![],
            apply,
        };
        for net in networks {
            apply(&guard.dev, &net, true)?;
            guard.installed.push(net);
        }
        Ok(guard)
    }
}
impl Drop for Routes {
    fn drop(&mut self) {
        for net in self.installed.iter().rev() {
            if let Err(e) = (self.apply)(&self.dev, net, false) {
                eprintln!("{e}")
            }
        }
    }
}

pub struct Split(Vec<(IpAddr, IpAddr)>);
impl Split {
    pub fn new(smart: bool, extra: Vec<ipnet::IpNet>) -> io::Result<Self> {
        if !smart && !extra.is_empty() {
            return Err(invalid("--direct requires smart mode"));
        }
        let mut ranges = Vec::new();
        if smart {
            let nets = include_str!("../data/cn.txt")
                .lines()
                .chain(["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7"])
                .map(str::parse)
                .collect::<Result<Vec<ipnet::IpNet>, _>>()
                .map_err(io::Error::other)?;
            let mut all = nets;
            all.extend(extra);
            for net in ipnet::IpNet::aggregate(&all) {
                ranges.push((net.network(), net.broadcast()))
            }
            ranges.sort_unstable();
        }
        Ok(Self(ranges))
    }
    pub fn direct(&self, dst: IpAddr) -> bool {
        let i = self.0.partition_point(|(first, _)| *first <= dst);
        i > 0 && dst <= self.0[i - 1].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn windows_pinned_udp_loopback() {
        use std::net::UdpSocket;
        for local in ["127.0.0.1:0", "[::1]:0"] {
            let receiver = UdpSocket::bind(local).unwrap();
            receiver
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let dst = receiver.local_addr().unwrap();
            let sender = UdpSocket::bind(local).unwrap();
            pin_udp(&sender, uplink(dst).unwrap()).unwrap();
            sender.send_to(b"pinned", dst).unwrap();
            let mut buf = [0; 32];
            let (size, source) = receiver.recv_from(&mut buf).unwrap();
            assert_eq!(source, sender.local_addr().unwrap());
            assert_eq!(&buf[..size], b"pinned");
        }
    }

    #[test]
    fn route_spawn_failure_is_propagated_without_running_a_command() {
        // An embedded NUL fails process creation before the routing tool starts.
        let error = change("invalid\0tun", "::/1", true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn darwin_route_socket_error_overrides_zero_exit_status() {
        let run = |script: &str, os: &str, add| {
            run_route(
                Process::new("/bin/sh").args(["-c", script]),
                os,
                "utun8",
                "::/1",
                add,
            )
        };
        let warning = "echo 'route: writing to routing socket: Network is unreachable' >&2";
        let error = run(warning, "macos", true).unwrap_err().to_string();
        assert!(error.contains("add route ::/1 on utun8") && error.contains("unreachable"));
        assert!(run("exit 1", "macos", false)
            .unwrap_err()
            .to_string()
            .contains("delete route"));
        run("exit 0", "macos", true).unwrap();
        run(warning, "linux", true).unwrap();
        assert!(run("exit 1", "linux", true).is_err());
    }

    #[test]
    fn route_commands_are_interface_scoped_and_reversible() {
        for net in NETWORKS {
            let ipv6 = net.contains(':');
            for add in [true, false] {
                let verb = if add { "add" } else { "delete" };
                let (program, args) = command("macos", "utun8", net, add);
                assert_eq!(program, "/sbin/route");
                assert_eq!(
                    args,
                    [
                        "-n",
                        verb,
                        if ipv6 { "-inet6" } else { "-inet" },
                        "-net",
                        net,
                        "-interface",
                        "utun8"
                    ]
                );
                let (program, args) = command("windows", "Local Tunnel", net, add);
                assert_eq!(program, r"C:\Windows\System32\netsh.exe");
                assert_eq!(
                    args,
                    [
                        "interface",
                        if ipv6 { "ipv6" } else { "ipv4" },
                        verb,
                        "route",
                        net,
                        "Local Tunnel",
                        "store=active"
                    ]
                );
                let (program, args) = command("linux", "tun8", net, add);
                assert!(program.ends_with("/sbin/ip"));
                assert_eq!(
                    args,
                    [
                        if ipv6 { "-6" } else { "-4" },
                        "route",
                        if add { "add" } else { "del" },
                        net,
                        "dev",
                        "tun8"
                    ]
                );
            }
        }
    }

    #[test]
    fn split_default_and_rollback() {
        static EVENTS: std::sync::Mutex<Vec<(String, bool)>> = std::sync::Mutex::new(vec![]);
        let r = Routes::with(
            "mock".into(),
            NETWORKS.map(String::from).to_vec(),
            |_, net, add| {
                EVENTS.lock().unwrap().push((net.into(), add));
                if net == "::/1" {
                    Err(invalid("conflict"))
                } else {
                    Ok(())
                }
            },
        );
        assert!(r.is_err());
        assert_eq!(
            *EVENTS.lock().unwrap(),
            vec![
                (NETWORKS[0].into(), true),
                (NETWORKS[1].into(), true),
                (NETWORKS[2].into(), true),
                (NETWORKS[1].into(), false),
                (NETWORKS[0].into(), false)
            ]
        );
        let custom = "192.0.2.0/24".parse().unwrap();
        assert!(Split::new(false, vec![custom]).is_err());
        let s = Split::new(true, vec![custom]).unwrap();
        for ip in ["223.5.5.5", "192.0.2.1", "192.168.10.1", "fd00::2"] {
            assert!(s.direct(ip.parse().unwrap()))
        }
        assert!(!s.direct("8.8.8.8".parse().unwrap()));
        assert!(!Split::new(false, vec![])
            .unwrap()
            .direct("223.5.5.5".parse().unwrap()))
    }
}

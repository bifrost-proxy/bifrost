//! Client-side bridge for the current Mac. No gateway admin rights, mDNS
//! forwarding, or system resolver changes. Never publish to a LAN interface.
use super::{Config, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    process::{Child, Command, Stdio},
    time::Duration,
};

type Endpoint = (Ipv4Addr, u16);

fn service_type(name: &str, transport: &str) -> Result<String> {
    if !matches!(transport, "tcp" | "udp")
        || !(1..=15).contains(&name.len())
        || !name.starts_with(|c: char| c.is_ascii_lowercase())
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(Config(
            "Use a DNS-SD service label such as http or sill (1–15 characters)".into(),
        ));
    }
    Ok(format!("_{name}._{transport}"))
}

fn resolve(
    ty: &str,
    mut lookup: impl FnMut(&str, &str) -> Result<String>,
) -> Result<BTreeSet<Endpoint>> {
    let mut endpoints = BTreeSet::new();
    let entries = lookup(&format!("{ty}.services.bifrost.internal."), "SRV")?;
    for entry in entries.lines().take(4) {
        let parts: Vec<_> = entry.split_ascii_whitespace().collect();
        let ["0", "0", port, target] = parts.as_slice() else {
            continue;
        };
        let Some(port) = port.parse::<u16>().ok().filter(|p| *p != 0) else {
            continue;
        };
        let Some(id) = target
            .strip_prefix("device-")
            .and_then(|s| s.strip_suffix(".bifrost.internal."))
        else {
            continue;
        };
        if !uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id) {
            continue;
        }
        let answer = lookup(target, "A")?;
        if let Ok(ip) = answer.trim().parse::<Ipv4Addr>() {
            let [a, b, c, d] = ip.octets();
            if (a, b, c) == (10, 77, 0) && (2..=254).contains(&d) {
                endpoints.insert((ip, port));
            }
        }
    }
    Ok(endpoints)
}

fn output(tool: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(tool)
        .env_clear()
        .env("HOME", "/var/empty")
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(Config(format!("Private discovery command failed: {tool}")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn tunnel(route: &str) -> Result<&str> {
    route
        .lines()
        .find_map(|line| line.trim().strip_prefix("interface: utun"))
        .filter(|n| n.parse::<u32>().is_ok())
        .ok_or_else(|| Config("An active private utun route is required".into()))
}

struct Registration(Child);
impl Drop for Registration {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn registration(ty: &str, (ip, port): Endpoint) -> Command {
    let host = format!(
        "bifrost-{}-{port}-{}.local.",
        ip.octets()[3],
        ty.replace(['.', '_'], "")
    );
    let mut cmd = Command::new("/usr/bin/dns-sd");
    // The child also expires independently if the parent is killed.
    cmd.args([
        "-lo",
        "-t",
        "30",
        "-P",
        &format!("Bifrost {ip} {port}"),
        ty,
        "local.",
        &port.to_string(),
        &host,
        &ip.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null());
    cmd
}

fn reconcile(
    active: &mut BTreeMap<Endpoint, Registration>,
    next: BTreeSet<Endpoint>,
    mut register: impl FnMut(Endpoint) -> Command,
) -> Result<()> {
    active.retain(|key, child| next.contains(key) && matches!(child.0.try_wait(), Ok(None)));
    for key in next {
        if let std::collections::btree_map::Entry::Vacant(entry) = active.entry(key) {
            entry.insert(Registration(register(key).spawn()?));
        }
    }
    Ok(())
}

pub(super) fn run(name: &str, transport: &str) -> Result<()> {
    let ty = service_type(name, transport)?;
    if !cfg!(target_os = "macos") {
        return Err(Config("Local Bonjour requires macOS".into()));
    }
    eprintln!("Mirroring {ty} on this Mac only. Press Ctrl+C to stop.");
    mirror(
        &ty,
        output,
        |key| registration(&ty, key),
        || std::thread::sleep(Duration::from_secs(2)),
    )
}

fn mirror(
    ty: &str,
    query: impl Fn(&str, &[&str]) -> Result<String>,
    mut register: impl FnMut(Endpoint) -> Command,
    mut wait: impl FnMut(),
) -> Result<()> {
    let mut active = BTreeMap::new();
    let route = |ip: &str| query("/sbin/route", &["-n", "get", ip]);
    let initial = route("10.77.0.1")?;
    let interface = tunnel(&initial)?;
    loop {
        let next = resolve(ty, |name, rr| {
            if tunnel(&route("10.77.0.1")?)? != interface {
                return Err(Config("Private route changed".into()));
            }
            query(
                "/usr/bin/dig",
                &[
                    "@10.77.0.1",
                    "+short",
                    "+time=1",
                    "+tries=1",
                    "+nosearch",
                    name,
                    rr,
                ],
            )
        })?;
        for (ip, _) in &next {
            if tunnel(&route(&ip.to_string())?)? != interface {
                return Err(Config("Service outside the private tunnel".into()));
            }
        }
        reconcile(&mut active, next, &mut register)?;
        wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_private_routes_before_lookup_and_registration() {
        assert!(tunnel("interface: en0").is_err());
        assert!(tunnel("interface: utun3x").is_err());
        assert!(run("_bad", "tcp").is_err());
        if !cfg!(target_os = "macos") {
            assert!(run("http", "tcp").is_err());
        }
        let err = mirror(
            "_http._tcp",
            |cmd, args| {
                if cmd == "/sbin/route" {
                    return Ok(if args[2] == "10.77.0.1" {
                        "interface: utun5"
                    } else {
                        "interface: utun3"
                    }
                    .into());
                }
                assert_eq!(args[0], "@10.77.0.1");
                Ok(if args.last() == Some(&"SRV") {
                    "0 0 80 device-00000000-0000-0000-0000-000000000002.bifrost.internal."
                } else {
                    "10.77.0.4"
                }
                .into())
            },
            |_| panic!(),
            || panic!(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("outside"));
    }

    #[cfg(unix)]
    #[test]
    fn terminate_on_route_change_and_remove_stale_registration() {
        use std::cell::Cell;
        assert_eq!(output("/bin/echo", &["ok"]).unwrap(), "ok\n");
        assert!(output("/bin/sh", &["-c", "exit 1"]).is_err());
        let step = Cell::new(0);
        let mut spawns = 0;
        let err = mirror(
            "_http._tcp",
            |cmd, args| {
                if cmd == "/sbin/route" {
                    return Ok(format!(
                        "interface: utun{}",
                        if step.get() < 2 { 1 } else { 2 }
                    ));
                }
                if step.get() == 1 {
                    return Ok(String::new());
                }
                Ok(if args.last() == Some(&"A") {
                    "10.77.0.4"
                } else {
                    "0 0 80 device-00000000-0000-0000-0000-000000000002.bifrost.internal."
                }
                .into())
            },
            |_| {
                spawns += 1;
                let mut cmd = Command::new("sleep");
                cmd.arg("10");
                cmd
            },
            || step.set(step.get() + 1),
        )
        .unwrap_err();
        assert!(err.to_string().contains("route changed"));
        assert_eq!(spawns, 1);
        assert_eq!(step.get(), 2);
    }

    #[test]
    fn only_private_canonical_answers_are_mirrored() {
        let ty = service_type("sill", "tcp").unwrap();
        assert_eq!(ty, "_sill._tcp");
        for bad in [
            "",
            "-lo",
            "1",
            "a..b",
            "x-",
            "a--b",
            "*.local",
            "x_y",
            "abcdefghijklmnop",
        ] {
            assert!(service_type(bad, "udp").is_err());
        }
        assert!(service_type("sill", "other").is_err());
        let host = "device-00000000-0000-0000-0000-000000000002.bifrost.internal.";
        for address in [
            "10.77.0.4",
            "10.77.0.1",
            "127.0.0.1",
            "10.77.0.2\n10.77.0.3",
        ] {
            let records = resolve(&ty, |name, rr| {
                Ok(if rr == "A" {
                    assert_eq!(name, host);
                    address.into()
                } else {
                    assert_eq!(name, "_sill._tcp.services.bifrost.internal.");
                    format!("0 0 7455 {host}\n0 0 0 {host}\n0 0 1234 other.local.\nbad")
                })
            })
            .unwrap();
            assert_eq!(records.len(), usize::from(address == "10.77.0.4"));
        }
        assert!(resolve(&ty, |_, _| Ok(
            "0 0 80 device-invalid.bifrost.internal.".into()
        ))
        .unwrap()
        .is_empty());
        let cmd = registration(&ty, ([10, 77, 0, 4].into(), 7455));
        let args = cmd
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(&args[..4], ["-lo", "-t", "30", "-P"]);
        assert_eq!(args.last(), Some(&"10.77.0.4"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a running macOS mDNSResponder"]
    fn local_only_bonjour_lifecycle() {
        let ty = "_bfqa._tcp";
        let key = ([10, 77, 0, 249].into(), 19081);
        let browse = || {
            let out = Command::new("/usr/bin/dns-sd")
                .args(["-lo", "-t", "2", "-B", ty, "local."])
                .output()
                .unwrap();
            assert!(out.status.success());
            let result = String::from_utf8_lossy(&out.stdout);
            println!("{result}");
            result.lines().any(|line| {
                line.contains("Bifrost 10.77.0.249 19081")
                    && line.split_whitespace().any(|word| word == "-1")
            })
        };
        let mut active = BTreeMap::new();
        reconcile(&mut active, BTreeSet::from([key]), |key| {
            registration(ty, key)
        })
        .unwrap();
        assert!(browse());
        reconcile(&mut active, BTreeSet::new(), |_| panic!()).unwrap();
        assert!(!browse());
    }

    #[cfg(unix)]
    #[test]
    fn withdraw_and_reap_when_access_disappears() {
        let mut active = BTreeMap::new();
        let key = ([10, 77, 0, 4].into(), 7455);
        reconcile(&mut active, BTreeSet::from([key]), |_| {
            let mut cmd = Command::new("sleep");
            cmd.arg("10");
            cmd
        })
        .unwrap();
        reconcile(&mut active, BTreeSet::from([key]), |_| panic!()).unwrap();
        assert_eq!(active.len(), 1);
        reconcile(&mut active, BTreeSet::new(), |_| panic!()).unwrap();
        assert!(active.is_empty());
    }
}

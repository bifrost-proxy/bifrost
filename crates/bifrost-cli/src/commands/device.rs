//! Revision-checked device management through the same admin API as the UI.
use super::port::PortApiClient;
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_admin::policy::devices::{PrivateGroup, PrivateRule};
use bifrost_core::{BifrostError::Config, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

mod bonjour;

const DEVICES: &str = "/_bifrost/api/policy/devices";
const POLICY: &str = "/_bifrost/api/policy/private-network";

#[derive(Subcommand)]
pub enum DeviceCommand {
    List,
    /// Show active private DNS advertisements (admin view)
    Services,
    /// Replace a device's automatic services with name:tcp:port or name:udp:port entries
    Advertise {
        device: String,
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        services: Vec<String>,
        /// Remove all automatic service declarations for this device
        #[arg(long)]
        clear: bool,
    },
    /// Mirror an authorized service type into local-only macOS Bonjour until interrupted
    Bonjour {
        service: String,
        #[arg(long,default_value="tcp", value_parser=["tcp","udp"])]
        transport: String,
    },
    Show {
        device: String,
    },
    /// Create a proxy device, optionally with an independent WireGuard identity
    Add {
        name: String,
        #[arg(long, default_value = "hysteria2")]
        protocol: String,
        #[arg(long, default_value = "auto")]
        target: String,
        #[command(flatten)]
        network: NetworkArgs,
        #[arg(long)]
        export: Option<PathBuf>,
        #[arg(long, requires = "export")]
        host: Option<String>,
    },
    Update {
        device: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        target: Option<String>,
        #[command(flatten)]
        network: NetworkArgs,
    },
    Enable {
        device: String,
    },
    Disable {
        device: String,
    },
    /// Replace credentials and invalidate existing profiles
    Rotate {
        device: String,
    },
    /// Permanently remove the device and its paired credentials
    Delete {
        device: String,
    },
    /// Write a new .bpf file without overwriting existing files
    Export {
        device: String,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        host: Option<String>,
    },
    /// Grant directional ports, or mutual TCP, UDP and ping with --full
    Allow(Grant),
    /// Remove directional ports (default all), or remove a mutual grant with --full
    Revoke(Grant),
    Acl {
        #[command(subcommand)]
        action: Acl,
    },
}
#[derive(Subcommand)]
pub enum Acl {
    List,
}
#[derive(Args)]
pub struct Grant {
    /// Manage only the mutual all-port grant for this pair. Keeps existing port rules.
    #[arg(long,conflicts_with_all=["tcp","udp"])]
    full: bool,
    from: String,
    to: String,
    #[arg(long, value_delimiter = ',')]
    tcp: Vec<u16>,
    #[arg(long, value_delimiter = ',')]
    udp: Vec<u16>,
}
#[derive(Args)]
pub struct NetworkArgs {
    /// Pair a WireGuard endpoint with the internet proxy
    #[arg(long)]
    private: bool,
    /// Use a privileged OS interface and host firewall instead of userspace forwarding
    #[arg(long, conflicts_with = "userspace")]
    system_interface: bool,
    /// Return to userspace WireGuard
    #[arg(long)]
    userspace: bool,
    /// Request a specific free address when pairing
    #[arg(long)]
    ip: Option<std::net::Ipv4Addr>,
    /// Reach the gateway's loopback WireGuard listener through the proxy
    #[arg(long, conflicts_with = "direct")]
    via_proxy: bool,
    #[arg(long)]
    direct: bool,
    /// Replace local TCP ports in future exports. Use "none" to clear
    #[arg(long)]
    listen_tcp: Option<String>,
    /// Replace local UDP ports in future exports. Use "none" to clear
    #[arg(long)]
    listen_udp: Option<String>,
}
impl NetworkArgs {
    fn settings(self, row: &Value) -> Result<Value> {
        if !self.private
            && !self.via_proxy
            && !self.system_interface
            && !self.userspace
            && !self.direct
            && self.ip.is_none()
            && self.listen_tcp.is_none()
            && self.listen_udp.is_none()
        {
            return Ok(Value::Null);
        }
        let mut network = row["pair"]["network"].clone();
        if network.is_null() {
            if !self.private {
                return Err(Config("Use --private to add a private endpoint".into()));
            }
            network = json!({});
        }
        if self.system_interface || self.userspace {
            network["system_interface"] = json!(self.system_interface);
        }
        if self.via_proxy || self.direct {
            network["via_proxy"] = json!(self.via_proxy);
        }
        if let Some(ip) = self.ip {
            network["ip"] = json!(ip);
        }
        for (key, ports) in [("tcp", self.listen_tcp), ("udp", self.listen_udp)] {
            if let Some(ports) = ports {
                let values = if ports == "none" {
                    vec![]
                } else {
                    ports
                        .split(',')
                        .map(str::parse::<u16>)
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|_| Config("Expected comma-separated ports or none".into()))?
                };
                network[key] = json!(values);
            }
        }
        Ok(network)
    }
}

fn devices(data: &Value) -> Result<Vec<&Value>> {
    Ok(data["rows"]
        .as_array()
        .ok_or_else(|| Config("Invalid device list".into()))?
        .iter()
        .filter(|r| r["managed"] == true && r["owner_id"].is_null())
        .collect())
}

fn resolve<'a>(data: &'a Value, selector: &str) -> Result<&'a Value> {
    let rows = devices(data)?;
    if let Some(row) = rows.iter().find(|r| r["id"] == selector) {
        return Ok(row);
    }
    let mut named = rows.into_iter().filter(|r| r["name"] == selector);
    let first = named
        .next()
        .ok_or_else(|| Config(format!("Unknown device: {selector}")))?;
    if named.next().is_some() {
        return Err(Config("Ambiguous device name. Use the UUID".into()));
    }
    Ok(first)
}

fn identity(data: &Value, selector: &str) -> Result<String> {
    if let Some(peer) = data["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|r| {
                r["managed"] == true && r["protocol"] == "wireguard" && r["id"] == selector
            })
        })
        .and_then(|r| r["id"].as_str())
    {
        return Ok(peer.to_owned());
    }
    let row = resolve(data, selector)?;
    let id = if row["protocol"] == "wireguard" {
        &row["id"]
    } else {
        row["pair"].get("id").unwrap_or(&row["private_device_id"])
    };
    id.as_str()
        .map(str::to_owned)
        .ok_or_else(|| Config("Device has no private identity".into()))
}

fn grant(client: &PortApiClient, data: &Value, g: Grant, allow: bool) -> Result<Value> {
    let from = identity(data, &g.from)?;
    let to = identity(data, &g.to)?;
    let all = g.tcp.is_empty() && g.udp.is_empty();
    if from == to || (allow && all && !g.full) || g.tcp.contains(&0) || g.udp.contains(&0) {
        return Err(Config(
            "Choose two different devices and explicit nonzero ports or --full".into(),
        ));
    }
    let current: Value = client.get_json(POLICY)?;
    let mut rules: Vec<PrivateRule> = serde_json::from_value(current["rules"].clone())
        .map_err(|_| Config("Invalid ACL rules".into()))?;
    let groups: Vec<PrivateGroup> = serde_json::from_value(current["groups"].clone())
        .map_err(|_| Config("Invalid ACL groups".into()))?;
    update_grants(&mut rules, &groups, from, to, g, allow)?;
    client.post_json(POLICY,&json!({"revision":current["revision"],"enabled":current["enabled"],"rules":rules,"groups":groups}))
}

fn update_grants(
    rules: &mut Vec<PrivateRule>,
    groups: &[PrivateGroup],
    from: String,
    to: String,
    g: Grant,
    allow: bool,
) -> Result<()> {
    let all = g.tcp.is_empty() && g.udp.is_empty();
    if !allow
        && groups.iter().any(|group| {
            group.mutual
                && group.members.contains(&from)
                && group.members.contains(&to)
                && (group.full
                    || (!g.full
                        && (all
                            || group.tcp.iter().any(|p| g.tcp.contains(p))
                            || group.udp.iter().any(|p| g.udp.contains(p)))))
        })
    {
        return Err(Config(
            "A mutual group also grants access. Update the group first. No rules changed".into(),
        ));
    }
    if g.full {
        rules.retain(|r| !r.full_pair(&from, &to));
        if allow {
            rules.push(PrivateRule {
                from,
                to,
                full: true,
                tcp: vec![],
                udp: vec![],
            });
        }
        return Ok(());
    }
    if !allow && rules.iter().any(|r| r.full_pair(&from, &to)) {
        return Err(Config(
            "Revoke the mutual grant with --full first. No rules changed".into(),
        ));
    }
    let mut merged = PrivateRule {
        full: false,
        from,
        to,
        tcp: vec![],
        udp: vec![],
    };
    rules.retain(|rule| {
        if rule.full || rule.from != merged.from || rule.to != merged.to {
            return true;
        }
        merged.tcp.extend(&rule.tcp);
        merged.udp.extend(&rule.udp);
        false
    });
    for (ports, requested) in [(&mut merged.tcp, g.tcp), (&mut merged.udp, g.udp)] {
        if allow {
            ports.extend(requested)
        } else {
            ports.retain(|p| !all && !requested.contains(p))
        }
        ports.sort_unstable();
        ports.dedup();
    }
    if !merged.tcp.is_empty() || !merged.udp.is_empty() {
        rules.push(merged);
    }
    Ok(())
}

fn check_output_path(path: &Path) -> Result<&Path> {
    if path.symlink_metadata().is_ok() {
        return Err(Config("Output already exists".into()));
    }
    let parent = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(Config("Output directory does not exist".into()));
    }
    Ok(parent)
}

fn export(
    client: &PortApiClient,
    data: &Value,
    row: &Value,
    host: Option<String>,
    path: &Path,
) -> Result<Value> {
    let parent = check_output_path(path)?;
    let host = host
        .or_else(|| {
            data["listeners"]
                .as_array()?
                .iter()
                .find(|l| l["protocol"] == row["protocol"])?["host"]
                .as_str()
                .map(str::to_owned)
        })
        .filter(|h| !h.is_empty())
        .ok_or_else(|| Config("Specify the gateway with --host".into()))?;
    let action = if row["private_only"] == true {
        "export_private_wireguard"
    } else {
        "export"
    };
    let response: Value = client.post_json(
        DEVICES,
        &json!({"revision":data["revision"],"action":action,"id":row["id"],"host":host}),
    )?;
    let bytes = STANDARD
        .decode(response["bpf"].as_str().unwrap_or_default())
        .ok()
        .filter(|b| b.starts_with(&[3, 1]))
        .ok_or_else(|| Config("Invalid BPF response".into()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(json!({"id":row["id"],"file":path,"host":host}))
}

fn execute(action: DeviceCommand, client: &PortApiClient) -> Result<Value> {
    use DeviceCommand::*;
    if matches!(action, Services) {
        return client.get_json("/_bifrost/api/policy/private-services");
    }
    if matches!(action, Acl { .. }) {
        return client.get_json(POLICY);
    }
    let data: Value = client.get_json(DEVICES)?;
    let post = |mut change: Value| -> Result<Value> {
        change["revision"] = data["revision"].clone();
        client.post_json(DEVICES, &change)
    };
    match action {
        List => Ok(json!(devices(&data)?)),
        Advertise {
            device, services, ..
        } => {
            let id = identity(&data, &device)?;
            let mut specs = Vec::new();
            for entry in services {
                let invalid = || Config("Expected name:tcp:port or name:udp:port".into());
                let parts: Vec<_> = entry.split(':').collect();
                let [name, transport, port] = parts.as_slice() else {
                    return Err(invalid());
                };
                let port = port.parse::<u16>().map_err(|_| invalid())?;
                specs.push(json!({"service":name,"transport":transport,"port":port}));
            }
            let view = post(json!({"action":"set_services","id":id,"services":specs}))?;
            Ok(json!({"revision":view["revision"],"device_id":id,"services":specs}))
        }
        Show { device } => Ok(resolve(&data, &device)?.clone()),
        Add {
            name,
            protocol,
            target,
            network,
            export: path,
            host,
        } => {
            if let Some(p) = path.as_ref() {
                check_output_path(p)?;
            }
            let next = post(
                json!({"action":"create","name":name,"protocol":protocol,"target":target,"network":network.settings(&Value::Null)?}),
            )?;
            let id = next["created_id"].as_str().ok_or_else(|| {
                Config(
                    "Gateway did not report a created ID. Check device list before retrying".into(),
                )
            })?;
            let row = resolve(&next, id)?;
            if let Some(path) = path {
                return export(client, &next, row, host, &path).map_err(|e| {
                    Config(format!(
                        "Created {id}. Retry device export for this UUID: {e}"
                    ))
                });
            }
            Ok(row.clone())
        }
        Update {
            device,
            name,
            target,
            network,
        } => {
            let row = resolve(&data, &device)?;
            let next = post(
                json!({"action":"edit","id":row["id"],"name":name.map(Value::String).unwrap_or_else(||row["name"].clone()),"target":target.map(Value::String).unwrap_or_else(||row["target"].clone()),"network":network.settings(row)?}),
            )?;
            Ok(resolve(
                &next,
                row["id"]
                    .as_str()
                    .ok_or_else(|| Config("Missing device ID".into()))?,
            )?
            .clone())
        }
        Export {
            device,
            output,
            host,
        } => export(client, &data, resolve(&data, &device)?, host, &output),
        Allow(g) => grant(client, &data, g, true),
        Revoke(g) => grant(client, &data, g, false),
        Enable { ref device }
        | Disable { ref device }
        | Delete { ref device }
        | Rotate { ref device } => {
            let id = &resolve(&data, device)?["id"];
            let body = match action {
                Delete { .. } => json!({"action":"delete","id":id}),
                Rotate { .. } => json!({"action":"rotate","id":id}),
                _ => json!({"action":"enable","id":id,"enabled":matches!(action,Enable{..})}),
            };
            let next = post(body)?;
            Ok(json!({"id":id,"revision":next["revision"]}))
        }
        Services | Bonjour { .. } | Acl { .. } => unreachable!(),
    }
}
pub fn run(action: DeviceCommand, port: u16) -> Result<()> {
    if let DeviceCommand::Bonjour { service, transport } = action {
        return bonjour::run(&service, &transport);
    }
    println!("{}", execute(action, &PortApiClient::new(port))?);
    Ok(())
}

#[cfg(test)]
mod tests;

//! Included only by the operator example, not the serving gateway.
#![allow(dead_code)]
#[path = "authority.rs"]
mod authority;
#[path = "etcd.rs"]
mod etcd;
#[path = "ha_config.rs"]
mod ha_config;
use authority::SnapshotVersion;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use std::{io::Read, path::Path};
fn read(path: &str, max: usize) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(Path::new(path))
        .map_err(|_| "Cannot open input")?;
    let meta = file.metadata().map_err(|_| "Cannot inspect input")?;
    if !meta.is_file() || meta.len() > max as u64 {
        return Err("Invalid regular input file".into());
    }
    let mut data = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| "Cannot read input")?;
    if data.is_empty() || data.len() > max {
        return Err("Invalid input size".into());
    }
    Ok(data)
}
fn fields(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.len() == allowed.len() && allowed.iter().all(|k| m.contains_key(*k)))
}
fn canonical_key(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        STANDARD
            .decode(s)
            .is_ok_and(|b| b.len() == 32 && b != [0; 32] && STANDARD.encode(b) == s)
    })
}
fn validate(bytes: &[u8], network: u128) -> Result<(), String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid export JSON")?;
    let valid = fields(
        &v,
        &[
            "schema",
            "network_id",
            "address_pool",
            "default_access",
            "private_dns_suffix",
            "device_revision",
            "policy_revision",
            "credential_commitment",
            "gateway_public_key",
            "reserved",
            "rows",
            "bindings",
            "acl",
        ],
    ) && v["schema"] == 2
        && v["network_id"] == uuid::Uuid::from_u128(network).to_string()
        && v["address_pool"] == "10.77.0.0/24"
        && v["default_access"] == "deny"
        && v["private_dns_suffix"] == "bifrost.internal"
        && v["device_revision"].as_u64().is_some()
        && v["policy_revision"].as_u64().is_some()
        && canonical_key(&v["credential_commitment"])
        && canonical_key(&v["gateway_public_key"])
        && v["reserved"].as_array().is_some_and(|a| {
            a.len() <= 4096
                && a.iter().all(|ip| {
                    ip.as_str()
                        .is_some_and(|s| s.parse::<std::net::IpAddr>().is_ok())
                })
        })
        && v["rows"].as_array().is_some_and(|a| {
            a.len() <= 4096
                && a.iter().all(|row| {
                    fields(
                        row,
                        &["id", "protocol", "name", "target", "enabled", "address"],
                    ) && row["id"].as_str().and_then(ha_config::id).is_some()
                        && row["protocol"].as_str().is_some_and(|s| {
                            matches!(s, "wireguard" | "hysteria2" | "tuic" | "trojan" | "ss")
                        })
                        && row["name"].as_str().is_some_and(|s| s.len() <= 256)
                        && row["target"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.len() <= 128)
                        && row["enabled"].is_boolean()
                        && (row["address"].is_null()
                            || row["address"]
                                .as_str()
                                .is_some_and(|s| s.parse::<std::net::IpAddr>().is_ok()))
                })
        })
        && v["bindings"].as_object().is_some_and(|m| {
            m.len() <= 4096
                && m.iter().all(|(k, v)| {
                    ha_config::id(k).is_some() && v.as_str().and_then(ha_config::id).is_some()
                })
        })
        && v["acl"].as_array().is_some_and(|a| {
            a.len() <= 1024
                && a.iter().all(|rule| {
                    fields(rule, &["from", "to", "tcp", "udp"])
                        && rule["from"].as_str().and_then(ha_config::id).is_some()
                        && rule["to"].as_str().and_then(ha_config::id).is_some()
                        && ["tcp", "udp"].iter().all(|key| {
                            rule[*key].as_array().is_some_and(|a| {
                                a.len() <= 128
                                    && a.iter().all(|port| {
                                        port.as_u64().is_some_and(|n| (1..=65535).contains(&n))
                                    })
                            })
                        })
                })
        });
    if !valid || serde_json::to_vec(&v).map_err(|_| "Invalid export shape")? != bytes {
        return Err("Not an exact schema 2 sanitized snapshot".into());
    }
    Ok(())
}
fn version(revision: &str, digest: &str) -> Result<SnapshotVersion, String> {
    let revision = revision
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or("Invalid revision")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("Invalid lowercase fingerprint".into());
    }
    let mut fingerprint = [0; 32];
    for (i, b) in fingerprint.iter_mut().enumerate() {
        *b =
            u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16).map_err(|_| "Invalid fingerprint")?;
    }
    Ok(SnapshotVersion {
        revision,
        fingerprint,
    })
}
fn print(v: SnapshotVersion) {
    println!(
        "revision={} fingerprint={}",
        v.revision,
        v.fingerprint
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
}
pub fn run() -> Result<(), String> {
    let a = std::env::args().skip(1).collect::<Vec<_>>();
    if !matches!(a.as_slice(),[c,_] if c=="read")
        && !matches!(a.as_slice(),[c,_,_] if c=="initialize")
        && !matches!(a.as_slice(),[c,_,_,_] if c=="drain")
        && !matches!(a.as_slice(),[c,_,_,_,_] if c=="publish")
    {
        return Err("Usage: private_ha_admin read <config> | initialize <config> <export> | drain <config> <revision> <fingerprint> | publish <config> <revision> <fingerprint> <export>".into());
    }
    let raw = read(&a[1], 32 * 1024)?;
    let c =
        ha_config::Config::parse(std::str::from_utf8(&raw).map_err(|_| "Invalid config encoding")?)
            .map_err(|e| format!("Invalid admin config: {e:?}"))?;
    let transport = c
        .transport()
        .map_err(|e| format!("Invalid admin transport: {e:?}"))?;
    let admin = etcd::SnapshotAdmin::new(transport, c.network())
        .map_err(|e| format!("Invalid admin setup: {e:?}"))?;
    let payload = |path: &str| {
        let bytes = read(path, 512 * 1024)?;
        validate(&bytes, c.network())?;
        Ok::<Vec<u8>, String>(bytes)
    };
    match a[0].as_str() {
        "read" => {
            let (v, _, draining) = admin.read().map_err(|e| format!("Read failed: {e:?}"))?;
            print(v);
            println!("draining={draining}");
        }
        "initialize" => {
            print(admin.initialize(&payload(&a[2])?).map_err(|e|format!("Initialize not confirmed: {e:?}. Inspect current authority state; do not retry blindly"))?);
        }
        "drain" => {
            admin.drain(version(&a[2], &a[3])?).map_err(|e| {
                format!("Drain not confirmed: {e:?}. Inspect current authority state")
            })?;
            println!(
                "Drain requested; wait for natural lease expiry, never forcibly delete or revoke."
            );
        }
        "publish" => {
            print(admin.publish(version(&a[2],&a[3])?,&payload(&a[4])?).map_err(|e|format!("Publish not confirmed: {e:?}. Require prior drain and natural lease expiry"))?);
        }
        _ => unreachable!(),
    }
    Ok(())
}

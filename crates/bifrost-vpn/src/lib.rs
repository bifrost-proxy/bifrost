//! Native private-only VPN. The local client never runs gateway admin commands.
use clap::{Args, Subcommand};
use serde::Serialize;
use std::{
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::watch;
mod control;
mod directory;
mod packets;
mod profile;
#[cfg(test)]
mod tests;
mod tunnel;
const DNS: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
const MTU: u16 = 1280;
fn in_net(ip: Ipv4Addr) -> bool {
    ip.octets()[..3] == [10, 77, 0]
}
fn device(ip: Ipv4Addr) -> bool {
    in_net(ip) && (2..=254).contains(&ip.octets()[3])
}
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s)
}

#[derive(Subcommand)]
pub enum Command {
    /// Check a direct Bifrost WireGuard profile without connecting
    Check { file: PathBuf },
    /// Save an independent .bpf under a local name (never overwrites)
    Import {
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
    },
    /// Check WireGuard and private DNS without creating an adapter (use an idle identity)
    Probe {
        profile: String,
        #[command(flatten)]
        options: Options,
    },
    /// Route 10.77.0.0/24 in the foreground. Trust only full-access peers by default.
    Connect {
        profile: String,
        #[command(flatten)]
        options: Options,
        /// Reject new inbound requests even from full-access peers
        #[arg(long, conflicts_with_all=["listen_tcp","listen_udp"])]
        outbound_only: bool,
        /// Restrict inbound connections to the specified TCP/UDP ports
        #[arg(long,value_delimiter=',',value_parser=clap::value_parser!(u16).range(1..))]
        listen_tcp: Vec<u16>,
        #[arg(long,value_delimiter=',',value_parser=clap::value_parser!(u16).range(1..))]
        listen_udp: Vec<u16>,
    },
    /// Print local tunnel state
    Status,
    /// List peers observed through authorized service records, private DNS and traffic
    Peers,
    /// List currently authorized services of the requested types
    Services,
    /// Print a private browser link for this user's active session
    Dashboard,
    /// Refresh the WireGuard connection without dropping the private route
    Reconnect,
    /// Stop the foreground client and release its network interface
    Disconnect,
}

#[derive(Args, Default)]
pub struct Options {
    /// Only private networking is supported
    #[arg(long,default_value="private",value_parser=["private"])]
    mode: String,
    /// Service types to discover on this network
    #[arg(long,value_delimiter=',',default_value="http:tcp,https:tcp,sill:tcp,ssh:tcp",value_parser=directory::validate_type)]
    service: Vec<String>,
    /// Additionally resolve a private device label (without .bifrost.internal)
    #[arg(long)]
    resolve: Option<String>,
    #[arg(skip)]
    outbound_only: bool,
    #[arg(skip)]
    listen_tcp: Vec<u16>,
    #[arg(skip)]
    listen_udp: Vec<u16>,
}
impl Options {
    fn validate(&self) -> io::Result<()> {
        if self.service.len() > 8
            || self
                .resolve
                .as_ref()
                .is_some_and(|s| !directory::valid_label(s))
            || self.listen_tcp.len() + self.listen_udp.len() > 128
        {
            return Err(invalid(
                "Check device label, service types (max 8) and receiver ports (max 128)",
            ));
        }
        Ok(())
    }
}

pub fn run(cmd: Command, root: PathBuf) -> io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let output = rt.block_on(execute(cmd, &root.join("vpn")))?;
    if !output.is_empty() {
        println!("{output}")
    }
    Ok(())
}

async fn execute(cmd: Command, dir: &Path) -> io::Result<String> {
    use Command::*;
    match cmd {
        Check { file } => {
            let conf = profile::parse(&profile::bytes(&file)?)?;
            Ok(format!(
                "Valid direct private profile · {} · MTU {MTU}",
                conf.ip
            ))
        }
        Import { file, name } => {
            profile::prepare(dir)?;
            let name = name
                .as_deref()
                .or_else(|| file.file_stem()?.to_str())
                .ok_or_else(|| invalid("Provide --name"))?;
            let conf = profile::store(dir, &file, name)?;
            Ok(format!("Imported {name} · {}", conf.ip))
        }
        Probe { profile, options } => {
            options.validate()?;
            let _lock = control::lock(dir)?;
            let conf = profile::load(dir, &profile)?;
            let (tx, rx) = watch::channel(tunnel::Status::new(&conf, "probe"));
            tokio::time::timeout(
                Duration::from_secs(12),
                tunnel::session(&conf, &options, &tunnel::Probe, &tx, 0),
            )
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "No authenticated private DNS reply",
                )
            })??;
            let result = serde_json::to_string(&*rx.borrow())?;
            Ok(result)
        }
        Connect {
            profile,
            mut options,
            outbound_only,
            listen_tcp,
            listen_udp,
        } => {
            options.outbound_only = outbound_only;
            options.listen_tcp = listen_tcp;
            options.listen_udp = listen_udp;
            options.validate()?;
            let _lock = control::lock(dir)?;
            let conf = profile::load(dir, &profile)?;
            let tun = tunnel::adapter(conf.ip).await?;
            let name = tun.name()?;
            eprintln!("Private VPN · {name} · {}/24 · Ctrl+C to stop", conf.ip);
            control::serve(dir, &conf, &options, &tun, &name).await?;
            Ok(String::new())
        }
        other => control::request(dir, other).await,
    }
}

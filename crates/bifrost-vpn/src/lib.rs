//! Native private and HY2 VPN. The local client never runs gateway admin commands.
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
pub use control::manager::toolbox;
mod directory;
mod flows;
pub use control::manager::client_flows;
pub use flows::Flow;
mod gateway;
mod internet;
mod metrics;
mod packets;
mod paths;
mod policy;
mod profile;
mod refresh;
mod routes;
mod startup;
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
    /// Start the loopback VPN client WebUI. Run elevated for TUN access.
    Manage,
    /// Authorize the local system service and open its WebUI
    Open,
    #[command(hide = true)]
    Pair { owner: String },
    /// List installed profiles without credentials (JSON)
    List,
    /// Remove a profile and its saved selection, never the original file
    Remove { profile: String },
    /// Show manager state, saved settings and connection status (JSON)
    State,
    /// Replace the saved connection and startup settings while disconnected
    Save(Settings),
    /// Ask the running manager to connect a profile or the saved selection
    Start { profile: Option<String> },
    /// Validate the target and switch the running manager to it
    Switch { profile: String },
    /// Install, locate or remove the machine's boot-time VPN manager
    Service {
        #[arg(value_parser=["install","remove","dashboard","run","setup"])]
        action: String,
    },
    /// Check a sing-box JSON or BPF profile without connecting
    Check { file: PathBuf },
    /// Import a sing-box JSON or BPF file under a local name (never overwrites)
    Import {
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// Request connection from the running manager after import
        #[arg(long)]
        connect: bool,
    },
    /// Check WireGuard and private DNS without creating an adapter (use an idle identity)
    Probe {
        profile: String,
        #[command(flatten)]
        options: Options,
    },
    /// Route the private network and optionally public TCP/UDP in the foreground. Trust only full-access peers by default.
    Connect {
        profile: String,
        #[command(flatten)]
        options: Options,
        /// Private only, profile policy, global proxy or smart routing
        #[arg(long,default_value="private",value_parser=["private","global","smart","profile"])]
        mode: String,
        /// Additional direct networks in smart mode
        #[arg(long, value_delimiter = ',')]
        direct: Vec<ipnet::IpNet>,
        /// Reject new inbound requests even from full-access peers
        #[arg(long, conflicts_with_all=["listen_tcp","listen_udp"])]
        outbound_only: bool,
        /// Restrict inbound connections to the specified TCP/UDP ports
        #[arg(long,value_delimiter=',',value_parser=clap::value_parser!(u16).range(1..))]
        listen_tcp: Vec<u16>,
        #[arg(long,value_delimiter=',',value_parser=clap::value_parser!(u16).range(1..))]
        listen_udp: Vec<u16>,
    },
    /// Load gateway policy and explain a decision without changing routes
    Preview {
        profile: String,
        destination: std::net::SocketAddr,
        #[arg(long, default_value = "")]
        domain: String,
        #[arg(long,default_value="tcp",value_parser=["udp","tcp"])]
        network: String,
    },
    /// Inspect, refresh, or change a numbered rule or outbound in this running session
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// Print local tunnel state
    Status,
    /// Print live VPN performance diagnostics and routing telemetry (JSON)
    Metrics,
    /// List peers observed through authorized service records, private DNS and traffic
    Peers,
    /// List currently authorized services of the requested types
    Services,
    /// Print a private browser link for this user's active session
    Dashboard,
    /// Restart the managed session or refresh the foreground WireGuard connection
    Reconnect,
    /// Stop the managed or foreground connection and release its network interface
    Disconnect,
}

#[derive(Subcommand)]
pub enum RulesAction {
    Status,
    Refresh,
    /// Toggle a routing rule by its session index (see rules status)
    Rule {
        index: usize,
        #[arg(action=clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Toggle an encrypted outbound for new traffic
    Node {
        index: usize,
        #[arg(action=clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Select a member by group and outbound indices
    Select {
        group: usize,
        member: usize,
    },
    /// Run an immediate group test
    Test,
}
#[derive(Args)]
pub struct Settings {
    profile: String,
    /// Default to private for WireGuard or profile for a gateway
    #[arg(long,value_parser=["private","profile","global","smart"])]
    mode: Option<String>,
    /// Connect automatically when the manager starts
    #[arg(long)]
    auto: bool,
    /// Comma-separated networks to route directly in smart mode
    #[arg(long, value_delimiter = ',')]
    direct: Vec<ipnet::IpNet>,
    /// Reject incoming private connections
    #[arg(long, conflicts_with_all=["listen_tcp","listen_udp"])]
    outbound_only: bool,
    /// Comma-separated private TCP receiver ports
    #[arg(long, value_delimiter = ',')]
    listen_tcp: Vec<u16>,
    /// Comma-separated private UDP receiver ports
    #[arg(long, value_delimiter = ',')]
    listen_udp: Vec<u16>,
}

#[derive(Args, Default, Clone)]
pub struct Options {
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

fn data_plane_workers() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8))
}

fn runtime_for(cmd: &Command) -> io::Result<tokio::runtime::Runtime> {
    if matches!(cmd, Command::Connect { .. } | Command::Manage) {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(data_plane_workers())
            .enable_all()
            .build()
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    }
}

pub fn run(cmd: Command, root: PathBuf) -> io::Result<()> {
    run_scoped(cmd, root, false)
}

pub fn run_scoped(cmd: Command, root: PathBuf, system: bool) -> io::Result<()> {
    if system && matches!(cmd, Command::Manage | Command::Connect { .. }) {
        return Err(invalid(
            "Use vpn --system start to control the installed manager",
        ));
    }
    let root = if system {
        let root = startup::root();
        if !matches!(cmd, Command::Service { .. } | Command::Open) && !root.join("vpn").is_dir() {
            return Err(invalid(
                "Install the VPN service first or check administrator rights",
            ));
        }
        root
    } else {
        root
    };
    let rt = runtime_for(&cmd)?;
    let output = rt.block_on(execute(cmd, &root.join("vpn")))?;
    if !output.is_empty() {
        println!("{output}")
    }
    Ok(())
}

fn execute(
    cmd: Command,
    dir: &Path,
) -> std::pin::Pin<Box<impl std::future::Future<Output = io::Result<String>> + '_>> {
    Box::pin(execute_inner(cmd, dir))
}
async fn execute_inner(cmd: Command, dir: &Path) -> io::Result<String> {
    use Command::*;
    match cmd {
        Manage => control::manager::run(dir, false).await,
        Pair { owner } => startup::access::grant(&owner).await,
        Open => startup::open().await.map(|()| String::new()),
        List | State | Save(_) | Start { .. } | Switch { .. } | Remove { .. } => {
            control::manager::cli(cmd, dir).await
        }
        Service { action } => startup::service(&action).await,
        Dashboard if dir.join("manager.json").is_file() => control::manager::url(dir),
        Check { file } => {
            let conf = profile::parse(&profile::bytes(&file)?)?;
            Ok(format!(
                "Valid profile · {} · WireGuard={} · gateway={} · detour={} · MTU {}",
                conf.ip,
                conf.keys.is_some(),
                conf.gateway.as_ref().map_or(
                    if conf.keys.is_none() {
                        "direct"
                    } else {
                        "none"
                    },
                    |g| g.protocol.name()
                ),
                conf.detour,
                conf.plan.adapters.first().map_or(conf.mtu, |a| a.mtu)
            ))
        }
        Import {
            file,
            name,
            connect,
        } => {
            profile::prepare(dir)?;
            let name = name
                .as_deref()
                .or_else(|| file.file_stem()?.to_str())
                .ok_or_else(|| invalid("Provide --name"))?;
            let conf = profile::store(dir, &file, name)?;
            if connect {
                return control::manager::cli(
                    Start {
                        profile: Some(name.to_string()),
                    },
                    dir,
                )
                .await
                .map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("Imported {name}, connection not started: {e}"),
                    )
                });
            }
            Ok(format!("Imported {name} · {}", conf.ip))
        }
        Preview {
            profile,
            destination,
            domain,
            network,
        } => {
            let mut p = profile::load(dir, &profile)?;
            internet::preview(&mut p, destination, &domain, &network).await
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
            mode,
            direct,
            outbound_only,
            listen_tcp,
            listen_udp,
        } => {
            options.outbound_only = outbound_only;
            options.listen_tcp = listen_tcp;
            options.listen_udp = listen_udp;
            options.validate()?;
            let _lock = control::lock(dir)?;
            let mut conf = profile::load(dir, &profile)?;
            tunnel::pin_members(&mut conf, &mode).await?;
            if let Some(sync) = internet::sync::State::open(dir, &profile, &conf)? {
                return sync.connect(dir, &options, &mode, direct).await;
            }
            if mode != "private" && !conf.peers.wide {
                return internet::connect(dir, conf, &options, &mode, direct).await;
            }
            if !direct.is_empty() {
                return Err(invalid("--direct requires smart mode"));
            }
            if conf.keys.is_none() {
                return Err(invalid("Proxy-only profile requires global or smart mode"));
            }
            let (tun, name, _route) = tunnel::adapter(conf.ip, conf.mtu).await?;
            let networks = conf.peers.routes();
            let _extra = routes::Routes::with(name.clone(), networks.clone(), routes::change)?;
            eprintln!(
                "WireGuard · {name} · {} → 10.77.0.0/24 {} · Ctrl+C to stop",
                conf.ip,
                networks.join(",")
            );
            control::serve(dir, &conf, &options, &tun, &name).await?;
            Ok(String::new())
        }
        Disconnect | Reconnect if dir.join("manager.json").is_file() => {
            control::manager::cli(cmd, dir).await
        }
        other => control::request(dir, other).await,
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    #[test]
    fn runtime_selection_uses_multithread_only_for_data_plane_commands() {
        assert!((2..=8).contains(&data_plane_workers()));
        let cli_rt = runtime_for(&Command::Status).unwrap();
        assert_eq!(cli_rt.metrics().num_workers(), 1);
        let manage_rt = runtime_for(&Command::Manage).unwrap();
        assert_eq!(manage_rt.metrics().num_workers(), data_plane_workers());
    }
}

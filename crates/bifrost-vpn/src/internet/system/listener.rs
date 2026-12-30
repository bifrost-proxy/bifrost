//! Bind the system TCP endpoint and tie its authorization to its lifetime.
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};
use tokio::net::{TcpListener, TcpStream};
pub(in crate::internet) struct Listener {
    socket: TcpListener,
    #[cfg(windows)]
    _rule: Option<windows::ListenerRule>,
}
impl Listener {
    pub async fn bind(ip: Ipv4Addr, peer: Ipv4Addr) -> io::Result<Self> {
        if ip == peer {
            return Err(io::Error::other("TUN peer must be unassigned"));
        }
        let socket = TcpListener::bind((ip, 0)).await?;
        Ok(Self {
            #[cfg(windows)]
            _rule: if ip.is_loopback() {
                None
            } else {
                Some(windows::ListenerRule::install(socket.local_addr()?, peer)?)
            },
            socket,
        })
    }
    pub fn addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }
    pub async fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        self.socket.accept().await
    }
}
#[cfg(windows)]
mod windows {
    //! Windows Firewall considers reflected SYNs inbound. Limit the exception to
    //! this binary, the ephemeral interface, its two addresses and the TCP port.
    //! The OS helper owns the rule until EOF, including abrupt client termination.
    use std::{
        io::{self, BufRead, BufReader},
        net::{Ipv4Addr, SocketAddr},
        process::{Child, Command, Stdio},
    };
    pub(super) struct ListenerRule(Child);

    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$adapter = @(Get-NetIPAddress -AddressFamily IPv4 -IPAddress $env:BF_LISTEN)
if ($adapter.Count -ne 1) { throw 'Expected one VPN interface' }
$name = 'Bifrost-TUN-' + [guid]::NewGuid().ToString()
try {
    New-NetFirewallRule -PolicyStore ActiveStore -Name $name -DisplayName $name -InterfaceAlias $adapter[0].InterfaceAlias -LocalAddress $env:BF_LISTEN -RemoteAddress $env:BF_PEER -Protocol TCP -LocalPort $env:BF_PORT -Program $env:BF_EXE -Action Allow -Direction Inbound | Out-Null
    [Console]::WriteLine('ready')
    [Console]::In.ReadLine() | Out-Null
} finally {
    Remove-NetFirewallRule -PolicyStore ActiveStore -Name $name
}
"#;
    impl ListenerRule {
        pub(super) fn install(local: SocketAddr, peer: Ipv4Addr) -> io::Result<Self> {
            let mut helper = Self(
                Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
                    .args([
                        "-NoLogo",
                        "-NonInteractive",
                        "-NoProfile",
                        "-Command",
                        SCRIPT,
                    ])
                    .env("BF_LISTEN", local.ip().to_string())
                    .env("BF_PORT", local.port().to_string())
                    .env("BF_PEER", peer.to_string())
                    .env("BF_EXE", std::env::current_exe()?)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let mut line = String::new();
            BufReader::new(helper.0.stdout.take().unwrap()).read_line(&mut line)?;
            if line.trim() != "ready" {
                return Err(io::Error::other("Cannot authorize the TUN TCP listener"));
            }
            Ok(helper)
        }
    }
    impl Drop for ListenerRule {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            if !matches!(self.0.wait(),Ok(s) if s.success()) {
                eprintln!("Check the temporary Bifrost-TUN Windows Firewall rule");
            }
        }
    }
}

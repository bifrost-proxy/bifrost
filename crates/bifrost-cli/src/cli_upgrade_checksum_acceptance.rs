#![cfg(unix)]

use crate::{cli::Cli, commands::upgrade_acceptance_fixture, entrypoint::run_cli_main_with_parser};
use clap::Parser;
use ring::digest::{digest, SHA256};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const VERSION: &str = "99.0.1";
const INSTALLED_CLI: &[u8] = b"#!/bin/sh\nprintf '%s\\n' 'bifrost 0.0.1'\n";
const CHILD_TEST: &str = "cli_upgrade_checksum_acceptance::upgrade_fixture_child";

#[test]
fn missing_manifest_preserves_cli_without_requesting_archive() {
    let scenario = Scenario::new();
    let listener = bind_loopback();

    let result = scenario.run_upgrade(listener.local_addr().unwrap());
    assert!(!result.status.success(), "{}", output_text(&result));
    assert!(output_text(&result).contains("Could not fetch release checksums"));
    assert!(matches!(listener.accept(), Err(err) if err.kind() == io::ErrorKind::WouldBlock));
    scenario.assert_original_install();
}

#[test]
fn matching_archive_is_verified_then_installed_through_cli() {
    let scenario = Scenario::new();
    let (archive_name, archive_bytes, binary) = scenario.author_archive("matching build");
    scenario.write_manifest(&archive_name, &archive_bytes);
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let server = serve_fixture(listener, archive_name, archive_bytes);

    let result = scenario.run_upgrade(address);
    server.join().unwrap();
    assert!(result.status.success(), "{}", output_text(&result));
    assert!(output_text(&result).contains("Upgrade completed successfully"));
    assert_eq!(fs::read(&scenario.target).unwrap(), binary);
    assert_eq!(scenario.installed_version(), format!("bifrost {VERSION}"));
    assert!(!scenario.target.with_extension("backup").exists());
}

#[test]
fn nonmatching_archive_is_rejected_without_replacing_cli() {
    let scenario = Scenario::new();
    let (archive_name, expected_bytes, _) = scenario.author_archive("expected build");
    scenario.write_manifest(&archive_name, &expected_bytes);
    let (_, other_archive, _) = scenario.author_archive("different normal build");
    assert_ne!(expected_bytes, other_archive);
    let listener = bind_loopback();
    let address = listener.local_addr().unwrap();
    let server = serve_fixture(listener, archive_name, other_archive);

    let result = scenario.run_upgrade(address);
    server.join().unwrap();
    assert!(!result.status.success(), "{}", output_text(&result));
    let detail = output_text(&result);
    assert!(detail.contains("SHA-256 mismatch"), "{detail}");
    assert!(!detail.contains("Extracting archive"), "{detail}");
    assert!(
        !detail.contains("Upgrade completed successfully"),
        "{detail}"
    );
    scenario.assert_original_install();
}

#[test]
#[ignore = "entry point for the isolated CLI upgrade fixture subprocess"]
fn upgrade_fixture_child() {
    crate::run_with_large_stack(run_upgrade_fixture);
}

fn run_upgrade_fixture() {
    let checksums = PathBuf::from(env::var_os("CLI_UPGRADE_FIXTURE_CHECKSUMS").unwrap());
    let mirror = env::var("CLI_UPGRADE_FIXTURE_MIRROR")
        .unwrap()
        .parse()
        .unwrap();
    upgrade_acceptance_fixture::install(checksums, mirror);

    // Same clap command and dispatch as the production executable; the harness
    // supplies only argv and the two isolated sources, not the upgrade result.
    run_cli_main_with_parser(|| {
        (
            Cli::parse_from(["bifrost", "upgrade", "-y"]),
            bifrost_command::operation::Operation::Upgrade,
        )
    });
}

struct Scenario {
    root: tempfile::TempDir,
    target: PathBuf,
    checksums: PathBuf,
}

impl Scenario {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("bifrost");
        let checksums = root.path().join("checksums.txt");
        write_executable(&target, INSTALLED_CLI);
        Self {
            root,
            target,
            checksums,
        }
    }

    fn author_archive(&self, label: &str) -> (String, Vec<u8>, Vec<u8>) {
        let stage = tempfile::tempdir_in(self.root.path()).unwrap();
        let triple = upgrade_acceptance_fixture::native_target().expect("supported Unix test host");
        let asset_root = format!("bifrost-v{VERSION}-{triple}");
        let binary =
            format!("#!/bin/sh\n# {label}\nprintf '%s\\n' 'bifrost {VERSION}'\n").into_bytes();
        let archive_name = format!("{asset_root}.tar.gz");
        let archive = stage.path().join(&archive_name);
        fs::create_dir(stage.path().join(&asset_root)).unwrap();
        write_executable(&stage.path().join(&asset_root).join("bifrost"), &binary);
        assert!(Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(stage.path())
            .arg(asset_root)
            .status()
            .unwrap()
            .success());
        (archive_name, fs::read(archive).unwrap(), binary)
    }

    fn write_manifest(&self, name: &str, archive: &[u8]) {
        let checksum = digest(&SHA256, archive)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        fs::write(&self.checksums, format!("{checksum}  {name}\n")).unwrap();
    }

    fn run_upgrade(&self, mirror: SocketAddr) -> Output {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", CHILD_TEST, "--nocapture"])
            .current_dir(self.root.path())
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", self.root.path())
            .env("BIFROST_DATA_DIR", self.root.path().join("data"))
            .env("BIFROST_DISABLE_TRAY", "1")
            .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
            .env("BIFROST_DESKTOP_MANAGED_UPGRADE_SKIP_APP", "1")
            .env("BIFROST_DESKTOP_MANAGED_UPGRADE_SKIP_RESTART", "1")
            .env("BIFROST_UPGRADE_TEST_ALLOW_RELEASE_OVERRIDES", "1")
            .env("BIFROST_UPGRADE_TEST_INSTALL_TARGET", &self.target)
            .env("BIFROST_UPGRADE_TEST_LATEST_VERSION", VERSION)
            .env("BIFROST_DOWNLOAD_TIMEOUT", "4")
            .env("BIFROST_DOWNLOAD_TRIES", "1")
            .env("CLI_UPGRADE_FIXTURE_CHECKSUMS", &self.checksums)
            .env("CLI_UPGRADE_FIXTURE_MIRROR", mirror.to_string());
        if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command.output().unwrap()
    }

    fn installed_version(&self) -> String {
        let output = Command::new(&self.target)
            .arg("--version")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", output_text(&output));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn assert_original_install(&self) {
        assert_eq!(fs::read(&self.target).unwrap(), INSTALLED_CLI);
        assert_eq!(self.installed_version(), "bifrost 0.0.1");
        assert!(!self.target.with_extension("backup").exists());
    }
}

fn write_executable(path: &Path, content: &[u8]) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn output_text(result: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    )
}

fn bind_loopback() -> TcpListener {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn serve_fixture(listener: TcpListener, name: String, bytes: Vec<u8>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "archive fixture was not requested"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept loopback archive request: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        assert!(request_line.starts_with("GET "));
        assert_eq!(
            request_line.split_ascii_whitespace().nth(1),
            Some(format!("/bifrost-proxy/bifrost/releases/download/v{VERSION}/{name}").as_str()),
        );
        let mut header = String::new();
        while reader.read_line(&mut header).unwrap() != 0 && header != "\r\n" {
            header.clear();
        }

        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
        .unwrap();
        stream.write_all(&bytes).unwrap();
    })
}

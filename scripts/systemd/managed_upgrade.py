#!/usr/bin/python3 -I
"""Opt-in systemd upgrade broker for root-owned Bifrost releases (Python 3.10+)."""

import argparse
import datetime
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import platform
import pwd
import re
import shutil
import socket
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.parse
import urllib.request

ROOT = Path("/opt/bifrost")
RELEASES = ROOT / "releases"
CURRENT = ROOT / "current"
CONFIG = ROOT / "managed-upgrade.json"
PROGRAM = ROOT / "managed_upgrade.py"
UNITS = Path("/etc/systemd/system")
SERVICE = "bifrost.service"
SOCKET = "bifrost-upgrade.socket"
HANDLER = "bifrost-upgrade@.service"
LINK = Path("/usr/local/bin/bifrost")
REPO = "bifrost-proxy/bifrost"
LIMIT = 512 * 1024 * 1024
VERSION = re.compile(r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}")


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def trusted(path, directory=False):
    """Every component must be owned by root, with no writable aliases."""
    for p in [*reversed(path.parents), path]:
        st = p.lstat()
        kind = stat.S_ISDIR if directory or p != path else stat.S_ISREG
        require(kind(st.st_mode) and st.st_uid == 0 and not st.st_mode & 0o022,
                f"Unsafe ownership, mode or file type at {p}")


def ctl(*args):
    return subprocess.check_output(
        ["/usr/bin/systemctl", *args], text=True, timeout=90
    ).strip()


def replace(path, data, mode=0o644):
    with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
        staged = Path(tmp) / "new"
        staged.write_bytes(data)
        staged.chmod(mode)
        staged.replace(path)


def switch(link, target):
    with tempfile.TemporaryDirectory(dir=link.parent) as tmp:
        staged = Path(tmp) / "link"
        staged.symlink_to(target)
        staged.replace(link)


def parse_version(value):
    require(VERSION.fullmatch(value), "Expected a stable x.y.z version")
    return tuple(map(int, value.split(".")))


def official(url):
    parsed = urllib.parse.urlsplit(url)
    require(parsed.scheme == "https" and parsed.netloc in {
        "api.github.com", "github.com", "release-assets.githubusercontent.com",
        "objects.githubusercontent.com"
    }, "Unexpected release origin")
    return url


class Redirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return super().redirect_request(req, fp, code, msg, headers, official(newurl))


def fetch(url):
    return urllib.request.build_opener(Redirect()).open(official(url), timeout=30)


def release(request, installed):
    with fetch(f"https://api.github.com/repos/{REPO}/releases/latest") as response:
        meta = json.loads(response.read(2 * 1024 * 1024))
    tag = meta["tag_name"]
    require(not meta["draft"] and not meta["prerelease"] and tag.startswith("v"),
            "Expected an official stable release")
    version = tag[1:]
    number = parse_version(version)
    require(request in ("latest", version), "Release changed, check for updates again")
    require(number >= parse_version(installed), "Refusing a downgrade")
    arch = platform.machine()
    require(arch in ("aarch64", "x86_64"), "Unsupported Linux architecture")
    name = f"bifrost-{tag}-{arch}-unknown-linux-gnu.tar.gz"
    assets = [a for a in meta["assets"] if a["name"] == name and a["state"] == "uploaded"]
    require(len(assets) == 1, "Official Linux release archive is unavailable")
    asset = assets[0]
    require(re.fullmatch(r"sha256:[0-9a-f]{64}", asset.get("digest") or ""),
            "Missing official SHA-256 digest")
    require(0 < asset["size"] <= LIMIT, "Invalid release archive size")
    return version, f"https://github.com/{REPO}/releases/download/{tag}/{name}", asset


def download(url, asset, output, heartbeat):
    digest = hashlib.sha256()
    total = 0
    start = last = time.monotonic()
    with fetch(url) as src, output.open("xb") as dst:
        while chunk := src.read(256 * 1024):
            total += len(chunk)
            now = time.monotonic()
            require(now - start < 900 and total <= asset["size"], "Download limit exceeded")
            digest.update(chunk)
            dst.write(chunk)
            if now - last > 2:
                heartbeat(round(100 * total / asset["size"], 1))
                last = now
    require(total == asset["size"] and f"sha256:{digest.hexdigest()}" == asset["digest"],
            "Official archive size or SHA-256 mismatch")


def unpack(archive, destination):
    # Never extract paths, symlinks, hardlinks, permissions or owners from the archive.
    with tarfile.open(archive, "r:gz") as tar:
        binaries = [m for m in tar if Path(m.name).name == "bifrost" and m.isfile()]
        require(len(binaries) == 1 and 0 < binaries[0].size <= LIMIT,
                "Invalid release executable")
        with tar.extractfile(binaries[0]) as src, destination.open("xb") as dst:
            shutil.copyfileobj(src, dst)
    destination.chmod(0o755)


def prepare(version, url, asset, notify):
    target = RELEASES / ("v" + version)
    with tempfile.TemporaryDirectory(dir=RELEASES) as tmp:
        archive = Path(tmp) / "release.tar.gz"
        download(url, asset, archive, lambda pct: notify("downloading", pct))
        notify("installing")
        folder = Path(tmp) / "candidate"
        folder.mkdir(mode=0o755)
        unpack(archive, folder / "bifrost")
        if target.exists():
            trusted(target / "bifrost")
            with (folder / "bifrost").open("rb") as a, (target / "bifrost").open("rb") as b:
                while chunk := a.read(1024 * 1024):
                    require(b.read(len(chunk)) == chunk, "Conflicting release directory")
                require(not b.read(1), "Conflicting release directory")
        else:
            folder.replace(target)
    return target


def healthy(config, version):
    connection = http.client.HTTPConnection("127.0.0.1", config["port"], timeout=2)
    try:
        connection.request("GET", "/_bifrost/api/system")
        response = connection.getresponse()
        if response.status != 200:
            return False
        info = json.loads(response.read(1024 * 1024))
        return (isinstance(info, dict) and info.get("version") == version
                and info.get("data_dir_fingerprint") == config["fingerprint"]
                and ctl("is-active", SERVICE) == "active")
    except (OSError, ValueError, http.client.HTTPException, subprocess.SubprocessError):
        return False
    finally:
        connection.close()


def restart(config, version):
    ctl("reset-failed", SERVICE)
    ctl("restart", SERVICE)
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        if healthy(config, version):
            pid = ctl("show", SERVICE, "-p", "MainPID", "--value")
            time.sleep(3)
            if (pid != "0" and healthy(config, version)
                    and ctl("show", SERVICE, "-p", "MainPID", "--value") == pid):
                return
        time.sleep(1)
    raise RuntimeError(f"Service health check failed for {version}")


def activate(previous, candidate, config):
    switch(CURRENT, candidate)
    try:
        restart(config, candidate.name[1:])
    except Exception as failure:
        switch(CURRENT, previous)
        try:
            restart(config, previous.name[1:])
        except Exception as recovery:
            raise RuntimeError("Rollback health check failed, inspect bifrost.service") from recovery
        raise RuntimeError(f"Rolled back to {previous.name} after {failure}") from failure


def report(data, progress):
    # This process has already dropped all root privileges before touching user files.
    replace(Path(data) / "upgrade-progress.json", json.dumps(progress).encode(), 0o600)


def progress(config, version, phase, error=None, percent=None):
    record = dict(phase=phase, target_version=version, error=error, source=config["source"],
                  percent=percent,
                  message=phase.capitalize() + " managed Bifrost service",
                  updated_at=datetime.datetime.now(datetime.timezone.utc).isoformat())
    try:
        subprocess.run(["/usr/bin/python3", "-I", str(PROGRAM), "report"],
                       user=config["uid"], group=config["gid"], extra_groups=[],
                       input=json.dumps([config["data"], record]), text=True,
                       check=True, timeout=5)
    except (OSError, subprocess.SubprocessError) as exc:
        print(f"Cannot publish progress: {exc}", file=sys.stderr)


def upgrade(config, request):
    previous = CURRENT.resolve(strict=True)
    require(previous.parent == RELEASES and previous.name.startswith("v"),
            "Unexpected active release")
    trusted(previous / "bifrost")
    installed = previous.name[1:]
    parse_version(installed)
    version = None if request == "latest" else request
    try:
        progress(config, version, "checking")
        version, url, asset = release(request, installed)
        require(healthy(config, installed), "Current service is not healthy")
        if version != installed:
            progress(config, version, "downloading")
            candidate = prepare(version, url, asset, lambda phase, pct=None: progress(
                config, version, phase, percent=pct))
            require(CURRENT.resolve() == previous, "Active installation changed")
            progress(config, version, "restarting")
            activate(previous, candidate, config)
        progress(config, version, "completed")
        return f"Bifrost v{version} active"
    except Exception as error:
        progress(config, version, "failed", str(error))
        raise


def serve(conn):
    trusted(CONFIG)
    config = json.loads(CONFIG.read_bytes())
    _, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    require(uid in (0, config["uid"]), "Unauthorized upgrade client")
    conn.settimeout(5)
    with conn.makefile("rb") as reader:
        frame = reader.readline(66)
    require(frame.endswith(b"\n") and len(frame) <= 65, "Invalid request")
    request = frame[:-1].decode("ascii")
    config["source"] = "cli" if request == "latest" else "admin"
    if request != "latest":
        parse_version(request)
    with (ROOT / "upgrade.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise RuntimeError("A managed upgrade is already running") from error
        return upgrade(config, request)


def install(data, port):
    require(os.geteuid() == 0, "Run installation as root")
    require(platform.system() == "Linux" and platform.machine() in {"aarch64", "x86_64"}
            and platform.libc_ver()[0] == "glibc", "Requires Linux glibc on arm64 or x86-64")
    require(0 < port < 65536 and data.is_absolute(), "Invalid data directory or admin port")
    unit = UNITS / SERVICE
    trusted(unit)
    trusted(RELEASES, directory=True)
    trusted(LINK.parent, directory=True)
    raw = unit.read_bytes()
    starts = re.findall(rb"^ExecStart=(\S+)", raw, re.MULTILINE)
    require(len(starts) == 1 and raw.count(b"ExecStart=") == 1, "Expected one direct ExecStart in bifrost.service")
    binary = Path(starts[0].decode())
    require(binary.parent.parent == RELEASES and binary.name == "bifrost"
            and binary.parent.name.startswith("v"), "Expected releases/vX.Y.Z/bifrost")
    trusted(binary)
    installed = binary.parent.name[1:]
    parse_version(installed)
    user = ctl("show", SERVICE, "-p", "User", "--value")
    require(re.fullmatch(r"[a-z_][a-z0-9_-]*", user), "Expected a dedicated service user")
    account = pwd.getpwnam(user)
    fingerprint = hashlib.sha256(b"bifrost-data-dir-v1\0" + bytes(data.resolve())).hexdigest()
    config = dict(uid=account.pw_uid, gid=account.pw_gid, data=str(data), port=port,
                  fingerprint=fingerprint)
    pid = int(ctl("show", SERVICE, "-p", "MainPID", "--value"))
    require(account.pw_uid and pid > 1 and Path(f"/proc/{pid}").stat().st_uid == account.pw_uid
            and Path(f"/proc/{pid}/exe").resolve() == binary and healthy(config, installed),
            "Check the running service, User, installation and admin port")
    require(data.is_dir() and data.stat().st_uid == account.pw_uid,
            "Data directory must belong to the service user")
    backup = ROOT / "bifrost.service.before-managed"
    created = [backup, PROGRAM, CONFIG, CURRENT, UNITS / SOCKET, UNITS / HANDLER]
    require(not any(os.path.lexists(path) for path in created),
            "Managed updater or conflicting files already present")
    old_link = LINK.readlink() if LINK.is_symlink() and LINK.resolve() == binary else None
    socket_unit = f"""[Socket]
ListenStream=/run/bifrost-upgrade.sock
SocketUser={user}
SocketMode=0600
Accept=yes
MaxConnections=4
RemoveOnStop=yes

[Install]
WantedBy=sockets.target
"""
    handler = f"""[Service]
ExecStart=/usr/bin/python3 -I {PROGRAM} serve
StandardInput=socket
StandardOutput=socket
StandardError=journal
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
UMask=0022
"""
    mode = stat.S_IMODE(unit.stat().st_mode)
    try:
        replace(backup, raw, 0o600)
        replace(PROGRAM, Path(__file__).read_bytes())
        replace(CONFIG, json.dumps(config).encode())
        switch(CURRENT, binary.parent)
        replace(UNITS / SOCKET, socket_unit.encode())
        replace(UNITS / HANDLER, handler.encode())
        replace(unit, raw.replace(b"ExecStart=" + starts[0],
                                  b"ExecStart=" + bytes(CURRENT / "bifrost"), 1), mode)
        ctl("daemon-reload")
        require(str(CURRENT / "bifrost") in ctl("show", SERVICE, "-p", "ExecStart", "--value"),
                "Unexpected ExecStart override")
        ctl("enable", "--now", SOCKET)
        require(ctl("is-active", SOCKET) == "active", "Upgrade socket did not start")
        if old_link is not None:
            switch(LINK, CURRENT / "bifrost")
    except Exception:
        replace(unit, raw, mode)
        subprocess.run(["/usr/bin/systemctl", "disable", "--now", SOCKET], check=False)
        for path in created:
            path.unlink(missing_ok=True)
        ctl("daemon-reload")
        raise
    print(f"Enabled {SOCKET} for {user}. Run {CURRENT}/bifrost upgrade")


def main():
    args = argparse.ArgumentParser(description=__doc__)
    commands = args.add_subparsers(dest="action", required=True)
    installer = commands.add_parser("install")
    installer.add_argument("--data-dir", required=True, type=Path)
    installer.add_argument("--port", type=int, required=True)
    commands.add_parser("serve")
    commands.add_parser("report")
    options = args.parse_args()
    if options.action == "install":
        install(options.data_dir, options.port)
    elif options.action == "report":
        require(os.geteuid() != 0, "Refusing to write user state as root")
        report(*json.load(sys.stdin))
    else:
        with socket.socket(fileno=0) as conn:
            try:
                reply = "OK " + serve(conn)
            except Exception as error:
                print(f"Upgrade failed: {error}", file=sys.stderr)
                reply = "ERROR " + str(error)
            try:
                conn.sendall((reply + "\n").encode())
            except OSError:
                # The old web worker normally exits with its systemd cgroup.
                pass


if __name__ == "__main__":
    main()

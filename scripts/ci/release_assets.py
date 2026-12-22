"""Validate the complete Bifrost release before exposing any downloads."""

import hashlib
import os
from pathlib import Path
import shutil
import sys

LINUX = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "armv7-unknown-linux-gnueabihf", "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
)
MAC = ("x86_64-apple-darwin", "aarch64-apple-darwin")
WINDOWS = ("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")


def expected(tag):
    for target in LINUX + MAC + WINDOWS:
        for ext in (("zip",) if target in WINDOWS else ("tar.gz", "tar.xz")):
            yield Path(f"cli-{target}", f"bifrost-{tag}-{target}.{ext}")
        if target not in LINUX:
            ext = "dmg" if target in MAC else "msi"
            yield Path(f"desktop-{target}", f"bifrost-desktop-{tag}-{target}.{ext}")


def verify_checksum(record, digest, name):
    # GNU sha256sum marks binary mode with "*" (notably in Windows Git Bash).
    if record.rstrip("\r\n") not in (f"{digest}  {name}", f"{digest} *{name}"):
        raise ValueError(f"Incorrect checksum or filename: {name}")


def collect(tag, source, destination):
    digests = {}
    for relative in expected(tag):
        path = source / relative
        if not path.is_file() or not path.stat().st_size:
            raise ValueError(f"Missing or empty asset: {path}")
        with path.open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        checksum = path.with_name(path.name + ".sha256")
        verify_checksum(checksum.read_text(), digest, path.name)
        digests[path.name] = digest

    destination.mkdir()
    for relative in expected(tag):
        shutil.copyfile(source / relative, destination / relative.name)
    (destination / f"bifrost-{tag}-checksums.txt").write_text(
        "".join(f"{digest}  {name}\n" for name, digest in sorted(digests.items()))
    )
    outputs = {}
    for arch, target in zip(("intel", "arm"), MAC):
        outputs[f"{arch}_sha"] = digests[f"bifrost-{tag}-{target}.tar.gz"]
        outputs[f"desktop_{arch}_sha"] = digests[f"bifrost-desktop-{tag}-{target}.dmg"]
    return outputs


if __name__ == "__main__":
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        for key, value in collect(sys.argv[1], Path("artifacts"), Path("release")).items():
            print(f"{key}={value}", file=output)

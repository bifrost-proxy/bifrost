"""Update Bifrost's package versions without rewriting dependency requirements."""

from pathlib import Path
import re
import sys
import tomllib


def bump(path: Path, version: str) -> bytes:
    original = path.read_bytes()
    text = original.decode("utf-8")
    expected = tomllib.loads(text)
    package = expected["workspace"]["package"] if path == Path("Cargo.toml") else expected["package"]
    current = package.get("version")
    if current == {"workspace": True} or current == version:
        return original

    if not isinstance(current, str):
        raise ValueError(f"{path.as_posix()}: missing or unsupported package version")

    # Preserve formatting and comments. Only accept an edit whose parsed TOML
    # changes exactly the requested field, even if a dependency has the same version.
    package["version"] = version
    pattern = rf"""(?m)^[ \t]*version[ \t]*=[ \t]*(["'])({re.escape(current)})\1"""
    for match in re.finditer(pattern, text):
        updated = text[:match.start(2)] + version + text[match.end(2):]
        if tomllib.loads(updated) == expected:
            return updated.encode("utf-8")
    raise ValueError(f"{path}: could not safely update package version")


def main(version: str) -> None:
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", version):
        raise ValueError("Invalid release version")

    manifests = [
        Path("Cargo.toml"),
        *sorted(Path("crates").glob("*/Cargo.toml")),
        Path("desktop/src-tauri/Cargo.toml"),
    ]
    # Validate all edits before writing any manifest.
    updates = {path: bump(path, version) for path in manifests}
    for path, content in updates.items():
        if content != path.read_bytes():
            path.write_bytes(content)


if __name__ == "__main__":
    main(sys.argv[1])

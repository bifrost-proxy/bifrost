"""Flag changes to upstream chrono that Cargo cannot see through our path dependency."""

import hashlib
import json
from pathlib import Path
import sys
import tomllib

# Reviewed against vendor/bifrost-chrono/BIFROST.md. Update only after review.
REVIEWED = {
    "RUSTSEC-2020-0159": "bd99077cb9917d331d410f7b057f48cc2e74f0419944e46ebc30405ff406c961",
    "RUSTSEC-2026-0543": "18424c6a155f754151a55ce9fb73376bf66f3709d81750d921f5293da91ccc59",
}
SOURCE = "5431821880927e54cba8ee9780c01a498b96e7ae3e8fc9916bdd85c073c1e8cb"


def review(db: Path, index: Path, version: str) -> list[str]:
    notices = {
        p.stem: hashlib.sha256(p.read_bytes()).hexdigest()
        for p in (db / "crates/chrono").glob("RUSTSEC-*.md")
    }
    issues = [
        f"Review chrono advisory {key}"
        for key in sorted(notices.keys() | REVIEWED.keys())
        if notices.get(key) != REVIEWED.get(key)
    ]
    releases = [json.loads(line) for line in index.read_text().splitlines()]
    source = next((r for r in releases if r["vers"] == version), None)
    if not source or source["yanked"] or source["cksum"] != SOURCE:
        issues.append(f"Check origin and availability of chrono {version}")
    for release in releases:
        other = release["vers"]
        if "-" not in other and not release["yanked"] and (
            tuple(map(int, other.split("."))) > tuple(map(int, version.split(".")))
        ):
            issues.append(f"Review upstream chrono {other} for backports")
    return issues


if __name__ == "__main__":
    manifest = Path(__file__).resolve().parents[2] / "vendor/bifrost-chrono/Cargo.toml"
    current = tomllib.loads(manifest.read_text())["package"]["version"]
    findings = review(Path(sys.argv[1]), Path(sys.argv[2]), current)
    if findings:
        sys.exit("\n".join(findings))
    print(f"chrono {current} source and reviewed advisories unchanged")

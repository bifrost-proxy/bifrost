#!/usr/bin/env python3
"""Quarantine incomplete LLVM raw profiles before coverage report generation."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
import shutil
import subprocess
from pathlib import Path


BATCH_THRESHOLD = 16
BATCH_SIZE = 256


def _is_single_profile_valid(llvm_profdata: str, profile: Path) -> bool:
    result = subprocess.run(
        [llvm_profdata, "show", str(profile)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.returncode == 0


def _is_batch_valid(llvm_profdata: str, batch: list[Path]) -> bool:
    result = subprocess.run(
        [llvm_profdata, "merge", "--sparse", "-o", os.devnull, *(str(p) for p in batch)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.returncode == 0


def _find_invalid_in_batch(llvm_profdata: str, batch: list[Path]) -> list[Path]:
    if not batch:
        return []
    if len(batch) < BATCH_THRESHOLD:
        return [p for p in batch if not _is_single_profile_valid(llvm_profdata, p)]
    if _is_batch_valid(llvm_profdata, batch):
        return []
    mid = len(batch) // 2
    return (
        _find_invalid_in_batch(llvm_profdata, batch[:mid])
        + _find_invalid_in_batch(llvm_profdata, batch[mid:])
    )


def sanitize(profile_root: Path, llvm_profdata: str) -> dict[str, object]:
    profiles = sorted(profile_root.rglob("*.profraw"))
    quarantine = profile_root / "corrupt"
    candidates = [p for p in profiles if quarantine not in p.parents]
    invalid_paths: list[Path] = []
    if len(candidates) < BATCH_THRESHOLD:
        for profile in candidates:
            if not _is_single_profile_valid(llvm_profdata, profile):
                invalid_paths.append(profile)
    else:
        chunks = [
            candidates[i : i + BATCH_SIZE]
            for i in range(0, len(candidates), BATCH_SIZE)
        ]
        workers = min(len(chunks), max(1, os.cpu_count() or 4))
        with ThreadPoolExecutor(max_workers=workers) as pool:
            for chunk_invalid in pool.map(
                lambda chunk: _find_invalid_in_batch(llvm_profdata, chunk),
                chunks,
            ):
                invalid_paths.extend(chunk_invalid)

    invalid: list[str] = []
    for profile in invalid_paths:
        quarantine.mkdir(parents=True, exist_ok=True)
        destination = quarantine / profile.name
        counter = 1
        while destination.exists():
            destination = quarantine / f"{profile.stem}-{counter}{profile.suffix}"
            counter += 1
        shutil.move(str(profile), destination)
        invalid.append(str(profile.relative_to(profile_root)))
    return {
        "checked": len(profiles),
        "quarantined": len(invalid),
        "invalid_profiles": invalid,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("profile_root", type=Path)
    parser.add_argument("--llvm-profdata", required=True)
    parser.add_argument("--json-output", type=Path)
    args = parser.parse_args()
    result = sanitize(args.profile_root, args.llvm_profdata)
    if args.json_output:
        args.json_output.parent.mkdir(parents=True, exist_ok=True)
        args.json_output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(
        f"Validated {result['checked']} LLVM profiles; "
        f"quarantined {result['quarantined']} incomplete profile(s)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

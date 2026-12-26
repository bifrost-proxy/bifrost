#!/usr/bin/env python3
"""Fast static preflight guardrails for local development and CI.

Checks:
  1. Bounded-module line-count limits (<= 1500 lines) parsed directly from
     e2e-tests/tests/test_upgrade_restart_e2e.sh so violations fail in <0.1s
     instead of after 20+ minutes in E2E shell CI.
  2. Static Windows pitfall guard on changed Rust test files: rejects
     hardcoded Unix "/tmp/..." path literals in cross-platform Rust tests
     (outside #[cfg(unix)] / #[cfg(target_os = "macos"|"linux")] /
     #[cfg(not(windows))]) unless annotated with `// windows-pitfall-ok`.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Sequence


REPO_ROOT = Path(__file__).resolve().parents[2]
UPGRADE_E2E_REL = "e2e-tests/tests/test_upgrade_restart_e2e.sh"

LOCAL_PATH_RE = re.compile(
    r'^\s*local\s+([A-Za-z_][A-Za-z0-9_]*)="\$\{PROJECT_DIR\}/([^"]+)"\s*$'
)
WC_LIMIT_RE = re.compile(
    r'\[\s*"\$\(wc -l <"\$([A-Za-z_][A-Za-z0-9_]*)"\)"\s*-le\s*([0-9]+)\s*\]'
)

RUST_TEST_FILE_RE = re.compile(
    r"^(?:crates/[^/]+/tests/.+\.rs|"
    r"(?:crates/[^/]+/src|desktop/src-tauri/src)/(?:.*/)?tests\.rs|"
    r"(?:crates/[^/]+/src|desktop/src-tauri/src)/(?:.*/)?tests/.+\.rs|"
    r"(?:crates/[^/]+/src|desktop/src-tauri/src)/.+_tests?\.rs)$"
)
CFG_ATTR_RE = re.compile(r"#\[cfg\(([^]]+)\)\]")
NOT_WINDOWS_RE = re.compile(r'not\(\s*(?:windows|target_os\s*=\s*"windows")\s*\)')
UNIX_TARGET_RE = re.compile(r'\bunix\b|target_os\s*=\s*"(?:macos|linux)"')
WINDOWS_TARGET_RE = re.compile(r'\bwindows\b|target_os\s*=\s*"windows"')
TEST_ATTR_RE = re.compile(
    r"#\[(?:cfg\(\s*test\s*\)|(?:[A-Za-z0-9_]+::)*test\b|rstest\b)"
)
HARDCODED_TMP_LITERAL_RE = re.compile(
    r'(?<![A-Za-z0-9_:/])(?:r#*)?"/tmp(?:/[^"]*)?"'
)


def is_unix_only_cfg(code: str) -> bool:
    """Return True if a line contains a #[cfg(...)] attribute that excludes Windows."""
    for match in CFG_ATTR_RE.finditer(code):
        inner = match.group(1)
        if NOT_WINDOWS_RE.search(inner):
            return True
        if UNIX_TARGET_RE.search(inner) and not WINDOWS_TARGET_RE.search(inner):
            return True
    return False


def parse_bounded_module_rules(upgrade_e2e_path: Path) -> list[tuple[str, int]]:
    """Extract the exact (relative_path, max_lines) contract from test_upgrade_restart_e2e.sh."""
    source = upgrade_e2e_path.read_text(encoding="utf-8")
    marker = "test_upgrade_review_feedback_contracts()"
    if marker not in source:
        raise RuntimeError(
            f"Cannot find {marker} in {upgrade_e2e_path}; bounded-module parser needs update"
        )
    section = source.split(marker, 1)[1]
    section = section.split("\n}\n", 1)[0]

    var_paths: dict[str, str] = {}
    for line in section.splitlines():
        match = LOCAL_PATH_RE.match(line)
        if match:
            var_paths[match.group(1)] = match.group(2)

    rules: list[tuple[str, int]] = []
    seen: set[str] = set()
    for match in WC_LIMIT_RE.finditer(section):
        var_name, limit_str = match.group(1), match.group(2)
        rel_path = var_paths.get(var_name)
        if rel_path is None:
            raise RuntimeError(
                f"Bounded-module assertion references unknown variable ${var_name} in {upgrade_e2e_path}"
            )
        if rel_path not in seen:
            seen.add(rel_path)
            rules.append((rel_path, int(limit_str)))

    if len(rules) < 15:
        raise RuntimeError(
            f"Expected at least 15 bounded-module assertions in {upgrade_e2e_path}, parsed {len(rules)}"
        )
    return rules


def count_lines_wc(path: Path) -> int:
    """Match POSIX `wc -l`: count newline bytes."""
    return path.read_bytes().count(b"\n")


def check_bounded_modules(repo_root: Path = REPO_ROOT) -> tuple[int, list[str]]:
    rules = parse_bounded_module_rules(repo_root / UPGRADE_E2E_REL)
    violations: list[str] = []
    for rel_path, max_lines in rules:
        full_path = repo_root / rel_path
        if not full_path.is_file():
            violations.append(f"{rel_path}: missing file required by {UPGRADE_E2E_REL}")
            continue
        actual = count_lines_wc(full_path)
        if actual > max_lines:
            violations.append(
                f"{rel_path}: {actual} lines exceeds <= {max_lines} line limit "
                f"(enforced by {UPGRADE_E2E_REL})"
            )
    return len(rules), violations


def _git(repo_root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
    )


def resolve_base_ref(repo_root: Path, explicit: str | None) -> str | None:
    candidates = [explicit, os.environ.get("PREFLIGHT_BASE_REF"), "origin/main", "main", "HEAD"]
    for candidate in candidates:
        if not candidate:
            continue
        if _git(repo_root, "rev-parse", "--verify", "--quiet", candidate).returncode == 0:
            return candidate
        if explicit and candidate == explicit:
            raise RuntimeError(f"base ref does not exist: {candidate}")
    return None


HUNK_HEADER_RE = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def changed_rust_lines(
    repo_root: Path, base_ref: str | None, *, committed: bool
) -> dict[str, set[int] | None]:
    """Return {rel_path: set_of_added_line_numbers_or_None_for_whole_file}."""
    selected: dict[str, set[int] | None] = {}
    if base_ref:
        mb = _git(repo_root, "merge-base", base_ref, "HEAD")
        diff_base = mb.stdout.strip() if mb.returncode == 0 and mb.stdout.strip() else base_ref
        revision = f"{base_ref}...HEAD" if committed else diff_base
        diff = _git(
            repo_root,
            "diff",
            "-U0",
            "--diff-filter=AM",
            revision,
            "--",
            "crates/**/*.rs",
            "desktop/src-tauri/src/**/*.rs",
        )
        if diff.returncode == 0:
            current_file: str | None = None
            for line in diff.stdout.splitlines():
                if line.startswith("+++ b/"):
                    candidate = line[6:]
                    if candidate.endswith(".rs"):
                        current_file = candidate
                        selected.setdefault(current_file, set())
                    else:
                        current_file = None
                elif current_file is not None and line.startswith("@@ "):
                    match = HUNK_HEADER_RE.match(line)
                    if match:
                        start = int(match.group(1))
                        count = int(match.group(2)) if match.group(2) is not None else 1
                        lines_set = selected[current_file]
                        if lines_set is not None and count > 0:
                            lines_set.update(range(start, start + count))
    if not committed:
        untracked = _git(
            repo_root,
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            "crates/**/*.rs",
            "desktop/src-tauri/src/**/*.rs",
        )
        if untracked.returncode == 0:
            for path in untracked.stdout.splitlines():
                if path.endswith(".rs"):
                    selected[path] = None
    return dict(sorted(selected.items()))


def strip_line_comment_and_count_braces(line: str) -> tuple[str, int, int]:
    """Strip `//` line comments outside string/char literals and count `{` and `}`."""
    out: list[str] = []
    opens = 0
    closes = 0
    i = 0
    n = len(line)
    in_string = False
    raw_hashes: int | None = None

    while i < n:
        ch = line[i]
        if raw_hashes is not None:
            out.append(ch)
            if ch == '"' and line[i + 1 : i + 1 + raw_hashes] == "#" * raw_hashes:
                out.append("#" * raw_hashes)
                i += 1 + raw_hashes
                raw_hashes = None
                continue
            i += 1
            continue

        if in_string:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(line[i + 1])
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue

        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            break

        if ch == "r" and i + 1 < n and line[i + 1] in ('"', "#"):
            j = i + 1
            while j < n and line[j] == "#":
                j += 1
            if j < n and line[j] == '"':
                raw_hashes = j - (i + 1)
                out.append(line[i : j + 1])
                i = j + 1
                continue

        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
            continue

        if ch == "{":
            opens += 1
        elif ch == "}":
            closes += 1
        out.append(ch)
        i += 1

    return "".join(out), opens, closes


def is_rust_test_file(rel_path: str) -> bool:
    return bool(RUST_TEST_FILE_RE.match(rel_path.replace("\\", "/")))


def scan_rust_file_for_windows_pitfalls(
    rel_path: str, source: str, *, only_lines: set[int] | None = None
) -> list[str]:
    """Return violations for hardcoded Unix /tmp literals in cross-platform Rust tests."""
    whole_file_is_test = is_rust_test_file(rel_path)
    violations: list[str] = []

    brace_depth = 0
    in_block_comment = 0
    test_depths: list[int] = []
    unix_depths: list[int] = []
    pending_test = False
    pending_unix = False

    for line_no, raw_line in enumerate(source.splitlines(), start=1):
        # Basic block comment skipping for /* ... */ lines.
        stripped = raw_line.strip()
        if in_block_comment > 0:
            in_block_comment += raw_line.count("/*") - raw_line.count("*/")
            if in_block_comment < 0:
                in_block_comment = 0
            continue
        if stripped.startswith("/*"):
            in_block_comment = raw_line.count("/*") - raw_line.count("*/")
            if in_block_comment < 0:
                in_block_comment = 0
            continue

        has_opt_out = "windows-pitfall-ok" in raw_line
        code, opens, closes = strip_line_comment_and_count_braces(raw_line)
        code_stripped = code.strip()

        if is_unix_only_cfg(code):
            pending_unix = True
        if TEST_ATTR_RE.search(code):
            pending_test = True

        # Determine whether this line itself opens a pending #[cfg(test)] / #[test] / #[cfg(unix)] block.
        opening_test_block = pending_test and opens > 0
        opening_unix_block = pending_unix and opens > 0
        if opening_test_block:
            test_depths.append(brace_depth)
            pending_test = False
        if opening_unix_block:
            unix_depths.append(brace_depth)
            pending_unix = False

        in_test_scope = whole_file_is_test or bool(test_depths) or opening_test_block
        in_unix_scope = bool(unix_depths) or opening_unix_block or pending_unix

        if (
            (only_lines is None or line_no in only_lines)
            and in_test_scope
            and not in_unix_scope
            and not has_opt_out
            and HARDCODED_TMP_LITERAL_RE.search(code)
        ):
            violations.append(
                f"{rel_path}:{line_no}: hardcoded Unix /tmp path literal in cross-platform Rust test: {code_stripped}"
            )

        # Semicolon-terminated item (e.g. `#[cfg(unix)] mod unix_tests;` or `const ...;`)
        # clears pending attributes that never opened a block.
        if opens == 0 and code_stripped.endswith(";"):
            pending_test = False
            pending_unix = False

        brace_depth = max(0, brace_depth + opens - closes)
        while test_depths and brace_depth <= test_depths[-1]:
            test_depths.pop()
        while unix_depths and brace_depth <= unix_depths[-1]:
            unix_depths.pop()

    return violations


def check_windows_pitfalls(
    repo_root: Path = REPO_ROOT,
    *,
    base_ref: str | None = None,
    committed: bool = False,
    explicit_files: Sequence[str] | None = None,
) -> tuple[int, list[str]]:
    if explicit_files is not None:
        file_lines: dict[str, set[int] | None] = {
            f: None for f in explicit_files if f.endswith(".rs")
        }
    else:
        resolved_base = resolve_base_ref(repo_root, base_ref)
        file_lines = changed_rust_lines(repo_root, resolved_base, committed=committed)

    violations: list[str] = []
    checked = 0
    for rel_path, only_lines in file_lines.items():
        full_path = repo_root / rel_path
        if not full_path.is_file():
            continue
        checked += 1
        source = full_path.read_text(encoding="utf-8", errors="replace")
        violations.extend(
            scan_rust_file_for_windows_pitfalls(rel_path, source, only_lines=only_lines)
        )
    return checked, violations


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--bounded-modules",
        action="store_true",
        help="run only the bounded-module <= 1500 lines check",
    )
    parser.add_argument(
        "--windows-pitfalls",
        action="store_true",
        help="run only the static Windows /tmp pitfall check on changed Rust tests",
    )
    parser.add_argument(
        "--base-ref",
        help="git base ref for changed-file detection (default: origin/main -> main -> HEAD)",
    )
    parser.add_argument(
        "--committed",
        action="store_true",
        help="compare base...HEAD only (CI mode) instead of working tree",
    )
    parser.add_argument(
        "--files",
        nargs="*",
        help="explicit Rust file paths (relative to repo root) to scan for Windows pitfalls",
    )
    args = parser.parse_args(argv)

    run_bounded = args.bounded_modules or not args.windows_pitfalls
    run_windows = args.windows_pitfalls or not args.bounded_modules
    had_error = False

    if run_bounded:
        checked_count, violations = check_bounded_modules(REPO_ROOT)
        if violations:
            had_error = True
            print("Bounded modules (<=1500 lines): FAIL", file=sys.stderr)
            for item in violations:
                print(f"  - {item}", file=sys.stderr)
        else:
            print(f"Bounded modules (<=1500 lines): PASS ({checked_count} files)")

    if run_windows:
        checked_rust, violations = check_windows_pitfalls(
            REPO_ROOT,
            base_ref=args.base_ref,
            committed=args.committed,
            explicit_files=args.files,
        )
        if violations:
            had_error = True
            print("Windows Rust test pitfall check: FAIL", file=sys.stderr)
            for item in violations:
                print(f"  - {item}", file=sys.stderr)
            print(
                "Hint: use std::env::temp_dir() or tempfile::tempdir(), gate Unix-only tests "
                "with #[cfg(unix)], or annotate intentional mock path strings with `// windows-pitfall-ok`.",
                file=sys.stderr,
            )
        else:
            print(
                f"Windows Rust test pitfall check: PASS ({checked_rust} changed Rust file(s) scanned)"
            )

    return 1 if had_error else 0


if __name__ == "__main__":
    raise SystemExit(main())

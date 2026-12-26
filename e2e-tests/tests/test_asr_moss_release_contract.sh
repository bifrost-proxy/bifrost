#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

python3 - <<'PY'
from pathlib import Path
import importlib.util
import re
import sys
import types

release_path = Path(".github/workflows/release.yml")
runtime_release_path = Path(".github/workflows/moss-runtime-release.yml")
runtime_path = Path("crates/bifrost-admin/src/handlers/asr_jobs/moss_joint.rs")
runtime_version_path = Path("scripts/asr/moss-runtime-version.txt")
runtime_builder_path = Path("scripts/ci/build-moss-release-runtime.sh")
version_check_path = Path("crates/bifrost-core/src/version_check.rs")
npm_publish_path = Path("scripts/npm-publish.mjs")
requirements_path = Path("scripts/asr/moss-mlx-requirements.txt")
runner_path = Path("scripts/asr/moss_mlx_runner.py")
patch_path = Path("scripts/asr/mlx-audio-moss-quantized-conv.patch")
packager_path = Path("scripts/ci/package-moss-release-runtime.sh")
packager_test_path = Path("scripts/ci/test-package-moss-release-runtime.sh")
core_guard_path = Path("scripts/ci/check-macos-release-core-payload.sh")
core_guard_test_path = Path("scripts/ci/test-macos-release-core-payload.sh")
ci_path = Path(".github/workflows/ci.yml")

release = release_path.read_text(encoding="utf-8")
runtime_release = runtime_release_path.read_text(encoding="utf-8")
runtime = runtime_path.read_text(encoding="utf-8")
runtime_version = runtime_version_path.read_text(encoding="utf-8").strip()
runtime_builder = runtime_builder_path.read_text(encoding="utf-8")
version_check = version_check_path.read_text(encoding="utf-8")
npm_publish = npm_publish_path.read_text(encoding="utf-8")
requirements = requirements_path.read_text(encoding="utf-8")
runner = runner_path.read_text(encoding="utf-8")
packager = packager_path.read_text(encoding="utf-8")
ci = ci_path.read_text(encoding="utf-8")


def require(condition: bool, message: str) -> None:
    if not condition:
        raise SystemExit(f"MOSS release contract failed: {message}")


def capture(text: str, pattern: str, label: str) -> str:
    match = re.search(pattern, text, re.MULTILINE | re.DOTALL)
    require(match is not None, f"cannot find {label}")
    return match.group(1)


source_commit = capture(runtime_builder, r'SOURCE_COMMIT="([0-9a-f]{40})"', "MLX-Audio source commit")
model_commit = capture(runtime_builder, r'MODEL_COMMIT="([0-9a-f]{40})"', "model snapshot commit")
python_archive = capture(
    runtime_builder,
    r'PYTHON_ARCHIVE="([^"]+)"',
    "standalone Python archive",
)
python_sha = capture(
    runtime_builder,
    r'PYTHON_SHA256="([0-9a-f]{64})"',
    "standalone Python checksum",
)
model_url = capture(runtime, r'const MOSS_MODEL_URL: &str =\s*"([^"]+)";', "model URL")
model_bytes = capture(runtime, r'const MOSS_MODEL_BYTES: u64 = ([0-9_]+);', "model byte length")
model_sha = capture(
    runtime,
    r'const MOSS_MODEL_SHA256: &str =\s*"([0-9a-f]{64})";',
    "model SHA-256",
)
required_block = capture(
    runtime,
    r'const MOSS_MODEL_REQUIRED_FILES: &\[&str\] = &\[(.*?)\];',
    "required model metadata",
)
required_files = set(re.findall(r'"([^"]+)"', required_block))
download_block = capture(
    runtime_builder,
    r'for file in \\\s*(.*?)\s*; do\s*\n\s*curl --fail',
    "release model metadata download list",
)
download_files = set(download_block.replace("\\", " ").split())

require(source_commit == "64e8416c303fb3b3463dab8eb4ebd78c55a87c1a", "MLX-Audio commit drifted")
require(
    python_archive == "cpython-3.12.13+20260510-aarch64-apple-darwin-install_only_stripped.tar.gz",
    "MOSS runtime must use the pinned relocatable Python 3.12 arm64 archive",
)
require(python_sha == "55bc1a5edbc8ac4da0081f4f5731ed2d1ed10c57cb37a820b2a0dbc7cad742e9", "standalone Python checksum drifted")
require(model_commit in model_url, "runtime model URL and release snapshot disagree")
require(model_url.endswith("/model.safetensors"), "runtime no longer downloads the pinned weight")
require(model_bytes.replace("_", "") == "1258427442", "model byte-length guard drifted")
require(model_sha == "469a8969e6b70c8b276411eca54a355a27de9ed6794f738dab53f4ffd3c83190", "model checksum guard drifted")
require(required_files <= download_files, "release archive omits required model metadata")
require("model.safetensors" not in download_files, "runtime archive must not duplicate the separately verified 1.2 GB weight")
require("model weights must be downloaded on demand" in packager, "runtime packager does not reject bundled model weights")

requirements_lines = [
    line.strip()
    for line in requirements.splitlines()
    if line.strip() and not line.lstrip().startswith("#")
]
require(requirements_lines, "pinned Python requirements are empty")
require(all(re.fullmatch(r"[A-Za-z0-9_.-]+==[^=\s]+", line) for line in requirements_lines), "every Python requirement must use an exact version")
# GHSA-6q48-6c7w-9gw2: emSign roots were removed in certifi 2026.10.18.
certifi_version = capture(requirements, r"^certifi==([0-9]+\.[0-9]+\.[0-9]+)$", "certifi pin")
require(tuple(map(int, certifi_version.split("."))) >= (2026, 10, 18), "certifi still trusts the compromised emSign CA chain")
require(tuple(map(int, runtime_version.split("."))) >= (1, 0, 1), "certifi fix must use a new runtime release so installed 1.0.0 assets are invalidated")
require('/../../scripts/asr/moss-runtime-version.txt' in runtime, "initializer must share the runtime release version source")

require(patch_path.is_file(), "pinned MLX-Audio compatibility patch is missing")
require(f'git -C "$SOURCE_DIR" fetch --depth 1 origin "$SOURCE_COMMIT"' in runtime_builder, "runtime builder does not fetch the pinned source commit")
require('git -C "$SOURCE_DIR" apply --unidiff-zero' in runtime_builder, "runtime builder does not apply the compatibility patch")
require('scripts/ci/package-moss-release-runtime.sh' in runtime_builder, "runtime builder does not use the shared MOSS packager")
require('moss_mlx_runner.py" --self-test' in packager, "shared packager does not smoke-test the runtime")
require('ditto -x -k "$OUTPUT_ZIP"' in packager, "shared packager does not extract the completed archive")
require('EXTRACTED_RUNTIME_ROOT/runtime/moss_mlx_runner.py" --self-test' in packager, "shared packager does not self-test the extracted runtime")
require("PYTHONNOUSERSITE=1" in packager and "HF_HUB_OFFLINE" in runner, "packaged runtime is not isolated from user/network state")
require("stream_generate(" in runner, "runner does not inspect generation before spending the full token budget")
require("EARLY_PROTOCOL_TOKEN_LIMIT = 256" in runner, "runner early protocol guard drifted")
require("STARTED_SEGMENT_TOKEN_LIMIT = 1024" in runner, "runner started-segment guard drifted")
require("moss_remaining_runtime_budget" in runtime, "runtime no longer applies the end-to-end 0.5x budget")
require("validate_moss_audio_input" in runtime, "runtime no longer rejects wasteful audio before MLX startup")
require("moss_failure_is_non_retryable_for_unchanged_source" in runtime, "deterministic MOSS failures will be retried forever")
require("transcript_is_degenerate" in runner, "runner no longer rejects obvious autoregressive loops")

spec = importlib.util.spec_from_file_location("moss_mlx_runner_contract", runner_path)
require(spec is not None and spec.loader is not None, "cannot load MOSS runner module")
runner_module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner_module)
require(
    runner_module.parse_protocol_segments("[0.10][S01]hello[1.20]")
    == [{"start": 0.1, "end": 1.2, "speaker": "S01", "text": "hello"}],
    "runner protocol parser lost timestamps or speaker labels",
)
require(
    runner_module.parse_protocol_segments("[0.10][S01]zero duration[0.10]") == [],
    "runner accepts zero-duration speaker segments",
)
require(
    runner_module.transcript_is_degenerate(
        [{"start": 0.0, "end": 1.0, "speaker": "S01", "text": "嗯" * 100}]
    ),
    "runner accepts an obvious repetitive decoding loop",
)
require(
    runner_module.protocol_guard_token_limit("unstructured output") == 256,
    "malformed protocol no longer uses the short guard",
)
require(
    runner_module.protocol_guard_token_limit("[0.10][S01]long first turn") == 1024,
    "valid started protocol is still killed by the short guard",
)

sample_utils = types.ModuleType("mlx_lm.sample_utils")
sample_utils.make_sampler = lambda _temperature: object()
mlx_lm = types.ModuleType("mlx_lm")
mlx_lm.sample_utils = sample_utils
sys.modules["mlx_lm"] = mlx_lm
sys.modules["mlx_lm.sample_utils"] = sample_utils

class FakeTokenizer:
    def __init__(self, text):
        self.text = text

    def decode(self, _tokens, **_kwargs):
        return self.text

class FakeModel:
    def __init__(self, text, token_count):
        self._tokenizer = FakeTokenizer(text)
        self.token_count = token_count

    def stream_generate(self, *_args, **_kwargs):
        for token in range(self.token_count):
            yield token, None

valid, valid_finish_reason = runner_module.generate_protocol_segments(
    FakeModel("[0.10][S01]hello[1.20]", 32),
    Path("fixture.wav"),
    max_tokens=100,
    prompt="protocol",
)
require(valid[0]["speaker"] == "S01", "valid streaming protocol output was rejected")
require(valid_finish_reason == "completed", "short valid output did not report completion")
limited, limited_finish_reason = runner_module.generate_protocol_segments(
    FakeModel("[0.10][S01]partial[1.20]", 32),
    Path("fixture.wav"),
    max_tokens=32,
    prompt="protocol",
)
require(limited[0]["speaker"] == "S01", "length-limited fixture lost its segment")
require(limited_finish_reason == "length", "max-token termination was not preserved")
try:
    runner_module.generate_protocol_segments(
        FakeModel("unstructured output", 512),
        Path("fixture.wav"),
        max_tokens=512,
        prompt="protocol",
    )
except RuntimeError as error:
    require("before 256 generated tokens" in str(error), "invalid protocol did not use bounded early abort")
else:
    require(False, "invalid protocol consumed the unbounded generation path")

try:
    runner_module.generate_protocol_segments(
        FakeModel("[0.10][S01]long first turn", 2048),
        Path("fixture.wav"),
        max_tokens=2048,
        prompt="protocol",
    )
except RuntimeError as error:
    require("before 1024 generated tokens" in str(error), "started protocol did not use the bounded extended guard")
else:
    require(False, "incomplete started protocol consumed the unbounded generation path")

require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", runtime_version) is not None, "independent runtime version is not stable semver")
require('tags:\n      - "moss-runtime-v*"' in runtime_release, "independent runtime tag trigger is missing")
require('bash scripts/ci/build-moss-release-runtime.sh' in runtime_release, "independent workflow does not call the runtime builder")
require('Publish independent runtime release' in runtime_release, "independent workflow does not publish a GitHub Release")
require('make_latest: false' in runtime_release, "independent runtime release can replace the Bifrost Latest release")
require('model weights are intentionally excluded' in runtime_release.lower(), "runtime release does not document dynamic model delivery")
require('actions/setup-python' not in runtime_release, "runtime workflow must not copy a hosted-toolcache Python")
require('DISPATCH_RUNTIME_VERSION: ${{ inputs.runtime_version }}' in runtime_release, "workflow dispatch input is interpolated directly into the shell")
require('Build MOSS joint transcription runtime' not in release, "core release still builds the MOSS runtime")
require('build-moss-release-runtime.sh' not in release, "core release still invokes the MOSS runtime builder")
require('moss-joint-runtime-v' not in release, "core release still names or uploads a MOSS runtime asset")
require("if: needs.prepare.outputs.is_prerelease != 'true'" in release, "prerelease can overwrite stable Homebrew formula or cask")
require('VERSION.includes("-") ? "next" : "latest"' in npm_publish, "prerelease can overwrite npm latest dist-tag")
require('"{MOSS_RUNTIME_ASSET_STEM}-v{}-aarch64-apple-darwin.zip"' in runtime, "runtime asset name drifted")
require('moss_runtime_version()' in runtime, "initializer does not use the independent runtime version")
require('moss-runtime-v{}' in runtime, "initializer does not use the independent runtime release tag")
require('.sha256' in runtime and 'moss_runtime_checksum_url' in runtime, "initializer does not use the independent checksum asset")
require('runtime_version: moss_runtime_version().to_string()' in runtime, "verification marker does not record the installed runtime version")
require('marker.runtime_version == moss_runtime_version()' in runtime, "runtime version changes do not invalidate stale installed assets")
ensure_start = runtime.index("async fn ensure_moss_joint_runtime_with_spec_and_progress(")
ensure_end = runtime.index("\nasync fn ensure_moss_joint_runtime(", ensure_start)
ensure_body = runtime[ensure_start:ensure_end]
marker_write = ensure_body.index("write_moss_verification_marker(asr_home, &paths, &model_spec)?;")
quarantine_cleanup = ensure_body.index("cleanup_moss_quarantined_resources(asr_home).await;")
require(marker_write < quarantine_cleanup, "obsolete MOSS quarantines are removed before the new marker is durable")
initializer_start = runtime.index("async fn initialize_moss_joint_runtime(")
initializer_body = runtime[initializer_start:ensure_start]
require("cleanup_moss_quarantined_resources" not in initializer_body, "failed MOSS initialization can delete rollback quarantines")
require("moss_quarantine_timestamp_is_valid" in runtime, "quarantine cleanup can match unowned user paths")
require("parse_runtime_checksum_manifest" in runtime, "runtime no longer verifies the release checksum manifest")
require("BIFROST_MOSS_RUNTIME_SHA256 is required with BIFROST_MOSS_RUNTIME_URL" in runtime, "custom runtime URL can bypass checksum verification")
require(packager_test_path.is_file(), "release packaging fixture test is missing")
require(core_guard_path.is_file(), "macOS core package guard is missing")
require(core_guard_test_path.is_file(), "macOS core package guard fixture is missing")
require("Verify macOS CLI core package stays lightweight" in release, "release does not gate the macOS CLI core package")
require('check-macos-release-core-payload.sh "${APP_PATH}"' in release, "release does not gate the macOS desktop app bundle")
require('check-macos-release-core-payload.sh "${DMG_PATH}"' in release, "release does not inspect the final macOS DMG")
require("moss-runtime-build" not in ci, "PR CI must not compile or build MOSS runtime")
require("moss-published-initialization" not in ci, "PR CI must not run MOSS runtime initialization")
require("moss_changed" not in ci, "PR CI must not trigger macOS builds on MOSS runtime changes")
require("build-moss-release-runtime.sh" not in ci, "PR CI must not invoke the MOSS runtime builder")
require("verify-moss-release-runtime.sh" not in ci, "PR CI must not verify MOSS runtime builds")
require("MOSS Runtime Release Contract (macOS)" not in ci, "PR CI release-contract job should not be named for MOSS runtime")
require("stable_bifrost_release_version" in version_check, "version check does not reject independent resource release tags")
require("GITHUB_RELEASES_API_LIST_URL" in version_check, "version check cannot recover from a polluted Latest release")
require("GITHUB_RELEASES_MAX_PAGES" not in version_check, "published release fallback still has a fixed page cap")
require("github_releases_api_list_url_from(base_url, page)" in version_check, "published release fallback does not request explicit pages")
require(
    "fetch_with_retry(&client, GITHUB_TAGS_API_URL)" not in version_check,
    "version check can still upgrade to an unpublished raw tag",
)
require("test-package-moss-release-runtime.sh" not in ci, "PR CI must not execute the MOSS runtime packager")
require("test-macos-release-core-payload.sh" in ci, "PR CI does not exercise the macOS core package guard")
require(ci.count("Verify macOS CLI binary stays lightweight") == 2, "PR CI does not gate both macOS CLI architectures")
require(ci.count('check-macos-release-core-payload.sh "${DMG_PATH}"') >= 1, "PR CI does not inspect its actual macOS DMG")

print(
    "PASS: MOSS release/runtime contract is aligned "
    f"(runtime={runtime_version}, python={python_archive.split('+')[0]}, "
    f"source={source_commit[:12]}, model={model_commit[:12]}, metadata={len(download_files)})"
)
PY

test "$(node scripts/npm-publish.mjs 0.0.159 --print-tag)" = "latest"
test "$(node scripts/npm-publish.mjs 0.0.159-beta.1 --print-tag)" = "next"

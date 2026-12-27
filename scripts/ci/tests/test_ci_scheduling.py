"""Regression checks for the CLI artifact dependency graph and fast-CI tiering."""
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = (ROOT / ".github/workflows/ci.yml").read_text()
JOBS = dict(re.findall(r"^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", WORKFLOW.split("\njobs:\n")[1],
                       re.MULTILINE | re.DOTALL))


def dependencies(job):
    match = re.search(r"^    needs: (.*)$", JOBS[job], re.MULTILINE)
    return set(match[1].strip("[]").split(", ")) if match else set()


class SchedulingTests(unittest.TestCase):
    def test_single_web_build_artifact_is_reused_by_downstream_rust_jobs(self):
        self.assertIn("build-web", JOBS)
        self.assertEqual(dependencies("build-web"), set())
        self.assertIn("name: web-dist", JOBS["build-web"])
        self.assertIn("path: web/dist", JOBS["build-web"])
        self.assertIn("name: web-dist-desktop", JOBS["build-web"])
        self.assertIn("path: web/dist-desktop", JOBS["build-web"])
        alias_anchors = {
            "build-macos-proxy-fixture": "steps: *macos-arm-cli-steps",
            "build-cli-windows-aarch64": "steps: *windows-cli-steps",
            "build-desktop-windows-aarch64": "steps: *windows-desktop-steps",
        }
        self.assertEqual(JOBS["build-web"].count("pnpm exec tsc -b"), 1)
        self.assertIn("pnpm run build:vite", JOBS["build-web"])
        self.assertIn("pnpm run build:desktop:vite", JOBS["build-web"])
        for job in (
            "build-linux-x86",
            "e2e-ui",
            "build-cli-macos-aarch64",
            "build-macos-proxy-fixture",
            "build-cli-macos-x86_64",
            "build-cli-windows-x86_64",
            "build-cli-windows-aarch64",
        ):
            with self.subTest(job=job):
                self.assertIn("build-web", dependencies(job))
                expected_steps = alias_anchors.get(job, "name: web-dist")
                self.assertIn(expected_steps, JOBS[job])
        for placeholder_job in (
            "clippy",
            "test",
            "coverage",
            "test-windows-tray",
            "release-contract",
        ):
            with self.subTest(placeholder_job=placeholder_job):
                self.assertNotIn("build-web", dependencies(placeholder_job))
                self.assertNotIn("name: web-dist", JOBS[placeholder_job])
                self.assertIn('SKIP_FRONTEND_BUILD: "1"', JOBS[placeholder_job])
        for desktop_win_job in ("build-desktop-windows-x86_64", "build-desktop-windows-aarch64"):
            with self.subTest(job=desktop_win_job):
                self.assertIn("build-web", dependencies(desktop_win_job))
                expected_steps = alias_anchors.get(desktop_win_job, "name: web-dist-desktop")
                self.assertIn(expected_steps, JOBS[desktop_win_job])
                self.assertNotIn("pnpm/action-setup", JOBS[desktop_win_job])
        for no_vite_job in ("clippy", "test", "build-linux-x86", "test-windows-tray"):
            with self.subTest(no_vite_job=no_vite_job):
                self.assertIn('SKIP_FRONTEND_BUILD: "1"', JOBS[no_vite_job])
                self.assertNotIn("pnpm/action-setup", JOBS[no_vite_job])

    def test_only_fixture_consumers_wait_for_test_builds(self):
        self.assertEqual(dependencies("build-macos-proxy-fixture"), {"build-web"})
        self.assertEqual(
            [key for key in JOBS if "build-macos-proxy-fixture" in dependencies(key)],
            ["e2e-macos-proxy"],
        )
        # Windows upgrade target fixture is built inline in build-cli-windows-x86_64
        # reusing the warm target/ directory instead of a separate cold 40m job.
        self.assertNotIn("build-windows-upgrade-fixture", JOBS)
        self.assertEqual(dependencies("e2e-windows-shell"), {"build-cli-windows-x86_64"})
        self.assertIn("build_upgrade_fixture: true", JOBS["build-cli-windows-x86_64"])
        self.assertIn("build_upgrade_fixture: false", JOBS["build-cli-windows-aarch64"])
        self.assertIn('BIFROST_UPGRADE_FIXTURE_VERSION="$target_version"', JOBS["build-cli-windows-x86_64"])
        self.assertIn("bifrost-upgrade-target-x86_64-pc-windows-msvc", JOBS["e2e-windows-shell"])

    def test_native_consumers_wait_only_for_matching_target(self):
        for arch in ("x86_64", "aarch64"):
            self.assertEqual(dependencies(f"bundle-desktop-macos-{arch}"),
                             {"build-web", f"build-cli-macos-{arch}"})
            self.assertIn(f"target: {arch}-apple-darwin", JOBS[f"bundle-desktop-macos-{arch}"])
            self.assertNotIn("pnpm --dir web run build:desktop", JOBS[f"bundle-desktop-macos-{arch}"])
            self.assertEqual(
                dependencies(f"build-desktop-windows-{arch}"),
                {"build-web", f"build-cli-windows-{arch}"},
            )
            self.assertIn(f"target: {arch}-pc-windows-msvc", JOBS[f"build-desktop-windows-{arch}"])
            self.assertEqual(
                dependencies(f"e2e-windows-runner-{arch}"),
                {f"build-cli-windows-{arch}"},
            )
            self.assertIn(f"target: {arch}-pc-windows-msvc", JOBS[f"e2e-windows-runner-{arch}"])
        self.assertIn("name: web-dist-desktop", JOBS["bundle-desktop-macos-x86_64"])
        for name in ("e2e-macos-shell", "e2e-macos-runner"):
            self.assertEqual(dependencies(name), {"build-cli-macos-aarch64"})
        self.assertEqual(dependencies("e2e-windows-rules"), {"build-cli-windows-x86_64"})

    def test_platform_suites_keep_their_coverage_and_linux_sharding(self):
        self.assertNotIn("build-e2e", JOBS)
        self.assertIn("--profile ci-release", JOBS["build-linux-x86"])
        self.assertIn("target/x86_64-unknown-linux-gnu/ci-release/bifrost", JOBS["build-linux-x86"])
        self.assertIn("target/x86_64-unknown-linux-gnu/ci-release/bifrost-e2e", JOBS["build-linux-x86"])
        for name in ("e2e-shell", "e2e-rules", "e2e-runner"):
            self.assertEqual(dependencies(name), {"build-linux-x86"})
            self.assertIn("name: bifrost-release-linux", JOBS[name])
        self.assertIn("name: bifrost-e2e-release-linux", JOBS["e2e-runner"])
        self.assertIn("shard: [1, 2, 3, 4]", JOBS["e2e-shell"])
        self.assertIn('BIFROST_E2E_SHARD_TOTAL: "4"', JOBS["e2e-shell"])
        self.assertNotIn("dtolnay/rust-toolchain", JOBS["e2e-shell"])
        self.assertNotIn("Swatinem/rust-cache", JOBS["e2e-shell"])
        self.assertIn("test_upgrade_tls_trust_e2e.sh", JOBS["test"])
        self.assertIn("test_weixin_provider_e2e.sh", JOBS["test"])
        self.assertIn("test_im_gateway_live_model_switch.sh", JOBS["test"])
        self.assertIn("shard: [1, 2]", JOBS["e2e-ui"])
        self.assertIn("BIFROST_UI_TEST_SHARD: ${{ matrix.shard }}/2", JOBS["e2e-ui"])
        self.assertIn("BIFROST_UI_TEST_PREBUILT_BINARY", JOBS["e2e-ui"])
        self.assertIn("--skip-build", JOBS["e2e-ui"])
        self.assertIn("test_upgrade_tls_trust_e2e.sh", JOBS["e2e-macos-runner"])
        self.assertEqual(re.findall(r'rule_shard_index: "(\d+)"\s+rule_shard_total: "(\d+)"',
                                    JOBS["e2e-windows-rules"]), [("1", "2"), ("2", "2")])
        mac = JOBS["e2e-macos-runner"]
        for suite in ("rules", "runner"):
            self.assertIn(f"bash scripts/ci/run-e2e-{suite}.sh", mac)
            self.assertIn(f".e2e-reports/{suite}", mac)
            self.assertIn(f".bifrost-e2e-ci/{suite}", mac)
        for name in ("e2e-macos-runner", "e2e-runner"):
            self.assertIn("bash scripts/ci/run-e2e-runner.sh", JOBS[name])
        self.assertIn("tests.extend(skill_creator::get_all_tests())",
                      (ROOT / "crates/bifrost-e2e/src/tests/mod.rs").read_text())
        self.assertIn('"skill_creator_create_test_invoke_delete_import"',
                      (ROOT / "crates/bifrost-e2e/src/tests/skill_creator.rs").read_text())

    def test_heavy_cross_arch_and_release_jobs_tier_off_ordinary_prs(self):
        for job in (
            "build-linux-aarch64",
            "build-linux-armv7",
            "build-linux-musl-x86",
            "build-linux-musl-aarch64",
            "build-cli-macos-aarch64",
            "build-cli-macos-x86_64",
            "build-cli-windows-x86_64",
            "build-cli-windows-aarch64",
            "bundle-desktop-macos-x86_64",
            "bundle-desktop-macos-aarch64",
        ):
            with self.subTest(job=job):
                body = JOBS[job]
                self.assertTrue(
                    "full_matrix == 'true'" in body or "ci:full-matrix" in body,
                    f"{job} should be tiered to main/workflow_dispatch/ci:full-matrix",
                )

    def test_windows_ci_uses_lld_ci_release_defender_exclusions_and_prebuilt_e2e(self):
        cargo_toml = (ROOT / "Cargo.toml").read_text()
        self.assertIn("[profile.ci-release]", cargo_toml)
        release_workflow = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertNotIn("ci-release", release_workflow)

        for job in (
            "build-cli-windows-x86_64",
            "build-cli-windows-aarch64",
            "build-desktop-windows-x86_64",
            "build-desktop-windows-aarch64",
            "test-windows-tray",
        ):
            with self.subTest(job=job):
                self.assertIn("-C linker=rust-lld -C linker-flavor=lld-link", JOBS[job])
                self.assertIn("/STACK:8388608", JOBS[job])
                self.assertNotIn("RUSTC_WRAPPER: sccache", JOBS[job])
                self.assertNotIn('SCCACHE_GHA_ENABLED', JOBS[job])

        self.assertIn("--profile ci-release", JOBS["build-cli-windows-x86_64"])
        self.assertIn("target/${{ matrix.target }}/ci-release/bifrost.exe", JOBS["build-cli-windows-x86_64"])
        self.assertIn("target/${{ matrix.target }}/ci-release/bifrost-e2e.exe", JOBS["build-cli-windows-x86_64"])
        self.assertIn("BIFROST_E2E_BIN:", JOBS["e2e-windows-runner-x86_64"])
        self.assertIn("name: bifrost-e2e-release-${{ matrix.target }}", JOBS["e2e-windows-runner-x86_64"])
        self.assertNotIn("dtolnay/rust-toolchain", JOBS["e2e-windows-runner-x86_64"])
        self.assertNotIn("dtolnay/rust-toolchain", JOBS["e2e-windows-rules"])

        for job in (
            "build-cli-windows-x86_64",
            "build-desktop-windows-x86_64",
            "e2e-windows-shell",
            "e2e-windows-rules",
            "e2e-windows-runner-x86_64",
            "test-windows-tray",
        ):
            with self.subTest(defender_job=job):
                self.assertIn("Add-MpPreference -ExclusionPath", JOBS[job])

    def test_no_case_insensitive_duplicate_env_keys(self):
        # GitHub Actions rejects workflows where an env: mapping defines two keys
        # differing only in case (e.g. NO_PROXY and no_proxy).
        for job, body in JOBS.items():
            for match in re.finditer(r"^( +)env:(?: &[\w-]+)?\n((?:\1  .*\n)+)", body, re.MULTILINE):
                seen = {}
                for line in match.group(2).splitlines():
                    key_match = re.match(r"^ +([A-Za-z_][A-Za-z0-9_]*)\s*:", line)
                    if not key_match:
                        continue
                    key = key_match.group(1)
                    lower = key.lower()
                    self.assertNotIn(
                        lower,
                        seen,
                        f"job {job} defines duplicate case-insensitive env keys: {seen.get(lower)} and {key}",
                    )
                    seen[lower] = key

    def test_regular_ci_skips_moss_runtime_build_and_packaging(self):
        self.assertNotIn("moss-runtime-build", JOBS)
        self.assertNotIn("moss-published-initialization", JOBS)
        for forbidden in (
            "moss_changed",
            "build-moss-release-runtime.sh",
            "verify-moss-release-runtime.sh",
            "test-package-moss-release-runtime.sh",
            "test_moss_published_initializer.py",
            "test_asr_moss_release_contract.sh",
            "scripts/asr/*",
            "moss-runtime-release.yml",
        ):
            with self.subTest(forbidden=forbidden):
                self.assertNotIn(forbidden, WORKFLOW)

        self.assertIn(
            "    if: needs.classify.outputs.full_matrix == 'true'\n",
            JOBS["build-cli-macos-aarch64"],
        )

        self.assertIn("release-contract", JOBS)
        release_contract = JOBS["release-contract"]
        self.assertNotIn("MOSS Runtime", release_contract)
        self.assertNotIn("dtolnay/rust-toolchain", release_contract)
        self.assertNotIn("Swatinem/rust-cache", release_contract)
        for retained in (
            "test_release_version_tag.py",
            "test-macos-release-core-payload.sh",
        ):
            with self.subTest(retained=retained):
                self.assertIn(retained, release_contract)

        moss_release_workflow = (ROOT / ".github/workflows/moss-runtime-release.yml").read_text()
        self.assertIn("moss-runtime-v*", moss_release_workflow)
        self.assertIn("workflow_dispatch:", moss_release_workflow)
        self.assertIn("bash scripts/ci/build-moss-release-runtime.sh", moss_release_workflow)
        self.assertIn("bash scripts/ci/verify-moss-release-runtime.sh", moss_release_workflow)

    def test_cache_storm_governance_and_single_windows_nextest_invocation(self):
        self.assertIn(
            "cancel-in-progress: ${{ github.event_name == 'pull_request' }}",
            WORKFLOW,
        )
        self.assertNotIn("save-if: ${{ true }}", WORKFLOW)
        self.assertIn("save-if: ${{ github.ref == 'refs/heads/main' }}", WORKFLOW)
        self.assertEqual(JOBS["test-windows-tray"].count("cargo nextest run"), 1)
        nextest_cfg = (ROOT / ".config/nextest.toml").read_text()
        self.assertIn("serial-https-ws", nextest_cfg)
        self.assertIn(
            "test_https_interception_websocket_applies_request_and_response_header_rules",
            nextest_cfg,
        )

    def test_phase2_ci_speedup_contracts(self):
        cargo_toml = (ROOT / "Cargo.toml").read_text()
        self.assertIn("[profile.ci-release.package.bifrost-e2e]", cargo_toml)
        self.assertRegex(
            cargo_toml,
            r"\[profile\.ci-release\.package\.bifrost-e2e\](?:\n#[^\n]*)*\nopt-level = 1",
        )
        self.assertIn("classify", JOBS)
        for output in ("rust_changed", "deps_changed", "ui_changed", "windows_changed", "macos_changed", "full_matrix"):
            self.assertIn(f"{output}:", JOBS["classify"])
        for job in ("clippy", "test", "coverage", "dependency-audit"):
            self.assertIn("classify", dependencies(job))
            self.assertIn("needs.classify.outputs.rust_changed == 'true'", JOBS[job])
        self.assertIn('CARGO_UDEPS_JOBS: "2"', JOBS["dependency-audit"])
        self.assertIn("needs.classify.outputs.deps_changed == 'true'", JOBS["dependency-audit"])
        self.assertIn("taiki-e/install-action@nextest", JOBS["coverage"])
        self.assertIn("--skip-layer-reports", JOBS["coverage"])

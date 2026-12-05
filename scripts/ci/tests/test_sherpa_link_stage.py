"""Verify the Apple Silicon CI linker staging with isolated cached archives."""

from io import BytesIO
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "prepare-sherpa-onnx-archive.sh"
STEM = "sherpa-onnx-v1.13.4-osx-arm64-static-lib"
LIBRARY = "libsherpa-onnx-c-api.a"
FAKE_ARCHIVE_BYTES = b"!<arch>\n"


class SherpaLinkStageTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.archive = self.root / f"{STEM}.tar.bz2"
        self.env_file = self.root / "ci.env"
        self.stale = self.root / "target/sherpa-onnx-prebuilt" / STEM / "lib"
        self.stale.mkdir(parents=True)
        self.env = {
            **os.environ,
            "CARGO_TARGET_DIR": str(self.root / "target"),
            "GITHUB_ENV": str(self.env_file),
            "RUNNER_TEMP": str(self.root),
            "SHERPA_ONNX_ARCHIVE_DIR": str(self.root),
            "SHERPA_ONNX_VERSION": "1.13.4",
        }

    def write_cached_archive(self, library=LIBRARY):
        with tarfile.open(self.archive, "w:bz2") as archive:
            entry = tarfile.TarInfo(f"{STEM}/lib/{library}")
            entry.size = len(FAKE_ARCHIVE_BYTES)
            archive.addfile(entry, BytesIO(FAKE_ARCHIVE_BYTES))

    def invoke(self, *args):
        return subprocess.run(
            ["bash", str(SCRIPT), *args],
            env=self.env, text=True, capture_output=True, timeout=15,
        )

    def test_exports_fresh_native_archive_not_incomplete_cargo_cache(self):
        self.write_cached_archive()
        first = self.invoke("aarch64-apple-darwin", "static", "--stage-link-dir")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("Using cached sherpa-onnx archive", first.stdout)
        self.assertFalse((self.stale / LIBRARY).exists())
        paths = dict(line.split("=", 1) for line in self.env_file.read_text().splitlines())
        staged = Path(paths["SHERPA_ONNX_LIB_DIR"])
        self.assertEqual((staged / LIBRARY).read_bytes(), FAKE_ARCHIVE_BYTES)
        self.assertNotEqual(staged, self.stale)
        self.assertEqual(staged.parents[2], self.root)

    def test_missing_native_library_fails_without_export(self):
        self.write_cached_archive("libunrelated.a")
        result = self.invoke("aarch64-apple-darwin", "static", "--stage-link-dir")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing the native static C API library", result.stderr)
        self.assertNotIn("SHERPA_ONNX_LIB_DIR", self.env_file.read_text())

    def test_default_preparation_does_not_change_linker_path(self):
        self.write_cached_archive()
        result = self.invoke("aarch64-apple-darwin")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("SHERPA_ONNX_LIB_DIR", self.env_file.read_text())
        self.assertFalse(list(self.root.glob("sherpa-onnx-link.*")))

    def test_staging_rejects_other_platforms_before_downloading(self):
        result = self.invoke("x86_64-unknown-linux-gnu", "static", "--stage-link-dir")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("requires a static Apple Silicon", result.stderr)
        self.assertFalse(self.env_file.exists())


if __name__ == "__main__":
    unittest.main()

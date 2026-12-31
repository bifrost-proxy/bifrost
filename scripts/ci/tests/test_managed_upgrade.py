"""Offline checks for the systemd broker. Never install or start a host unit."""

import hashlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

if sys.platform == "win32":
    raise unittest.SkipTest("Unix-only updater")

script = Path(__file__).resolve().parents[2] / "systemd" / "managed_upgrade.py"
spec = importlib.util.spec_from_file_location("managed_upgrade", script)
broker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(broker)


class ManagedUpgrade(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.old = self.root / "v1.0.0"
        self.old.mkdir()
        self.current = self.root / "current"
        self.current.symlink_to(self.old)
        paths = patch.multiple(broker, CURRENT=self.current, RELEASES=self.root)
        paths.start()
        self.addCleanup(paths.stop)

    def test_stable_versions_and_https_only(self):
        for value in ["../bin", "v1.2.3", "01.0.1", "1.0.0-rc", "1.0.0\n", "1;echo", ""]:
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                broker.parse_version(value)
        for url in ["http://github.com/", "https://github.com@evil.test/",
                    "https://evil.test/", "https://github.com:999/"]:
            with self.subTest(url=url), self.assertRaises(RuntimeError):
                broker.Redirect().redirect_request(None, None, 302, "", {}, url)

    @patch.object(broker.platform, "machine", return_value="aarch64")
    def test_latest_pin_no_downgrade_or_unsigned_assets(self, _):
        archive = "bifrost-v1.1.0-aarch64-unknown-linux-gnu.tar.gz"
        asset = dict(name=archive, size=2, digest="sha256:" + "0"*64, state="uploaded",
                     browser_download_url="https://untrusted.test/")
        meta = dict(tag_name="v1.1.0", draft=False, prerelease=False, assets=[asset])
        with patch.object(broker, "fetch", lambda _: io.BytesIO(json.dumps(meta).encode())):
            version, url, _ = broker.release("latest", "1.0.0")
            self.assertEqual(version, "1.1.0")
            self.assertEqual(url, f"https://github.com/bifrost-proxy/bifrost/releases/download/v1.1.0/{archive}")
            for request, installed in [("1.2.0", "1.0.0"), ("latest", "2.0.0")]:
                with self.assertRaises(RuntimeError):
                    broker.release(request, installed)
            for key, value in [("digest", None), ("size", broker.LIMIT+1), ("state", "new")]:
                with patch.dict(asset, {key: value}), self.assertRaises(RuntimeError):
                    broker.release("1.1.0", "1.0.0")
            meta["prerelease"] = True
            with self.assertRaises(RuntimeError):
                broker.release("latest", "1.0.0")

    def archive(self, kind=tarfile.REGTYPE):
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode="w:gz") as tar:
            entry = tarfile.TarInfo("../../bifrost")
            entry.type = kind
            entry.size = 3
            tar.addfile(entry, io.BytesIO(b"bin"))
        return data.getvalue()

    def prepare(self, data, digest=None):
        check = digest or hashlib.sha256(data).hexdigest()
        asset = dict(size=len(data), digest="sha256:" + check)
        with patch.object(broker, "fetch", return_value=io.BytesIO(data)):
            return broker.prepare("1.1.0", "unused", asset, lambda *_: None)

    def test_integrity_before_activation_and_safe_extraction(self):
        with self.assertRaisesRegex(RuntimeError, "SHA-256"):
            self.prepare(self.archive(), "0"*64)
        with self.assertRaisesRegex(RuntimeError, "Invalid release executable"):
            self.prepare(self.archive(tarfile.SYMTYPE))
        self.assertEqual(set(self.root.iterdir()), {self.current, self.old})
        candidate = self.prepare(self.archive())
        self.assertEqual((candidate / "bifrost").read_bytes(), b"bin")
        self.assertEqual(self.current.resolve(), self.old.resolve())
        self.assertFalse((self.root / "bifrost").exists())
        with patch.object(broker, "trusted"):
            self.assertEqual(self.prepare(self.archive()), candidate)
            (candidate / "bifrost").write_bytes(b"foreign")
            with self.assertRaisesRegex(RuntimeError, "Conflicting"):
                self.prepare(self.archive())

    def test_failed_start_restores_previous_and_checks_recovery(self):
        new = self.root / "v1.1.0"
        new.mkdir()
        for recovery in [None, RuntimeError("still down")]:
            with patch.object(broker, "restart", side_effect=[RuntimeError("bad"), recovery]) as restart:
                message = "Rollback health check failed" if recovery else "Rolled back"
                with self.assertRaisesRegex(RuntimeError, message):
                    broker.activate(self.old, new, {})
                self.assertEqual(self.current.resolve(), self.old.resolve())
                self.assertEqual([c.args[1] for c in restart.call_args_list], ["1.1.0", "1.0.0"])

    def test_already_current_never_restarts(self):
        (self.old / "bifrost").touch()
        with (patch.object(broker, "trusted"), patch.object(broker, "progress") as progress,
              patch.object(broker, "release", return_value=("1.0.0", None, None)),
              patch.object(broker, "healthy", return_value=True),
              patch.object(broker, "activate") as activate):
            self.assertIn("active", broker.upgrade({}, "latest"))
            self.assertEqual(progress.call_args.args[2], "completed")
            activate.assert_not_called()


if __name__ == "__main__":
    unittest.main()

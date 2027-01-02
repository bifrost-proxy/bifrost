import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_chrono_upstream as upstream


class ChronoUpstreamTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.db = Path(temp.name)
        self.notices = self.db / "crates/chrono"
        self.notices.mkdir(parents=True)
        self.notice = self.notices / "RUSTSEC-2026-0543.md"
        self.notice.write_bytes(b"reviewed")
        digest = hashlib.sha256(b"reviewed").hexdigest()
        reviewed = patch.dict(upstream.REVIEWED, {self.notice.stem: digest}, clear=True)
        reviewed.start()
        self.addCleanup(reviewed.stop)
        self.index = self.db / "index"
        self.source = {"vers": "0.4.9", "cksum": upstream.SOURCE, "yanked": False}

    def check(self, *releases):
        self.index.write_text("\n".join(map(json.dumps, releases)))
        return upstream.review(self.db, self.index, self.source["vers"])

    def test_source_identity_and_yank(self):
        self.assertFalse(self.check(self.source))
        self.assertTrue(self.check())
        self.assertTrue(self.check(dict(self.source, yanked=True)))
        self.assertTrue(self.check(dict(self.source, cksum="changed")))

    def test_stable_release_order_is_numeric(self):
        self.assertFalse(self.check(self.source, dict(self.source, vers="0.5.0-rc.1")))
        self.assertTrue(self.check(self.source, dict(self.source, vers="0.4.10")))

    def test_advisory_added_modified_and_removed(self):
        (self.notices / "RUSTSEC-2099-1234.md").write_bytes(b"new")
        self.assertEqual(len(self.check(self.source)), 1)
        self.notice.write_bytes(b"changed")
        self.assertEqual(len(self.check(self.source)), 2)
        self.notice.unlink()
        self.assertEqual(len(self.check(self.source)), 2)

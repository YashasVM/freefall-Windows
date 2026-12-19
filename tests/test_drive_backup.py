import datetime as dt
import hashlib
import tempfile
import unittest
from pathlib import Path

from scripts.drive_backup import cycle, progress, read


class BackupTest(unittest.TestCase):
    def test_night_threshold_offline_and_retry(self):
        class Fake:
            def __init__(self, config):
                pass

            def upload(self, path):
                if offline:
                    raise IOError("offline")
                return {"md5": hashlib.md5(path.read_bytes()).hexdigest()}

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pending = root / "archive_pending.jsonl"
            row = b'{"transcript":"Hello","interpretation":"open","outcome":"ok"}\n'
            now = dt.datetime(2026, 12, 20, 1, 50)
            cycle(root, now, Fake)
            pending.write_bytes(row)
            cycle(root, now, Fake)
            self.assertTrue(pending.exists())
            offline = True
            now += dt.timedelta(minutes=10)
            with self.assertRaises(IOError):
                cycle(root, now, Fake)
            self.assertEqual(next(root.glob("batch-*")).read_bytes(), row)
            pending.write_bytes(row)
            progress(root)
            self.assertEqual(read(root / "counts.json")["count"], 2)
            offline = False
            cycle(root, now, Fake)
            self.assertTrue(pending.exists())
            cycle(root, now, Fake, limit=len(row))
            self.assertFalse(pending.exists())
            self.assertFalse(list(root.glob("batch-*")))
            progress(root)
            self.assertEqual(read(root / "counts.json")["count"], 2)
            self.assertEqual(len(read(root / "receipts.json")["verified"]), 2)

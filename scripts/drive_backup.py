"""Run periodically on Windows. Upload closed batches only, retain on any failure."""
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import subprocess
import urllib.request
import uuid

ROOT = Path(os.environ["LOCALAPPDATA"]) / "in.yash0.powerdive.windows" / "training"
LIMIT = 10_000_000_000


def save(path, data):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w", encoding="utf8") as stream:
        json.dump(data, stream)
        stream.flush()
        os.fsync(stream.fileno())
    tmp.replace(path)


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig")) if path.exists() else {}


def eligible(path):
    with path.open("rb") as f:
        for line in f:
            try:
                row = json.loads(line)
            except (ValueError, UnicodeError):
                continue
            text = row.get("transcript", "")
            if text.strip() and "[redacted]" not in text and row.get("interpretation") and row.get("outcome"):
                yield 1


def progress(root):
    receipts = read(root / "receipts.json").get("verified", {})
    total = sum(item["count"] for item in receipts.values())
    pending = root / "archive_pending.jsonl"
    cache = read(root / "counts.json").get("files", {})
    files = {}
    for path in [pending, *root.glob("batch-*.jsonl")]:
        if path.name in receipts or not path.exists():
            continue
        stat = path.stat()
        key = [stat.st_size, stat.st_mtime_ns]
        entry = cache.get(path.name, {})
        if entry.get("signature") != key:
            entry = {"signature": key, "count": sum(eligible(path))}
        total += entry["count"]
        files[path.name] = entry
    snapshot = {"count": total, "files": files}
    if snapshot != read(root / "counts.json"):
        save(root / "counts.json", snapshot)


class Drive:
    def __init__(self, config):
        self.folder = config["folder"]
        self.exe = config["rclone"]
        self.run("about", "gdrive:", "--json")  # Refresh the existing OAuth session.
        cfg = json.loads(self.run("config", "dump"))["gdrive"]
        self.token = json.loads(cfg["token"])["access_token"]
        user = self.api("about?fields=user(emailAddress)")["user"]
        if user["emailAddress"].casefold() != config["account"].casefold():
            raise PermissionError("Wrong Drive account")
        meta = self.api("files/" + self.folder + "?fields=shared,ownedByMe,trashed")
        if meta.get("shared") is not False or not meta.get("ownedByMe") or meta.get("trashed"):
            raise PermissionError("Drive folder is not private and available")

    def api(self, path):
        req = urllib.request.Request("https://www.googleapis.com/drive/v3/" + path,
                                     headers={"Authorization": "Bearer " + self.token})
        with urllib.request.urlopen(req, timeout=30) as response:
            return json.load(response)

    def run(self, *args):
        return subprocess.check_output([self.exe, *args, "--quiet", "--retries", "2",
                                        "--low-level-retries", "3"], timeout=3600,
                                       creationflags=subprocess.CREATE_NO_WINDOW)

    def upload(self, path):
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "md5").hexdigest()
        target = "gdrive:" + path.name
        flags = ["--drive-root-folder-id", self.folder]
        self.run("copyto", str(path), target, "--immutable", "--checksum", *flags)
        row = json.loads(self.run("lsjson", target, "--stat", "--hash", *flags))
        if row["Size"] != path.stat().st_size or row["Hashes"]["md5"] != digest:
            raise IOError("Remote verification failed")
        return {"id": row["ID"], "md5": digest, "bytes": row["Size"]}


def cycle(root, now, connect=Drive, limit=LIMIT):
    pending = root / "archive_pending.jsonl"
    state = root / "receipts.json"
    ledger = read(state)
    receipts = ledger.setdefault("verified", {})
    night = (now - dt.timedelta(hours=2)).date().isoformat()
    due = ledger.get("night") != night
    size = pending.stat().st_size if pending.exists() else 0
    if size and (due or size >= limit):
        pending.rename(root / ("batch-" + now.strftime("%Y%m%d-%H%M%S-") + uuid.uuid4().hex + ".jsonl"))
    if due:
        ledger["night"] = night
        save(state, ledger)
    drive = None
    for path in sorted(root.glob("batch-*.jsonl")):
        if path.name not in receipts:
            drive = drive or connect(read(root / "backup-config.json"))
            receipt = drive.upload(path)
            receipt["count"] = sum(eligible(path))
            receipts[path.name] = receipt
            save(state, ledger)
        # After a crash between saving a receipt and removal, verify local identity.
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "md5").hexdigest() != receipts[path.name]["md5"]:
                raise IOError("Local batch changed")
        path.unlink()


if __name__ == "__main__":
    status = ROOT / "backup-status.json"
    now = dt.datetime.now()
    try:
        try:
            cycle(ROOT, now)
        finally:
            progress(ROOT)
    except Exception as error:
        save(status, {"at": now.isoformat(), "error": type(error).__name__})
        raise
    save(status, {"at": now.isoformat(), "error": None})

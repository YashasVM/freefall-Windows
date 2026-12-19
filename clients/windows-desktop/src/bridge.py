"""Private protocol-v1 adapter embedded in the Windows executable.

Only inherited stdin and stdout carry data. No local server, control channel,
config files, CLI parser, or command-line credentials are involved.
"""

import asyncio
import json
import os
import struct
import sys
import threading
from types import SimpleNamespace

HEADER = struct.Struct(">BI")
MAX_PACKET = 8 << 20


def read_packet():
    header = source.read(HEADER.size)
    if len(header) != HEADER.size:
        return None
    kind, size = HEADER.unpack(header)
    if kind not in (1, 2) or size > MAX_PACKET:
        raise ValueError("invalid packet")
    data = source.read(size)
    if len(data) != size:
        raise EOFError
    return data.decode("utf-8") if kind == 1 else data


class Pipe:
    _lock = threading.Lock()
    request = SimpleNamespace(path="/v1/session")

    async def recv(self):
        return await asyncio.to_thread(read_packet)

    def __aiter__(self):
        return self

    async def __anext__(self):
        message = await self.recv()
        if message is None:
            raise StopAsyncIteration
        return message

    async def send(self, message):
        self.write(message)

    def write(self, message):
        text = isinstance(message, str)
        data = message.encode("utf-8") if text else message
        if len(data) > MAX_PACKET:
            raise ValueError("oversized packet")
        with self._lock:
            sink.write(HEADER.pack(1 if text else 2, len(data)))
            sink.write(data)
            sink.flush()

    async def close(self, *_args):
        pass


class SessionPipe(Pipe):
    """Augment only the managed session, without granting a webview raw protocol access."""

    def __init__(self, memory, routine):
        self.first_packet = None
        self.initial = True
        self.created = False
        self.context = []
        self.routine = routine
        if memory:
            self.context.append({"type": "memory.set", "data": {"text": memory}})
        if routine:
            self.context.append({"type": "routines.set", "data": {"routines": [routine]}})

    async def send(self, message):
        if not self.created:
            event = json.loads(message)
            if event["type"] != "session.created" or self.routine and event["data"].get("routines") is not True:
                raise ValueError("invalid managed session handshake")
            self.created = True
        await super().send(message)

    async def recv(self):
        if self.initial:
            self.initial = False
            event = json.loads(self.first_packet if self.first_packet is not None else await super().recv())
            self.first_packet = None
            data = event["data"]
            if data.get("target_app"):
                data["capabilities"].append("routines")
            if self.routine and data.get("target_app") != self.routine["plan"]["target"]:
                raise ValueError("wrong app")
            return json.dumps(event)
        if self.context:
            return json.dumps(self.context.pop(0))
        msg = await super().recv()
        if self.routine and isinstance(msg, str):
            event = json.loads(msg)
            if event["type"] == "input.text.append":
                if event["data"]["text"] != "Run " + self.routine["name"]:
                    raise ValueError("wrong routine")
                event["data"]["routine_only"] = True
                return json.dumps(event)
        return msg


class UserError(ValueError):
    """Only fixed messages from this adapter can cross the pipe on failure."""


def database():
    from powerdive.storage import default_data_dir
    from powerdive.tasks import TaskStore

    store = TaskStore(default_data_dir() / "desktop.sqlite3", session="windows")
    store.db.execute("PRAGMA secure_delete = ON")
    store.db.execute("CREATE TABLE IF NOT EXISTS desktop (name TEXT PRIMARY KEY, value TEXT NOT NULL)")
    return store


def read_value(db, name, default):
    row = db.execute("SELECT value FROM desktop WHERE name=?", (name,)).fetchone()
    return json.loads(row[0]) if row else default


def write_value(db, name, value):
    if value:
        db.execute("INSERT OR REPLACE INTO desktop VALUES (?,?)", (name, json.dumps(value, ensure_ascii=False)))
    else:
        db.execute("DELETE FROM desktop WHERE name=?", (name,))


def confidential(text):
    import re

    from powerdive.redact import redact

    return redact(text) != text or re.search(r"\b(password|passcode|secret|api[ _-]?key|token|otp|pin)\b", text, re.I)


def context_text(memory, recent):
    if not memory and not recent:
        return ""
    store = database()
    try:
        parts = []
        if memory and (saved := read_value(store.db, "memory", "")):
            parts.append("Preferences: " + saved)
        if recent:
            rows = store.db.execute("SELECT text FROM history WHERE kind='request' ORDER BY id DESC LIMIT 100")
            entries = (json.loads(row[0]) for row in rows)
            tasks = [e["text"][:200] for e in entries if not e["demo"] and not e["routine"]][:12]
            if tasks:
                parts.append("Recent requests: " + " | ".join(tasks))
        return "\n".join(parts)[:2000]
    finally:
        store.close()


def history(db, request):
    import time

    match request["action"]:
        case "record":
            record = request["record"]
            if confidential(record["text"]):
                raise UserError("Skipped history for a request that may contain a secret.")
            db.execute(
                "INSERT INTO history(session,kind,text,created) VALUES ('windows', 'request', ?, ?)",
                (json.dumps(record, ensure_ascii=False), time.time()),
            )
            db.execute("DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY id DESC LIMIT 100)")
            return None
        case "deleteHistory":
            db.execute("DELETE FROM history WHERE id=?", (request["id"],))
        case "clearHistory":
            db.execute("DELETE FROM history")
        case "history":
            pass
        case _:
            raise ValueError
    rows = db.execute("SELECT id,created,text FROM history ORDER BY id DESC LIMIT 100")
    return [dict(json.loads(data), id=key, created=created) for key, created, data in rows]


def routines(db, request):
    from powerdive.server.routines import catalog, match

    rows = read_value(db, "routines", [])
    action = request["action"]
    if action == "findRoutine":
        plans = catalog({"routines": rows})
        hit = match(plans, request["text"])
        return next((row for row, plan in zip(rows, plans.values(), strict=True) if plan is hit), None)
    if action == "saveRoutine":
        if len(rows) >= 32:
            raise UserError("Remove a routine before saving another. The limit is 32.")
        rows.append({"name": request["name"].strip(), "plan": request["candidate"]})
    elif action in ("editRoutine", "deleteRoutine", "getRoutine"):
        row = next((r for r in rows if r["name"] == request["name"]), None)
        if not row:
            raise UserError("That routine was removed. Reopen the library.")
        if action == "getRoutine":
            catalog({"routines": [row]})
            return row
        if action == "deleteRoutine":
            rows.remove(row)
        else:
            row["name"] = request["new_name"].strip()
            plan = row["plan"]
            if request["goal"] != plan["request"]:
                # Never reuse recorded actions for an edited goal.
                plan.update(request=request["goal"], steps=[{"action": "plan"}])
    elif action == "clearRoutines":
        rows.clear()
    elif action != "routines":
        raise ValueError
    try:
        catalog({"routines": rows})
        if any(confidential(r["name"]) or confidential(r["plan"]["request"]) for r in rows):
            raise ValueError
    except ValueError:
        raise UserError("Use a unique, plain name and a short, non-sensitive request.") from None
    if action != "routines":
        write_value(db, "routines", rows)
    return rows


def notes(request):
    from powerdive.app_notes import AppNotes, AppNotesError
    from powerdive.storage import default_data_dir

    store = AppNotes.in_data_dir(default_data_dir())
    try:
        match request["action"]:
            case "addNote":
                if confidential(request["line"]):
                    raise UserError("Avoid putting secrets in app notes.")
                store.add(request["app"], request["line"])
            case "removeNotes":
                store.remove(request["app"])
            case "clearNotes":
                store.clear()
        return store.all()
    except AppNotesError as exc:
        if exc.__cause__:
            raise UserError("App notes are unreadable. Check the Powerdive data folder and its permissions.") from None
        raise UserError("Use distinct, single-line notes. Limit 5 per app, 200 characters each and 10 apps.") from None


def models(vendor):
    from powerdive import catalog
    from powerdive.config import Config

    cfg = Config()
    try:
        if vendor == "chatgpt":
            from pathlib import Path

            check_plan()
            home = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
            rows = json.loads((home / "models_cache.json").read_text(encoding="utf-8"))["models"]
            ids = [
                r["slug"] for r in rows if r.get("visibility") == "list" and "image" in r.get("input_modalities", [])
            ]
        elif vendor in ("ollama", "lmstudio", "vllm"):
            rows = catalog.fetch(cfg.base_url(vendor) + "/models")["data"]
            ids = [r["id"] for r in rows]
        elif vendor in catalog.CATALOG_VENDORS:
            rows = catalog.parse(vendor, catalog.fetch(catalog.catalog_url(vendor, cfg)))
            ids = [m.id for m in rows if m.drives_powerdive()]
        else:
            raise ValueError
        return sorted({item for item in ids if isinstance(item, str) and 0 < len(item) <= 160})[:1000]
    except Exception:
        raise UserError("Could not load the model list. Check the service or enter a model ID.") from None


def check_plan():
    from powerdive.providers import chatgpt

    executable = chatgpt.find_codex()
    if not executable:
        raise UserError("No trusted native Codex installation found. Install the Windows Codex CLI and try again.")
    if chatgpt.login_status(executable) != "chatgpt":
        raise UserError("Sign in to Codex with ChatGPT and check again. API-key sign-in is unavailable here.")
    return executable


def start_menu_target(shell, key):
    """Use only known machine shortcuts pointing to their expected installation."""
    from pathlib import Path

    apps = {
        "steam": (r"Steam\Steam.lnk", r"Steam\Steam.exe"),
        "qbittorrent": (r"qBittorrent\qBittorrent.lnk", r"qBittorrent\qbittorrent.exe"),
        "microsoft edge": ("Microsoft Edge.lnk", r"Microsoft\Edge\Application\msedge.exe"),
        "google chrome": ("Google Chrome.lnk", r"Google\Chrome\Application\chrome.exe"),
        "visual studio code": (r"Visual Studio Code\Visual Studio Code.lnk", r"Microsoft VS Code\Code.exe"),
    }
    if key not in apps:
        return None
    shortcut, executable = apps[key]
    try:
        # CSIDL_COMMON_PROGRAMS, CSIDL_PROGRAM_FILES and CSIDL_PROGRAM_FILESX86.
        root = Path(shell.Namespace(23).Self.Path)
        link = root / shortcut
        if not link.is_file() or link.resolve(strict=True) != link:
            return None
        import win32com.client

        item = win32com.client.Dispatch("WScript.Shell").CreateShortcut(str(link))
        if item.Arguments and (key, item.Arguments) != ("microsoft edge", "--source-shortcut-location=start-menu"):
            return None
        for folder in (38, 42):
            target = Path(shell.Namespace(folder).Self.Path) / executable
            if Path(item.TargetPath) == target and target.is_file() and target.resolve(strict=True) == target:
                return target
    except Exception:
        # Missing or unreadable shortcuts still get the registered-app lookup.
        return None
    return None


def _compact(label):
    return "".join(c for c in label.casefold() if c.isalnum())


def _phonetic(word):
    # Soundex keeps the initial letter and first three consonant groups.
    groups = ("bfpv", "cgjkqsxz", "dt", "l", "mn", "r")
    key = word[:1]
    previous = ""
    for ch in word[1:]:
        digit = next((str(i) for i, group in enumerate(groups) if ch in group), "")
        if digit != previous:
            key += digit
        previous = digit
    return key[:4]


def _score(query, label):
    import re

    target = _compact(label)
    if query == target:
        return 1.0
    words = re.findall(r"[^\W_]+", label.casefold())
    if len(query) >= 2:
        if query in words or query == "".join(w[0] for w in words):
            return 0.93
        if target.startswith(query):
            return 0.90
        if len(query) >= 3 and any(w.startswith(query) for w in words):
            return 0.88
    if min(len(query), len(target)) < 5 or abs(len(query) - len(target)) > 3:
        return 0.0
    row = list(range(len(target) + 1))
    for i, x in enumerate(query, 1):
        prev, row = row, [i]
        for j, y in enumerate(target, 1):
            row.append(min(row[-1] + 1, prev[j] + 1, prev[j - 1] + (x != y)))
    similarity = 1 - row[-1] / max(len(query), len(target))
    if query.isascii() and query.isalpha() and target.isalpha() and _phonetic(query) == _phonetic(target):
        similarity = min(0.94, similarity + 0.15)
    return similarity


_SOUNDS = str.maketrans("pdtkvz", "bttgfs")


def app_match(name, installed, running, suggestions=None):
    """Return one unambiguous index. A running instance supersedes the same Start label."""
    import re

    hint = re.sub(r"\s+(?:something|something like that|whatever)$", "", name.casefold())
    query = _compact(hint)
    if not query or len(query) > 80:
        return None
    active = {_compact(label) for label in running}
    ranked = []
    for source, labels in (("installed", installed), ("running", running)):
        for index, label in enumerate(labels):
            if source == "installed" and _compact(label) in active:
                continue
            ranked.append((_score(query, label), source, index))
    ranked.sort(reverse=True)
    # A short, approximate spelling is only useful when it has one interpretation.
    # e.g. "OP something" could be OBS, Opera or OpenOffice.
    if (not ranked or ranked[0][0] < 0.85) and len(query) == 2 and hint != name.casefold():
        ranked = [
            (0.86, source, i)
            for _, source, i in ranked
            if _compact((installed if source == "installed" else running)[i])[:2].translate(_SOUNDS)
            == query.translate(_SOUNDS)
        ]
    if not ranked or ranked[0][0] < 0.85 or (len(ranked) > 1 and ranked[0][0] - ranked[1][0] < 0.05):
        if suggestions is not None:
            suggestions.extend(
                (installed if src == "installed" else running)[i] for score, src, i in ranked[:4] if score >= 0.85
            )
        return None
    return ranked[0][1:]


class AppCatalog:
    """Keep Shell objects on their originating thread. Refresh after installs."""

    def __init__(self):
        import win32com.client

        self.shell = win32com.client.Dispatch("Shell.Application")
        self.expires = 0

    def entries(self):
        import time

        if time.monotonic() >= self.expires:
            self.items = list(self.shell.Namespace("shell:AppsFolder").Items())
            self.labels = [item.Name for item in self.items]
            self.expires = time.monotonic() + 30
        return self.items, self.labels


def open_installed(name, running=(), catalog=None):
    """Resolve only registered display names or the host's current window list."""
    import re

    if not re.fullmatch(r"[\w ()+.-]{1,80}", name) or not name.strip():
        return None
    try:
        catalog = catalog or AppCatalog()
        shell = catalog.shell
        items, labels = catalog.entries()
        suggestions = []
        # Windows exposes running apps by executable stem, often with a bitness suffix.
        # Associate that process with its Start label before ranking a partial name.
        stems = {_compact(re.sub(r"(?:32|64)$", "", proc)): proc for proc in running}
        display = list(running)
        for label in labels:
            stem = _compact(label.split()[0]) if label.strip() else ""
            if len(stem) >= 3 and stem in stems and _compact(name) != _compact(stems[stem]):
                proc = stems[stem]
                if sum(_compact(x).startswith(stem) for x in labels) == 1:
                    display = [label if x == proc else d for x, d in zip(running, display)]
        match = app_match(name, labels, display, suggestions)
        if not match:
            if suggestions:
                raise UserError("Which app? " + ", ".join(dict.fromkeys(suggestions)) + ". Say open and the name.")
            return None
        source, index = match
        if source == "running":
            return {"focus": running[index]}
        if labels[index].casefold() == "obs studio":
            return {"native": "OBS Studio"}
        target = start_menu_target(shell, labels[index].casefold())
        if target:
            # Delegate to Explorer so ending the supervised helper cannot kill the app.
            shell.ShellExecute(str(target), "", str(target.parent), "open", 1)
        else:
            items[index].InvokeVerb()
    except UserError:
        raise
    except Exception:
        raise UserError("Windows could not open that app.") from None
    return True


async def plan_status():
    from powerdive.config import Config
    from powerdive.providers import chatgpt

    executable = check_plan()
    cfg = Config()
    cfg.codex_bin = executable
    try:
        client = await chatgpt.create("default", cfg)._client()
        rates, models = await asyncio.gather(
            client.request("account/rateLimits/read", {}, timeout=8),
            client.request("model/list", {}, timeout=8),
            return_exceptions=True,
        )
        limits = (rates.get("rateLimits") or {}) if isinstance(rates, dict) else {}
        windows = []
        for key in ("primary", "secondary"):
            window = limits.get(key) or {}
            used = window.get("usedPercent")
            if isinstance(used, (int, float)):
                windows.append(
                    {
                        "minutes": window.get("windowDurationMins"),
                        "remaining": max(0, 100 - used),
                        "reset": window.get("resetsAt"),
                    }
                )
        ids = (
            [m["id"] for m in models["data"] if "image" in m.get("inputModalities", ["image"])]
            if isinstance(models, dict)
            else []
        )
        return {"models": ids, "windows": windows}
    except Exception:
        raise UserError("Signed in. Codex could not load plan details. Try refreshing.") from None
    finally:
        await chatgpt.close_all()


def login():
    import subprocess
    from pathlib import Path
    from powerdive.providers import chatgpt

    exe = chatgpt.find_codex()
    if not exe:
        raise UserError("Install the native Codex CLI to sign in.")
    if chatgpt.login_status(exe) == "chatgpt":
        return True
    try:
        subprocess.run(
            [exe, "login"],
            check=True,
            timeout=150,
            cwd=Path.home(),
            env=chatgpt.child_env(exe),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    except (OSError, subprocess.SubprocessError):
        raise UserError("Sign-in did not finish. Retry and complete the Codex browser prompt.") from None
    check_plan()
    return True


def service(request):
    action = request["action"]
    if action in ("notes", "addNote", "removeNotes", "clearNotes"):
        return notes(request)
    if action == "openInstalled":
        return open_installed(request["name"], request.get("running", []))
    if action == "models":
        return models(request["provider"])
    if action == "login":
        return login()
    if action == "checkPlan":
        check_plan()
        return True
    if action == "findRoutine":
        from powerdive.storage import default_data_dir

        if not (default_data_dir() / "desktop.sqlite3").exists():
            return None
    store = database()
    try:
        with store.db as db:
            db.execute("BEGIN IMMEDIATE")
            if action in ("history", "record", "deleteHistory", "clearHistory"):
                return history(db, request)
            if action in ("memory", "saveMemory"):
                if action == "saveMemory":
                    text = request["text"].strip()
                    if len(text) > 1500 or confidential(text):
                        raise UserError("Use up to 1,500 characters and avoid secrets.")
                    write_value(db, "memory", text)
                return read_value(db, "memory", "")
            return routines(db, request)
    finally:
        store.close()


async def main():
    # Wait for the host to attach the process to its Job Object before imports.
    init = json.loads(read_packet())
    if init == {"voice": "prepare", "model": "codex:dictation"}:
        from powerdive.audio.codex_dictation import serve

        await serve(read_packet, Pipe().write)
        return
    if "voice" in init:
        from powerdive.audio.windows_worker import speech

        if init["voice"] == "prepare":
            from powerdive.audio import local_speech

            os.environ["HF_HUB_OFFLINE"] = "1"
            local_speech.preload(init["model"])
            while packet := read_packet():
                request = json.loads(packet)
                if request.get("voice") != "dictate" or request.get("model") != init["model"]:
                    return
                finished = False

                def audio():
                    nonlocal finished
                    packet = read_packet()
                    finished = packet == "finish"
                    return packet

                await speech(request, Pipe().write, audio)
                # A failed stream may still have queued PCM. Retire this child.
                if not finished:
                    return
            return
        await speech(init, Pipe().write, read_packet)
        return
    if "apps" in init:
        catalog = AppCatalog()
        catalog.entries()
        while packet := read_packet():
            request = json.loads(packet)["library"]
            if request["action"] != "openInstalled":
                return
            try:
                result = {"ok": open_installed(request["name"], request.get("running", []), catalog)}
            except UserError as exc:
                result = {"error": str(exc)}
            Pipe().write(json.dumps(result, ensure_ascii=False))
        return
    if "library" in init:
        try:
            request = init["library"]
            result = {"ok": await plan_status() if request["action"] == "planStatus" else service(request)}
        except UserError as exc:
            result = {"error": str(exc)}
        except Exception:
            result = {"error": "Cannot access the library. Check the Powerdive data folder and its permissions."}
        Pipe().write(json.dumps(result, ensure_ascii=False))
        return
    from powerdive.config import Config
    from powerdive.server import Hub

    cfg = Config(provider=init["provider"], decider="local", app_notes=init["app_notes"], log_sessions=True)
    cfg.windows_visual_verify = init["provider"] != "fake:demo"
    cfg.windows_task_threads = True
    cfg.windows_routine_verify = bool(init["routine"]) and cfg.windows_visual_verify
    cfg.metrics_only = True
    if init["key"]:
        os.environ["DESKTOP_PROVIDER_KEY"] = init.pop("key")
        cfg.set_key_env(cfg.provider.partition(":")[0], "DESKTOP_PROVIDER_KEY")
    try:
        if cfg.provider.startswith("chatgpt:"):
            from powerdive.providers import get_provider

            cfg.codex_bin = check_plan()
            cfg.codex_fast = cfg.provider == "chatgpt:gpt-6-luna"
            try:
                await get_provider(cfg.provider, cfg).warm()
            except Exception:
                raise UserError("Could not verify a restricted ChatGPT session. Check Codex and its sign-in.") from None
        context = context_text(init["memory"], init["recent"])
        routine = init["routine"]
        if routine:
            from powerdive.server.routines import catalog

            catalog({"routines": [routine]})
    except UserError as exc:
        Pipe().write(json.dumps({"error": str(exc)}))
        return
    except Exception:
        Pipe().write(json.dumps({"error": "Could not load saved context. Check Library and privacy settings."}))
        return
    pipe = SessionPipe(context, routine)
    pipe.write("powerdive-ready/1 " + cfg.provider)
    # A prepared worker may idle longer than the Hub handshake timeout.
    pipe.first_packet = await Pipe.recv(pipe)
    if pipe.first_packet is not None:
        await Hub(cfg).websocket(pipe)


if __name__ == "__main__":
    source = sys.stdin.buffer
    sink = sys.stdout.buffer
    sys.stdout = sys.stderr
    asyncio.run(main())

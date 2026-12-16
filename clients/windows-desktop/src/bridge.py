"""Private protocol-v1 adapter embedded in the Windows executable.

Only inherited stdin and stdout carry data. No local server, control channel,
config files, CLI parser, or command-line credentials are involved.
"""

import asyncio
import json
import os
import struct
import sys
from types import SimpleNamespace

HEADER = struct.Struct(">BI")
MAX_PACKET = 8 << 20


def read_packet():
    header = source.read(HEADER.size)
    if not header:
        return None
    kind, size = HEADER.unpack(header)
    if kind not in (1, 2) or size > MAX_PACKET:
        raise ValueError("invalid packet")
    data = source.read(size)
    if len(data) != size:
        raise EOFError
    return data.decode("utf-8") if kind == 1 else data


class Pipe:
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
        sink.write(HEADER.pack(1 if text else 2, len(data)))
        sink.write(data)
        sink.flush()

    async def close(self, *_args):
        pass


class SessionPipe(Pipe):
    """Augment only the managed session, without granting a webview raw protocol access."""

    def __init__(self, memory, routine):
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
            event = json.loads(await super().recv())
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
    from freefall.storage import default_data_dir
    from freefall.tasks import TaskStore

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

    from freefall.redact import redact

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
    from freefall.server.routines import catalog, match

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
    from freefall.app_notes import AppNotes, AppNotesError
    from freefall.storage import default_data_dir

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
            raise UserError("App notes are unreadable. Check the Freefall data folder and its permissions.") from None
        raise UserError("Use distinct, single-line notes. Limit 5 per app, 200 characters each and 10 apps.") from None


def models(vendor):
    from freefall import catalog
    from freefall.config import Config

    cfg = Config()
    try:
        if vendor in ("ollama", "lmstudio", "vllm"):
            rows = catalog.fetch(cfg.base_url(vendor) + "/models")["data"]
            ids = [r["id"] for r in rows]
        elif vendor in catalog.CATALOG_VENDORS:
            rows = catalog.parse(vendor, catalog.fetch(catalog.catalog_url(vendor, cfg)))
            ids = [m.id for m in rows if m.drives_freefall()]
        else:
            raise ValueError
        return sorted({item for item in ids if isinstance(item, str) and 0 < len(item) <= 160})[:1000]
    except Exception:
        raise UserError("Could not load the model list. Check the service or enter a model ID.") from None


def check_plan():
    from freefall.providers import chatgpt

    executable = chatgpt.find_codex()
    if not executable:
        raise UserError("No trusted native Codex installation found. Install the Windows Codex CLI and try again.")
    if chatgpt.login_status(executable) != "chatgpt":
        raise UserError("Sign in to Codex with ChatGPT and check again. API-key sign-in is unavailable here.")
    return executable


def service(request):
    action = request["action"]
    if action in ("notes", "addNote", "removeNotes", "clearNotes"):
        return notes(request)
    if action == "models":
        return models(request["provider"])
    if action == "checkPlan":
        check_plan()
        return True
    if action == "findRoutine":
        from freefall.storage import default_data_dir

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
    if "voice" in init:
        from freefall.audio.windows_worker import speech

        await speech(init, Pipe().write, read_packet)
        return
    if "library" in init:
        try:
            result = {"ok": service(init["library"])}
        except UserError as exc:
            result = {"error": str(exc)}
        except Exception:
            result = {"error": "Cannot access the library. Check the Freefall data folder and its permissions."}
        Pipe().write(json.dumps(result, ensure_ascii=False))
        return
    from freefall.config import Config
    from freefall.server import Hub

    cfg = Config(provider=init["provider"], decider="local", app_notes=init["app_notes"], log_sessions=False)
    if init["key"]:
        os.environ["DESKTOP_PROVIDER_KEY"] = init.pop("key")
        cfg.set_key_env(cfg.provider.partition(":")[0], "DESKTOP_PROVIDER_KEY")
    try:
        if cfg.provider.startswith("chatgpt:"):
            from freefall.providers import get_provider

            cfg.codex_bin = check_plan()
            try:
                await get_provider(cfg.provider, cfg).warm()
            except Exception:
                raise UserError("Could not verify a restricted ChatGPT session. Check Codex and its sign-in.") from None
        context = context_text(init["memory"], init["recent"])
        routine = init["routine"]
        if routine:
            from freefall.server.routines import catalog

            catalog({"routines": [routine]})
    except UserError as exc:
        Pipe().write(json.dumps({"error": str(exc)}))
        return
    except Exception:
        Pipe().write(json.dumps({"error": "Could not load saved context. Check Library and privacy settings."}))
        return
    pipe = SessionPipe(context, routine)
    pipe.write("freefall-ready/1 " + cfg.provider)
    await Hub(cfg).websocket(pipe)


if __name__ == "__main__":
    source = sys.stdin.buffer
    sink = sys.stdout.buffer
    sys.stdout = sys.stderr
    asyncio.run(main())

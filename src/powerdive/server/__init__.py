"""WebSocket sessions and an owner-only local control channel.

POSIX uses a unix socket in ~/.powerdive (0700). Windows has no asyncio unix
server, so there the control channel is a loopback TCP port; its port and a
random per-run token go to control-<port>.json in the private user data
folder. Every request must carry that token.
"""

import asyncio
import hmac
import json
import logging
import os
import secrets
import socket
import struct
import sys
import tempfile
from pathlib import Path
from urllib.parse import urlsplit, parse_qs

from ..config import _is_loopback

from websockets.asyncio.server import serve as listen
from websockets.exceptions import ConnectionClosed, InvalidMessage, InvalidUpgrade

from ..storage import check_private_file, default_data_dir, private_directory
from .dispatch import DryRunOnly, MissingKey
from .session import Session


def socket_path(port):
    directory = default_data_dir()
    if sys.platform == "win32":
        private_directory(directory, dedicated=True)
        endpoint = directory / f"control-{port}.json"
        check_private_file(endpoint)
        return endpoint
    directory.mkdir(mode=0o700, exist_ok=True)
    info = directory.stat()
    if info.st_uid == os.getuid() and info.st_mode & 0o077 and not info.st_mode & 0o022:
        # Made earlier under the default umask: others could read it but never
        # write to it, so nothing can have been planted and tightening is safe.
        directory.chmod(0o700)
        info = directory.stat()
    if info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise PermissionError("~/.powerdive must be private (0700)")
    return directory / f"control-{port}.sock"


class Hub:
    def __init__(self, cfg, *, token=None):
        # Direct Hub users include the trusted desktop pipe and test harnesses.
        self.token = token
        self.connections = 0
        self.cfg = cfg
        self.sessions = set()

    async def websocket(self, ws):
        if self.connections >= 4:
            await ws.close(1013, "session limit reached")
            return
        self.connections += 1
        try:
            await self._websocket(ws)
        finally:
            self.connections -= 1

    async def _websocket(self, ws):
        url = urlsplit(ws.request.path)
        if url.path != "/v1/session":
            await ws.close(1008, "expected /v1/session")
            return
        s = Session(self.cfg, ws)
        try:
            raw = await asyncio.wait_for(ws.recv(), 10)
            if not isinstance(raw, str):
                raise ValueError
            first = json.loads(raw)
            if not isinstance(first["data"], dict):
                raise ValueError
            if first["type"] != "session.create":
                raise ValueError
            if self.token:
                auth = ws.request.headers.get("Authorization", "")
                presented = first["data"].pop("token", None) or parse_qs(url.query).get("token", [None])[0]
                if auth.startswith("Bearer "):
                    presented = auth[7:]
                if not isinstance(presented, str) or not hmac.compare_digest(presented.encode(), self.token.encode()):
                    await ws.close(1008, "unauthorized")
                    return
            await s.create(first["data"])
            self.sessions.add(s)
            async for msg in ws:
                try:
                    await s.receive(msg)
                except DryRunOnly as exc:
                    await s.emit("error", code="dry_run_only", message=str(exc))
                except MissingKey as exc:
                    await s.emit("error", code="missing_key", message=str(exc))
                except (
                    ValueError,
                    TypeError,
                    RecursionError,
                    OverflowError,
                    SyntaxError,
                    struct.error,
                ):
                    await s.emit(
                        "error",
                        code="bad_event",
                        message="Invalid event or busy session",
                    )
                except ConnectionClosed:
                    raise
                except Exception:
                    ws_logger().exception("Session event failed")
                    await s.emit("error", code="bad_event", message="Invalid event or busy session")
        except (ValueError, TypeError, KeyError, IndexError, RecursionError, TimeoutError):
            await ws.close(1008, "invalid session.create or missing consent")
        except ConnectionClosed:
            pass
        except Exception:
            ws_logger().exception("Session setup failed")
            await ws.close(1011, "session failed")
        finally:
            self.sessions.discard(s)
            await s.close()

    async def control(self, reader, writer, *, token=None):
        try:
            req = json.loads(await asyncio.wait_for(reader.readline(), 5))
            if token is not None:  # Windows loopback port: anyone local can connect
                presented = req.pop("token", None) if isinstance(req, dict) else None
                if not isinstance(presented, str) or not hmac.compare_digest(presented, token):
                    raise ValueError("unauthorized")
            if not self.sessions:
                result = {"offline": True}
            elif len(self.sessions) > 1:
                raise ValueError("connect only one app for MCP control")
            else:
                result = {"value": await next(iter(self.sessions)).call(**req)}
        except ValueError as exc:
            result = {"error": str(exc)}
        except Exception:
            result = {"error": "control request failed"}
        try:
            writer.write(json.dumps(result).encode() + b"\n")
            await writer.drain()
        finally:
            writer.close()


class _WindowsControl:
    """Loopback control server plus its endpoint file, removed on exit."""

    def __init__(self, server, path):
        self.server = server
        self.path = path

    async def __aenter__(self):
        return self

    async def __aexit__(self, *exc):
        self.path.unlink(missing_ok=True)
        self.server.close()
        await self.server.wait_closed()
        return False


async def _start_windows_control(hub, path):
    token = hub.token or secrets.token_hex(32)
    server = await asyncio.start_server(lambda r, w: hub.control(r, w, token=token), "127.0.0.1", 0, limit=256 << 10)
    path = Path(path)
    tmp = None
    try:
        fd, name = tempfile.mkstemp(dir=str(path.parent), prefix=path.name + ".", suffix=".tmp")
        tmp = Path(name)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(json.dumps({"port": server.sockets[0].getsockname()[1], "token": token}))
        os.replace(tmp, path)
    except BaseException:
        if tmp is not None:
            tmp.unlink(missing_ok=True)
        server.close()
        await server.wait_closed()
        raise
    return _WindowsControl(server, path)


class _ProbeFilter(logging.Filter):
    """Drop websockets' "opening handshake failed" traceback when the peer was
    only checking the port: the macOS app connects and closes to see whether a
    brain is listening, and plain HTTP clients send `Connection: close`. Any
    other handshake failure keeps its traceback."""

    def filter(self, record: logging.LogRecord) -> bool:
        if record.getMessage() != "opening handshake failed" or not record.exc_info:
            return True
        exc = record.exc_info[1]
        probe = isinstance(exc, InvalidUpgrade) or (
            isinstance(exc, InvalidMessage) and isinstance(exc.__cause__, EOFError)
        )
        return not probe


def ws_logger() -> logging.Logger:
    log = logging.getLogger("powerdive.server.ws")
    if not any(isinstance(f, _ProbeFilter) for f in log.filters):
        log.addFilter(_ProbeFilter())
    return log


def _sweep_stale(directory):
    """Only remove endpoints whose recorded loopback listener refuses connections."""
    for endpoint in directory.glob("control-*.json"):
        if not endpoint.stem.removeprefix("control-").isdigit() or endpoint.is_symlink():
            continue
        try:
            check_private_file(endpoint)
            raw = endpoint.read_bytes()
            port = json.loads(raw)["port"]
            if type(port) is not int or not 0 < port <= 65535:
                continue
            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
            except ConnectionRefusedError:
                if endpoint.read_bytes() == raw:
                    endpoint.unlink()
        except (ValueError, KeyError, TypeError, OSError):
            continue


async def serve(host, port, cfg, *, ready=None, unsafe_expose=False, legacy_loopback=False):
    if not _is_loopback(host) and (not unsafe_expose or legacy_loopback):
        raise ValueError("non-loopback binding requires --unsafe-expose and session authentication")
    hub = Hub(cfg, token=None if legacy_loopback else secrets.token_hex(32))
    async with listen(hub.websocket, host, port, max_size=8 << 20, origins=[None], logger=ws_logger()) as listener:
        bound_port = listener.sockets[0].getsockname()[1]
        path = socket_path(bound_port)
        if sys.platform == "win32":
            await asyncio.to_thread(_sweep_stale, path.parent)
            control = await _start_windows_control(hub, path)
        else:
            control = await asyncio.start_unix_server(hub.control, path)
        async with control:
            token_path = path.with_suffix(".json") if sys.platform != "win32" and hub.token else None
            try:
                if token_path:
                    with tempfile.NamedTemporaryFile(dir=path.parent, mode="w", delete=False) as fh:
                        json.dump({"token": hub.token}, fh)
                    os.replace(fh.name, token_path)
                if ready is not None:
                    ready(bound_port)
                await asyncio.Future()
            finally:
                if token_path:
                    token_path.unlink(missing_ok=True)

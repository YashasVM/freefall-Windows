"""Windows control channel: loopback TCP port + per-run token.

The token server and the endpoint reader are plain asyncio TCP, so they are
tested on every platform; the end-to-end serve test runs only on Windows.
"""

from __future__ import annotations

import asyncio
import json
import sys

import pytest

from powerdive import server
from powerdive.config import Config
from powerdive.mcp import Bridge


async def ask(port, payload):
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    try:
        writer.write((json.dumps(payload) + "\n").encode())
        await writer.drain()
        return json.loads(await reader.readline())
    finally:
        writer.close()


def test_control_port_needs_the_run_token_and_removes_its_endpoint(tmp_path):
    async def run():
        path = tmp_path / "control-1.json"
        control = await server._start_windows_control(server.Hub(Config()), path)
        async with control:
            endpoint = json.loads(path.read_text(encoding="utf-8"))
            assert set(endpoint) == {"port", "token"} and len(endpoint["token"]) == 64
            port = endpoint["port"]
            assert await ask(port, {"op": "tasks"}) == {"error": "unauthorized"}
            assert await ask(port, {"op": "tasks", "token": "wrong"}) == {"error": "unauthorized"}
            assert await ask(port, {"op": "tasks", "token": endpoint["token"]}) == {"offline": True}
        assert not path.exists()

    asyncio.run(run())


def test_bridge_reads_the_endpoint_or_falls_back(tmp_path):
    async def run():
        async def handler(reader, writer):
            writer.close()

        listener = await asyncio.start_server(handler, "127.0.0.1", 0)
        port = listener.sockets[0].getsockname()[1]
        good = tmp_path / "good.json"
        good.write_text(json.dumps({"port": port, "token": "tok-123"}), encoding="utf-8")
        reader, writer, token = await Bridge._open_windows(good)
        assert token == "tok-123"
        writer.close()
        for bad in ({"port": port}, {"port": "x", "token": "t"}, {"port": port, "token": 5}, []):
            (tmp_path / "bad.json").write_text(json.dumps(bad), encoding="utf-8")
            assert await Bridge._open_windows(tmp_path / "bad.json") is None, bad
        assert await Bridge._open_windows(tmp_path / "missing.json") is None
        listener.close()
        await asyncio.wait_for(listener.wait_closed(), 5)

    asyncio.run(run())


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only end to end")
def test_windows_serve_and_bridge_end_to_end(monkeypatch, tmp_path):
    from private_files import assert_private
    from test_server import ack, frame, send, until
    from websockets.asyncio.client import connect

    monkeypatch.setenv("USERPROFILE", str(tmp_path))
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "Local"))

    async def run():
        ready = asyncio.get_running_loop().create_future()

        cfg = Config(provider="fake:demo", decider="local", stt="fake:search")
        task = asyncio.create_task(server.serve("127.0.0.1", 0, cfg, ready=ready.set_result))
        try:
            port = await asyncio.wait_for(ready, 5)
            monkeypatch.setenv("POWERDIVE_PORT", str(port))
            control = server.socket_path(port)
            assert_private(control.parent)
            assert_private(control)
            endpoint = json.loads(control.read_text(encoding="utf-8"))
            assert await ask(endpoint["port"], {"op": "tasks", "token": endpoint["token"]}) == {"offline": True}
            bridge = Bridge()
            # No app connected: the brain answers offline and the bridge uses
            # its local dry-run session.
            assert isinstance(await bridge.call("tasks"), list)
            await bridge.close()
            async with connect(f"ws://127.0.0.1:{port}/v1/session", proxy=None) as ws:
                await send(ws, "session.create", token=endpoint["token"], mode="dry-run", modes=["dry-run"])
                await until(ws, "session.created", provider="fake:demo", decider="local")
                await ws.send(frame())
                await send(ws, "input.text.append", text="run the demo")
                for verb in ("say", "move", "click", "type", "done"):
                    cmd = (await until(ws, "computer.commands"))["cmds"][0]
                    assert cmd["mode"] == "dry-run" and cmd["line"].split()[0] == verb
                    await ack(ws, cmd)
                await until(ws, "task.updated", state="done")
                tasks = await bridge.call("tasks")
                assert tasks[0]["title"] == "run the demo" and bridge.local is None
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        assert not control.exists()

    asyncio.run(run())

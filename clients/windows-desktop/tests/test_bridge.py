"""Desktop helper tests. Use temporary Windows storage and no real provider, CLI, or interactive desktop."""

import asyncio
import importlib.util
import json
from pathlib import Path

import pytest

from powerdive import catalog, storage
from powerdive.providers import chatgpt


@pytest.fixture
def bridge(tmp_path, monkeypatch):
    spec = importlib.util.spec_from_file_location("desktop_adapter", Path(__file__).parents[1] / "src" / "bridge.py")
    adapter = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(adapter)
    monkeypatch.setattr(storage, "default_data_dir", lambda: tmp_path / "brain")
    return adapter


def test_history_is_bounded_and_context_is_independently_opted_in(bridge, tmp_path):
    assert bridge.context_text(False, False) == ""
    assert not (tmp_path / "brain").exists()
    store = bridge.database()
    try:
        with store.db as db:
            for index in range(105):
                bridge.history(
                    db, {"action": "record", "record": {"text": f"Task {index}", "demo": False, "routine": False}}
                )
            for kind in ("demo", "routine"):
                entry = {"text": "Skip me", "demo": False, "routine": False, kind: True}
                bridge.history(db, {"action": "record", "record": entry})
    finally:
        store.close()
    rows = bridge.service({"action": "history"})
    assert len(rows) == 100 and rows[-1]["text"] == "Task 7"
    bridge.service({"action": "saveMemory", "text": "Keep replies short"})
    assert bridge.context_text(False, False) == ""
    assert bridge.context_text(True, False) == "Preferences: Keep replies short"
    recent = bridge.context_text(False, True)
    assert "Skip me" not in recent and "Keep replies short" not in recent
    assert "Task 104" in recent and "Task 93" in recent and "Task 92" not in recent
    assert len(bridge.context_text(True, True)) <= 2000
    assert bridge.service({"action": "clearHistory"}) == []
    assert bridge.context_text(False, True) == ""
    assert "Keep replies short" in bridge.context_text(True, True)


def test_context_and_exact_replay_are_sent_only_after_capability_handshake(bridge, monkeypatch):
    routine = {"name": "Weekly", "plan": {"target": "Editor"}}
    create = {"type": "session.create", "data": {"target_app": "Editor", "capabilities": []}}
    text = {"type": "input.text.append", "data": {"text": "Run Weekly"}}
    packets = iter(
        [json.dumps(create), json.dumps(text), json.dumps({"type": text["type"], "data": {"text": "other"}})]
    )
    monkeypatch.setattr(bridge, "read_packet", lambda: next(packets))
    monkeypatch.setattr(bridge.Pipe, "write", lambda *_: None)

    async def run():
        pipe = bridge.SessionPipe("Keep replies short", routine)
        assert "routines" in json.loads(await pipe.recv())["data"]["capabilities"]
        with pytest.raises(ValueError):
            await pipe.send(json.dumps({"type": "session.created", "data": {}}))
        await pipe.send(json.dumps({"type": "session.created", "data": {"routines": True}}))
        assert json.loads(await pipe.recv()) == {"type": "memory.set", "data": {"text": "Keep replies short"}}
        assert json.loads(await pipe.recv()) == {"type": "routines.set", "data": {"routines": [routine]}}
        assert json.loads(await pipe.recv())["data"] == {"text": "Run Weekly", "routine_only": True}
        with pytest.raises(ValueError):
            await pipe.recv()

    asyncio.run(run())


def test_plan_requires_trusted_native_codex_and_chatgpt_login(bridge, monkeypatch):
    monkeypatch.setattr(chatgpt, "find_codex", lambda: None)
    with pytest.raises(bridge.UserError, match="trusted"):
        bridge.check_plan()
    monkeypatch.setattr(chatgpt, "find_codex", lambda: "fixture.exe")
    for status in ("api-key", "signed-out", "unknown"):
        monkeypatch.setattr(chatgpt, "login_status", lambda _, status=status: status)
        with pytest.raises(bridge.UserError, match="ChatGPT"):
            bridge.check_plan()
    monkeypatch.setattr(chatgpt, "login_status", lambda _: "chatgpt")
    assert bridge.service({"action": "checkPlan"}) is True


def test_catalog_only_visits_built_in_addresses_and_filters_vision_tools(bridge, monkeypatch):
    urls = []

    def fixture(url):
        urls.append(url)
        return {
            "data": [
                {"id": "text-only"},
                {"id": "vision", "architecture": {"input_modalities": ["image"]}, "supported_parameters": ["tools"]},
            ]
        }

    monkeypatch.setattr(catalog, "fetch", fixture)
    assert bridge.models("ollama") == ["text-only", "vision"]
    assert bridge.models("openrouter") == ["vision"]
    with pytest.raises(bridge.UserError):
        bridge.models("https://untrusted.invalid")
    assert urls == ["http://localhost:11434/v1/models", "https://openrouter.ai/api/v1/models"]


def test_dynamic_apps_choose_only_unique_targets(bridge):
    apps = ["Spotify", "Figma", "Slack", "VS Code", "Calculator"]
    assert bridge.app_match("fig ma", apps, []) == ("installed", 1)
    assert bridge.app_match("spot a fly", apps, []) == ("installed", 0)
    assert bridge.app_match("calculater", apps, []) == ("installed", 4)
    assert bridge.app_match("slap", apps, []) is None
    assert bridge.app_match("vs cold", apps, []) is None
    assert bridge.app_match("Figma", apps, ["Figma"]) == ("running", 0)
    assert bridge.app_match("Figma", apps, ["Figma", "Figma"]) is None
    assert bridge.app_match("Figma", ["Fig ma", "Figma"], []) is None


def test_partial_header_is_clean_eof(bridge, monkeypatch):
    import io

    for n in range(5):
        monkeypatch.setattr(bridge, "source", io.BytesIO(bytes(n)), raising=False)
        assert bridge.read_packet() is None


def test_failed_warm_stream_retires_before_reading_pcm_as_json(bridge, monkeypatch):
    from powerdive.audio import local_speech, windows_worker

    packets = iter(
        [
            json.dumps({"voice": "prepare", "model": "whisper:small"}),
            json.dumps({"voice": "dictate", "model": "whisper:small"}),
            b"raw pcm",
            "finish",
        ]
    )

    async def fail(request, write, read):
        write(json.dumps({"error": "decoder"}))

    monkeypatch.setattr(local_speech, "preload", lambda _: None)
    monkeypatch.setattr(windows_worker, "speech", fail)
    monkeypatch.setattr(bridge, "read_packet", lambda: next(packets))
    monkeypatch.setattr(bridge.Pipe, "write", lambda *_: None)
    asyncio.run(bridge.main())
    assert next(packets) == b"raw pcm"


def test_fragments_initials_and_uncertain_dictation(bridge):
    apps = ["OBS Studio", "Visual Studio Code", "Spotify", "Google Chrome"]
    for name in ("OBS", "O B S", "OP something", "ob"):
        assert bridge.app_match(name, apps, []) == ("installed", 0)
    assert bridge.app_match("VSC", apps, []) == ("installed", 1)
    assert bridge.app_match("Spot", apps, []) == ("installed", 2)
    assert bridge.app_match("Chrome", apps, []) == ("installed", 3)
    assert bridge.app_match("OP", apps, []) is None
    assert bridge.app_match("OP something", [*apps, "Opera"], []) == ("installed", 4)
    suggestions = []
    assert bridge.app_match("OP something", ["Opera", "OpenOffice"], [], suggestions) is None
    assert sorted(suggestions) == ["OpenOffice", "Opera"]
    for unsafe in ("o", "open", "OBS and delete", "OBS --startrecording", "something"):
        assert bridge.app_match(unsafe, apps, []) is None


def test_running_stem_maps_back_to_real_process(bridge):
    fake = type("Catalog", (), {"shell": None, "entries": lambda self: ([], ["OBS Studio"])})
    assert bridge.open_installed("OBS", ["obs64"], fake()) == {"focus": "obs64"}

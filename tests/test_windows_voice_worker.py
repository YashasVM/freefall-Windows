"""Headless contract tests. No physical audio devices, models or network."""

import asyncio
import errno
import io
import json
import os
import runpy
import struct
import sys
from pathlib import Path
from types import SimpleNamespace

import httpx
import pytest

from powerdive.audio import local_speech as local
from powerdive.audio.windows_worker import speech

MODEL = "canary:180m-flash"
START = {"voice": "dictate", "model": MODEL, "language": "fr", "rate": 8000}
CHUNK = b"\x01\x10" * 2000


@pytest.fixture(autouse=True)
def runtime(monkeypatch):
    monkeypatch.setenv("HF_HUB_OFFLINE", "0")
    monkeypatch.setattr(local, "python_supported", lambda: True)
    monkeypatch.setattr(local, "runtime_available", lambda: True)
    monkeypatch.setattr(local, "installed", lambda spec: spec == MODEL)
    monkeypatch.setattr(local, "_run", lambda *a: pytest.fail("unexpected inference"))
    monkeypatch.setattr(httpx.Client, "send", lambda *a, **kw: pytest.fail("unexpected download"))


def run(request, *chunks):
    packets = iter(chunks)
    output = []
    asyncio.run(speech(request, lambda msg: output.append(json.loads(msg)), lambda: next(packets, None)))
    return output


def test_private_bridge_stream_never_enters_a_planner(monkeypatch):
    bridge = Path(__file__).parents[1] / "clients/windows-desktop/src/bridge.py"
    header = struct.Struct(">BI")

    def packet(value):
        data = value.encode() if isinstance(value, str) else value
        return header.pack(1 if isinstance(value, str) else 2, len(data)) + data

    async def transcribe(self, pcm, rate):
        assert pcm == CHUNK * 2
        return "stop and send now"

    monkeypatch.setattr(local.LocalTranscription, "transcribe", transcribe)
    monkeypatch.setitem(sys.modules, "powerdive.server", None)
    source = io.BytesIO(b"".join(packet(p) for p in [json.dumps(START), CHUNK, CHUNK, "finish"]))
    sink = io.BytesIO()
    with monkeypatch.context() as streams:
        streams.setattr(sys, "stdin", SimpleNamespace(buffer=source))
        streams.setattr(sys, "stdout", SimpleNamespace(buffer=sink))
        runpy.run_path(str(bridge), run_name="__main__")

    sink.seek(0)
    results = []
    while frame := sink.read(header.size):
        kind, size = header.unpack(frame)
        assert kind == 1
        results.append(json.loads(sink.read(size)))
    assert results == [{"ready": True, "stream": 1}, {"text": "stop and send now"}]


def test_only_complete_dictation_yields_text(monkeypatch):
    calls = []

    async def transcribe(self, pcm, rate):
        assert os.environ["HF_HUB_OFFLINE"] == "1"
        calls.append((self.name, self.language_hint, rate, len(pcm)))
        return "unfinished" if len(pcm) < 10 * len(CHUNK) else "  final draft  "

    monkeypatch.setattr(local.LocalTranscription, "transcribe", transcribe)
    assert run(START, *([CHUNK] * 10), "finish") == [
        {"ready": True, "stream": 1},
        {"partial": "unfinished"},
        {"text": "final draft"},
    ]
    assert calls == [(MODEL, "fr", 8000, n * len(CHUNK)) for n in [8, 10]]


def test_slow_decoder_does_not_queue_partial_work(monkeypatch):
    calls = []
    release = asyncio.Event()
    packets = iter([CHUNK] * 100)

    def read():
        return next(packets, "finish")

    async def decode(self, pcm, rate):
        calls.append(len(pcm))
        await release.wait()
        return "draft"

    async def drive():
        output = []
        loop = asyncio.get_running_loop()

        def packet():
            data = read()
            if data == "finish":
                loop.call_soon_threadsafe(release.set)
            return data

        await asyncio.wait_for(speech(START, lambda msg: output.append(json.loads(msg)), packet), 5)
        return output

    monkeypatch.setattr(local.LocalTranscription, "transcribe", decode)
    assert asyncio.run(drive()) == [{"ready": True, "stream": 1}, {"text": "draft"}]
    assert calls == [8 * len(CHUNK), 100 * len(CHUNK)]


@pytest.mark.parametrize(
    ("chunks", "error"),
    [
        ([CHUNK], "audio"),  # EOF never means accept
        ([CHUNK, "run"], "audio"),
        ([CHUNK, b""], "audio"),
        ([b"x", "finish"], "audio"),
        ([CHUNK * 121], "audio"),
        ([CHUNK * 120, CHUNK], "audio"),
        ([b"\0" * 4000, "finish"], "silence"),
        ([CHUNK[:100], "finish"], "silence"),
        (["finish"], "silence"),
    ],
)
def test_bad_frames_and_silence_cannot_create_a_draft(chunks, error, monkeypatch):
    async def preview(*args):
        return "provisional text"

    monkeypatch.setattr(local.LocalTranscription, "transcribe", preview)
    output = run(START, *chunks)
    assert output[-1] == {"error": error}
    assert all("text" not in message for message in output)


@pytest.mark.parametrize(
    ("change", "error"),
    [
        ({"rate": 7999}, "audio"),
        ({"rate": 96001}, "audio"),
        ({"rate": 16000.0}, "audio"),
        ({"language": "pl"}, "language"),
        ({"model": "whisper:small", "language": ""}, "missing"),
        ({"model": "../other"}, "model"),
        ({"model": "openai:remote"}, "model"),
        ({"url": "invalid"}, "operation"),
        ({"voice": "live"}, "operation"),
        ({"voice": "install"}, "operation"),
    ],
)
def test_invalid_requests_rejected_before_ready(change, error):
    assert run({**START, **change}) == [{"error": error}]


@pytest.mark.parametrize(("check", "code"), [("python_supported", "python"), ("runtime_available", "runtime")])
def test_runtime_blocks_microphone_and_download_but_allows_removal(monkeypatch, check, code):
    removed = []
    monkeypatch.setattr(local, check, lambda: False)
    monkeypatch.setattr(local, "remove", removed.append)
    monkeypatch.setattr(local, "install", lambda *a, **kw: pytest.fail("downloaded unusable model"))
    catalog = run({"voice": "catalog"})[0]
    assert catalog["runtime"] is False and catalog["runtimeError"] == code
    canary = next(m for m in catalog["models"] if m["id"] == MODEL)
    assert canary["languages"] == ["en", "de", "es", "fr"] and canary["installed"]
    assert run(START) == [{"error": code}]
    assert run({"voice": "install", "model": MODEL}) == [{"error": code}]
    assert run({"voice": "remove", "model": MODEL}) == [{}]
    assert removed == [MODEL]


@pytest.mark.parametrize(
    ("cause", "error"),
    [
        (PermissionError("private"), "storage"),
        (OSError(errno.ENOSPC, "private"), "space"),
        (httpx.ConnectError("private"), "network"),
        (None, "integrity"),
    ],
)
def test_download_errors_are_sanitized(monkeypatch, cause, error):
    def install(model, progress):
        assert model == MODEL
        for value in (0.5, 0.501, 0.998):
            progress(value)
        raise local.LocalSpeechError("private") from cause

    monkeypatch.setattr(local, "install", install)
    assert run({"voice": "install", "model": MODEL}) == [{"progress": 50}, {"progress": 99}, {"error": error}]


@pytest.mark.parametrize("fails", [False, True])
def test_runtime_failure_and_empty_output(monkeypatch, fails):
    async def transcribe(*args):
        if fails:
            raise RuntimeError("private exception")
        return "  "

    monkeypatch.setattr(local.LocalTranscription, "transcribe", transcribe)
    assert run(START, CHUNK, "finish")[-1] == {"error": "decoder" if fails else "empty"}


def test_click_and_hardware_mute_are_distinct():
    assert run(START, b"\xff\x7f" + bytes(7998), "finish")[-1] == {"error": "silence"}
    assert run(START, bytes(16000), "finish")[-1] == {"error": "muted"}


def test_failed_preview_does_not_lose_final(monkeypatch):
    async def decode(self, pcm, rate):
        if len(pcm) == 8 * len(CHUNK):
            raise RuntimeError("preview failed")
        return "real request"

    monkeypatch.setattr(local.LocalTranscription, "transcribe", decode)
    assert run(START, *([CHUNK] * 10), "finish")[-1] == {"text": "real request"}


def test_multilingual_live_stop_and_noise(monkeypatch):
    from powerdive.audio.utterance import clean_transcript

    async def decode(*args):
        return "Um, hey please can you arrête !"

    monkeypatch.setattr(local.LocalTranscription, "transcribe", decode)
    assert run(dict(START, final_only=True), CHUNK, "finish")[-1]["stop"]
    for text in ["Thank you.", "Thanks for watching.", "MBC News", "Subscribe", "Amara.org",
                 "[BLANK_AUDIO]", "a loop a loop a loop"]:
        assert clean_transcript(text) == ""
    assert clean_transcript("Type thank you.") == "Type thank you."


def test_long_recording_is_decoded_in_bounded_chunks(monkeypatch):
    lengths = []

    async def decode(self, pcm, rate):
        lengths.append(len(pcm))
        return f"part {len(lengths)}"

    monkeypatch.setattr(local.LocalTranscription, "transcribe", decode)
    result = run(dict(START, final_only=True), CHUNK * 120, CHUNK * 8, "finish")
    assert result[-1] == {"text": "part 1 part 2"}
    assert lengths == [8000 * 56, 8000 * 8]

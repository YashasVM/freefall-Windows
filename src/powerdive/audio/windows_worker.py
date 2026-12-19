"""Isolated Windows dictation worker. No Hub, planner, tools, or hosted STT.

Desktop dictation may reuse a decoder across utterances. Only an explicit install may download files.
The parent owns the microphone, the deadline and the lifetime of the child.
"""

from __future__ import annotations

import asyncio
import errno
import json
import os
from collections.abc import Callable

import httpx

from . import local_speech as local
from .stt import LANGUAGES
from .utterance import clean_transcript, is_stop
from .vad import rms_dbfs

Read = Callable[[], bytes | str | None]
Write = Callable[[str], None]


def _runtime_error(model: str = local.DEFAULT) -> str | None:
    if not local.python_supported():
        return "python"
    if local.MODELS[model].kind == "transcribe-cpp":
        return None if local.runtime_available(model) else "runtime"
    return None if local.runtime_available() else "runtime"


def _catalog() -> dict:
    error = _runtime_error()
    return {
        "runtime": error is None,
        "runtimeError": error,
        "models": [
            {
                "id": name,
                "bytes": sum(size for _, size, _ in item.files.values()),
                "installed": local.installed(name),
                "languages": list(LANGUAGES if item.kind == "whisper" else item.languages),
            }
            for name, item in local.MODELS.items()
        ],
    }


def _install(model: str, write: Write) -> dict:
    last = -1

    def progress(value: float) -> None:
        nonlocal last
        percent = int(value * 100)
        if percent != last:
            write(json.dumps({"progress": percent}))
            last = percent

    local.install(model, progress=progress)
    return {}


async def _dictate(request: dict, write: Write, read: Read) -> dict:
    model, rate = request["model"], request.get("rate")
    language = request.get("language", "")
    if type(rate) is not int or not 8000 <= rate <= 96000:
        return {"error": "audio"}
    item = local.MODELS[model]
    if language != "" and language not in (LANGUAGES if item.kind == "whisper" else item.languages):
        return {"error": "language"}
    if not local.installed(model):
        return {"error": "missing"}

    # Even if a model is removed between discovery and loading, the resolver
    # must not attempt to fetch a replacement. A prepared worker is bound to one model.
    os.environ["HF_HUB_OFFLINE"] = "1"
    stt = local.LocalTranscription(model, language)
    pcm = bytearray()
    window = rate // 50 * 2
    checked = loud = 0
    preview: asyncio.Task[str] | None = None
    next_preview = rate * 4  # two seconds of mono signed PCM16
    write(json.dumps({"ready": True, "stream": 1}))
    try:
        while True:
            chunk = await asyncio.to_thread(read)
            if chunk == "finish":
                break
            if not isinstance(chunk, bytes) or not chunk or len(chunk) % 2 or len(pcm) + len(chunk) > rate * 240:
                return {"error": "audio"}
            pcm.extend(chunk)
            while loud < 3 and checked + window <= len(pcm):
                loud += rms_dbfs(pcm[checked : checked + window]) > -55
                checked += window
            voiced = loud >= 3

            # A slow decoder must never back up the pipe or queue snapshots.
            # Use at most one provisional decode, then always decode the full
            # utterance at release. Previews are never concatenated into it.
            if preview and preview.done():
                try:
                    text = clean_transcript(preview.result())
                except Exception:
                    text = ""
                if text:
                    write(json.dumps({"partial": text[:4000]}))
                preview = None
            if (
                not request.get("final_only") and voiced and preview is None
                and next_preview <= len(pcm) <= rate * 56
            ):
                preview = asyncio.create_task(stt.transcribe(bytes(pcm), rate))
                next_preview = len(pcm) + rate * 6
        if len(pcm) >= rate and not any(pcm):
            return {"error": "muted"}
        if loud < 3 or len(pcm) < rate // 5:
            return {"error": "silence"}
        if preview:
            await asyncio.gather(preview, return_exceptions=True)
        parts = []
        for i in range(0, len(pcm), rate * 56):
            part = await stt.transcribe(bytes(pcm[i : i + rate * 56]), rate)
            parts.append(clean_transcript(part))
        text = clean_transcript(" ".join(parts))
        if request.get("final_only") and is_stop(text):
            return {"text": text, "stop": True}
        return {"text": text[:4001]} if text else {"error": "empty"}
    finally:
        if preview:
            preview.cancel()
            await asyncio.gather(preview, return_exceptions=True)


async def _run(request: dict, write: Write, read: Read) -> dict:
    action = request.get("voice")
    if request == {"voice": "catalog"}:
        return _catalog()
    model = request.get("model")
    if not isinstance(model, str) or model not in local.MODELS:
        return {"error": "model"}
    if action in ("install", "remove") and set(request) == {"voice", "model"}:
        if action == "remove":
            local.remove(model)
            return {}
        if error := _runtime_error(model):
            return {"error": error}
        return _install(model, write)
    if action == "dictate" and request.keys() <= {"voice", "model", "language", "rate", "final_only"}:
        if error := _runtime_error(model):
            return {"error": error}
        return await _dictate(request, write, read)
    return {"error": "operation"}


async def speech(request: dict, write: Write, read: Read) -> None:
    """Return only known error codes. Paths, provider messages and raw exceptions stay private."""
    try:
        result = await _run(request, write, read)
    except (local.LocalSpeechError, OSError) as exc:
        cause = exc.__cause__ or exc
        if isinstance(cause, httpx.HTTPError):
            code = "network"
        elif isinstance(cause, OSError):
            code = "space" if cause.errno == errno.ENOSPC else "storage"
        elif request.get("voice") == "install":
            code = "integrity"
        else:
            code = "decoder"
        result = {"error": code}
    except Exception:
        result = {"error": "decoder" if request.get("voice") == "dictate" else "worker"}
    write(json.dumps(result))

"""No network, device, or real Codex session is used here."""

import asyncio
import json
from unittest.mock import AsyncMock

import httpx
import pytest

from powerdive.audio import codex_dictation as voice


def test_authentication_and_stop_command():
    client = AsyncMock()
    client.request.return_value = {"authMethod": "chatgpt", "authToken": "fixture"}
    http = AsyncMock()
    http.post.side_effect = [httpx.Response(401), httpx.Response(200, json={"text": "Stop."})]
    result = asyncio.run(voice.transcribe(client, http, bytes(8000), 16000))
    assert result == {"text": "Stop.", "stop": True}
    assert [c.args[1]["refreshToken"] for c in client.request.call_args_list] == [False, True]
    assert http.post.call_args.args == ("https://chatgpt.com/backend-api/transcribe",)
    assert http.post.call_args.kwargs["files"]["file"][1].startswith(b"RIFF")


@pytest.mark.parametrize("status,code", [(403, "codex_auth"), (429, "dictation_limit"), (503, "dictation_service")])
def test_errors_are_sanitized(status, code):
    client = AsyncMock()
    client.request.return_value = {"authMethod": "chatgpt", "authToken": "fixture"}
    http = AsyncMock()
    http.post.return_value = httpx.Response(status, text="sensitive error")
    assert asyncio.run(voice.transcribe(client, http, bytes(8000), 16000)) == {"error": code}


def test_api_key_session_cannot_upload():
    client = AsyncMock()
    client.request.return_value = {"authMethod": "apikey", "authToken": "fixture"}
    http = AsyncMock()
    assert asyncio.run(voice.transcribe(client, http, bytes(8000), 16000)) == {"error": "codex_auth"}
    http.post.assert_not_called()


@pytest.mark.parametrize("packets", [[bytes(12000), "finish"], [bytes(24000), "finish"], [b"x"], [b"xx", None]])
def test_silence_malformed_audio_and_cancel_never_upload(packets):
    http = AsyncMock()
    events = []
    result = asyncio.run(voice.record({"rate": 16000}, iter(packets).__next__, events.append, None, http))
    assert json.loads(events[0]) == {"ready": True, "stream": 1}
    assert result["error"] in ("silence", "muted", "audio")
    http.post.assert_not_called()

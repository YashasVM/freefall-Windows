"""Codex dictation for the Windows host. Only final, non-silent recordings leave the worker."""

import asyncio
import io
import json
import wave

import httpx

from powerdive.audio.utterance import clean_transcript, is_stop
from powerdive.audio.vad import rms_dbfs
from powerdive.config import Config
from powerdive.providers import chatgpt

MODEL = "codex:dictation"
URL = "https://chatgpt.com/backend-api/transcribe"


def wav(pcm, rate):
    output = io.BytesIO()
    with wave.open(output, "wb") as audio:
        audio.setnchannels(1)
        audio.setsampwidth(2)
        audio.setframerate(rate)
        audio.writeframes(pcm)
    return output.getvalue()


async def transcribe(client, http, pcm, rate):
    """Use the signed-in app-server. Never persist credentials or return them over IPC."""
    audio = wav(pcm, rate)
    for refresh in (False, True):
        try:
            auth = await client.request("getAuthStatus", {"includeToken": True, "refreshToken": refresh}, timeout=6)
            if auth.get("authMethod") != "chatgpt" or not auth.get("authToken"):
                return {"error": "codex_auth"}
        except Exception:
            return {"error": "codex_auth"}
        try:
            response = await http.post(
                URL,
                headers={"Authorization": "Bearer " + auth["authToken"]},
                files={"file": ("audio.wav", audio, "audio/wav")},
            )
        except httpx.HTTPError:
            return {"error": "dictation_network"}
        if response.status_code == 401:
            continue
        if response.status_code == 403:
            return {"error": "codex_auth"}
        if response.status_code == 429:
            return {"error": "dictation_limit"}
        if not response.is_success:
            return {"error": "dictation_service"}
        try:
            text = response.json()["text"]
        except (ValueError, KeyError, TypeError):
            return {"error": "dictation_service"}
        if not isinstance(text, str) or len(text) > 4000:
            return {"error": "dictation_service"}
        text = clean_transcript(text)
        return {"text": text, "stop": is_stop(text)} if text else {"error": "empty"}
    return {"error": "codex_auth"}


async def record(request, read, write, connection, http):
    rate = request.get("rate")
    if type(rate) is not int or not 8000 <= rate <= 96000 or request.get("language"):
        return {"error": "audio"}
    write(json.dumps({"ready": True, "stream": 1}))
    pcm = bytearray()
    while True:
        packet = await asyncio.to_thread(read)
        if packet == "finish":
            break
        if not isinstance(packet, bytes) or not packet or len(packet) % 2 or len(pcm) + len(packet) > rate * 240:
            return {"error": "audio"}
        pcm.extend(packet)
    if len(pcm) >= rate and not any(pcm):
        return {"error": "muted"}
    step = rate // 50 * 2
    voiced = 0
    for offset in range(0, len(pcm) - step + 1, step):
        voiced += rms_dbfs(pcm[offset : offset + step]) > -55
        if voiced >= 3:
            break
    if voiced < 3 or len(pcm) < rate // 5:
        return {"error": "silence"}
    try:
        client = await asyncio.wait_for(connection, 15)
    except Exception:
        return {"error": "codex_auth"}
    try:
        return await asyncio.wait_for(transcribe(client, http, pcm, rate), 24)
    except TimeoutError:
        return {"error": "dictation_network"}


async def serve(read, write):
    # Overlap Codex startup with recording. Do not send audio before the finish packet.
    provider = chatgpt.create("default", Config())
    connection = asyncio.create_task(provider._client())
    try:
        async with httpx.AsyncClient(trust_env=False, follow_redirects=False, timeout=15) as http:
            while packet := await asyncio.to_thread(read):
                request = json.loads(packet)
                if request.get("voice") != "dictate" or request.get("model") != MODEL:
                    return
                result = await record(request, read, write, connection, http)
                write(json.dumps(result))
                if result.get("error") in ("audio", "codex_auth"):
                    return
    finally:
        connection.cancel()
        await asyncio.gather(connection, return_exceptions=True)
        await chatgpt.close_all()

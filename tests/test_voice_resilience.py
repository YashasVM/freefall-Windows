import array
import asyncio
import math
from types import SimpleNamespace

from powerdive.audio import VoicePipeline
from powerdive.audio.sources import resample
from powerdive.audio.stt import OpenAITranscription, _transcript
from powerdive.audio.vad import rms_dbfs


def test_polyphase_rejects_aliasing():
    def tone(hz):
        pcm = array.array("h", (int(20000 * math.sin(math.tau * hz * i / 48000)) for i in range(4800)))
        return resample(pcm.tobytes(), 48000, 16000)[100:-100]

    assert rms_dbfs(tone(1000)) > -10
    assert rms_dbfs(tone(11000)) < -50


def test_whisper_context_and_segment_filter():
    stt = OpenAITranscription("whisper-1", None, "unused")
    assert stt.form("Figma") == {"model": "whisper-1", "response_format": "verbose_json", "prompt": "Figma"}
    assert _transcript({"segments": [{"text": "stop", "no_speech_prob": 0.99},
                                     {"text": "open", "avg_logprob": -2}, {"text": "notes"}]}) == "notes"


def test_self_correction_only_executes_final():
    async def check():
        ready = asyncio.Event()
        results = iter(["delete that email now", "wait no archive it"])
        actions = []

        async def decode(*args):
            ready.set()
            return next(results)

        async def chunks():
            for _ in range(2):
                yield b"\x40\x1f" * 1600, 16000
            await ready.wait()
            assert not actions
            yield bytes(16000), 16000

        pipeline = VoicePipeline(SimpleNamespace(transcribe=decode), None, partial_every_s=0, on_intent=actions.append)
        await pipeline.run(chunks())
        assert actions == ["wait no archive it"]

    asyncio.run(check())


def test_gemini_vocabulary_and_upload_rate(monkeypatch):
    import base64
    import io
    import wave

    import httpx

    from powerdive.audio import stt

    async def post(url, **kwargs):
        body = kwargs["json"]
        audio, hint = body["contents"][0]["parts"]
        assert hint["text"].endswith("Figma")
        assert body["generationConfig"]["maxOutputTokens"] == 2048
        with wave.open(io.BytesIO(base64.b64decode(audio["inline_data"]["data"]))) as wav:
            assert wav.getframerate() == 16000
            assert wav.getnframes() == 1600
        return httpx.Response(200, json={"candidates": []})

    monkeypatch.setattr(stt, "client", lambda _: SimpleNamespace(post=post))
    backend = stt.GeminiTranscription("fixture", "unused", "unused")
    assert asyncio.run(backend.transcribe(bytes(4800), 24000, prompt="Figma")) == ""

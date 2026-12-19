"""Audio sources yielding mono PCM16 chunks: WAV files (real-time paced or
fast) and the live microphone (optional `voice` extra)."""

from __future__ import annotations

import array
import asyncio
import math
import os
from functools import lru_cache
import wave
from pathlib import Path
from typing import AsyncIterator

CHUNK_MS = 30


def read_wav(path: str | Path) -> tuple[bytes, int]:
    """Return (mono PCM16LE bytes, sample_rate). Reject incomplete frames before transcription."""
    with wave.open(str(path), "rb") as w:
        if w.getsampwidth() != 2:
            raise ValueError("only 16-bit PCM WAV is supported")
        rate = w.getframerate()
        ch = w.getnchannels()
        frames = w.getnframes()
        data = w.readframes(frames)
        if len(data) != frames * ch * 2:
            raise ValueError("truncated PCM WAV: audio ends before the declared frame count")
        # getnframes() rounds down. A further read stays inside the WAV data chunk.
        if w.readframes(1):
            raise ValueError("truncated PCM WAV: incomplete final frame")
    if ch == 1:
        return data, rate
    samples = array.array("h")
    samples.frombytes(data)
    mono = array.array("h", (sum(samples[i : i + ch]) // ch for i in range(0, len(samples), ch)))
    return mono.tobytes(), rate


def write_wav(path: str | Path, pcm: bytes, rate: int) -> None:
    if rate <= 0:
        raise ValueError("WAV sample rate must be positive")
    if len(pcm) % 2:
        raise ValueError("PCM16 audio must contain whole samples")
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)


@lru_cache(maxsize=1024)
def _phase(src: int, dst: int, phase: int) -> tuple[float, ...]:
    """Windowed sinc taps for one fractional position, normalized for unity DC gain."""
    cutoff = min(1.0, dst / src) * 0.9
    radius = min(128, math.ceil(12 / cutoff))
    taps = []
    for offset in range(-radius + 1, radius + 1):
        x = offset - phase / dst
        z = math.pi * cutoff * x
        taps.append((math.sin(z) / z if z else 1.0) * (1 + math.cos(math.pi * x / radius)))
    total = sum(taps)
    return tuple(k / total for k in taps)


def resample(pcm: bytes, src: int, dst: int) -> bytes:
    """Polyphase low-pass conversion of mono PCM16, also without the local STT extra."""
    if src <= 0 or dst <= 0 or len(pcm) % 2:
        raise ValueError("expected whole PCM16 samples and positive rates")
    if src == dst or not pcm:
        return pcm
    samples = array.array("h", pcm)
    count = len(samples) * dst // src
    stride = dst // math.gcd(src, dst)
    radius = len(_phase(src, dst, 0)) // 2
    padded = samples[:1] * (radius - 1) + samples + samples[-1:] * radius
    try:
        import numpy as np
    except ImportError:
        np = None
    if np is not None and stride <= 1024:
        windows = np.lib.stride_tricks.sliding_window_view(np.frombuffer(padded, dtype=np.int16), 2 * radius)
        result = np.empty(count)
        for i in range(min(stride, count)):
            start, phase = divmod(i * src, dst)
            output = result[i::stride]
            output[:] = windows[start::(stride * src // dst)][:len(output)] @ _phase(src, dst, phase)
        return np.clip(np.rint(result), -32768, 32767).astype(np.int16).tobytes()
    out = array.array("h")
    for i in range(count):
        start, phase = divmod(i * src, dst)
        value = sum(k * padded[start + j] for j, k in enumerate(_phase(src, dst, phase)))
        out.append(max(-32768, min(32767, round(value))))
    return out.tobytes()


async def wav_chunks(
    path: str | Path, realtime: bool = True, chunk_ms: int = CHUNK_MS
) -> AsyncIterator[tuple[bytes, int]]:
    # PowerShell can pass ~ through to --voice-file. Keep explicit ./~/ paths literal.
    source = Path(path).expanduser() if str(path).startswith(("~/", "~" + os.sep)) else path
    try:
        pcm, rate = read_wav(source)
    except OSError as exc:
        # Keep the user's spelling in errors so a profile name cannot break redirected output.
        if exc.filename == str(source):
            exc.filename = str(path)
        raise
    step = rate * chunk_ms // 1000 * 2
    for i in range(0, len(pcm), step):
        if realtime:
            await asyncio.sleep(chunk_ms / 1000)
        yield pcm[i : i + step], rate


async def mic_chunks(rate: int = 16000, chunk_ms: int = CHUNK_MS) -> AsyncIterator[tuple[bytes, int]]:
    """Live microphone via sounddevice (pip install 'powerdive[voice]')."""
    try:
        import sounddevice as sd
    except ImportError as exc:  # pragma: no cover - optional
        raise RuntimeError("live mic needs the voice extra: pip install 'powerdive[voice]'") from exc
    loop = asyncio.get_running_loop()
    q: asyncio.Queue[bytes] = asyncio.Queue()

    def cb(indata, frames, t, status):  # pragma: no cover - needs hardware
        loop.call_soon_threadsafe(q.put_nowait, bytes(indata))

    def open_input(hz: int):
        return sd.RawInputStream(samplerate=hz, channels=1, dtype="int16",
                                 blocksize=hz * chunk_ms // 1000, callback=cb)

    native = rate
    try:
        stream = open_input(rate)
    except (sd.PortAudioError, ValueError):
        native = int(sd.query_devices(kind="input")["default_samplerate"])
        stream = open_input(native)
    with stream:
        while True:
            chunk = await q.get()
            if native != rate:
                chunk = await asyncio.to_thread(resample, chunk, native, rate)
            yield chunk, rate

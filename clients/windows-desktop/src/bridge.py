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
source = sys.stdin.buffer
sink = sys.stdout.buffer
sys.stdout = sys.stderr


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


async def speech(request):
    """Run only a catalogued on-device model, without any planner credentials."""
    from freefall.audio import local_speech

    pipe = Pipe()
    action = request["voice"]
    model = request.get("model")
    if action == "catalog":
        result = {
            "runtime": local_speech.python_supported() and local_speech.runtime_available(),
            "models": [
                {
                    "id": name,
                    "bytes": sum(size for _, size, _ in item.files.values()),
                    "installed": local_speech.installed(name),
                }
                for name, item in local_speech.MODELS.items()
            ],
        }
    elif model not in local_speech.MODELS:
        raise ValueError("invalid voice model")
    elif action == "install":
        last = -1

        def progress(value):
            nonlocal last
            percent = int(value * 100)
            if percent != last:
                pipe.write(json.dumps({"progress": percent}))
                last = percent

        local_speech.install(model, progress=progress)
        result = {}
    elif action == "remove":
        local_speech.remove(model)
        result = {}
    elif action == "dictate":
        if local_speech.problem(model):
            await pipe.send(json.dumps({"error": "missing"}))
            return
        await pipe.send(json.dumps({"ready": True}))
        pcm = read_packet()
        rate = request["rate"]
        if not isinstance(pcm, bytes) or len(pcm) % 2 or not 8000 <= rate <= 96000 or len(pcm) > rate * 60:
            raise ValueError("invalid microphone data")
        stt = local_speech.LocalTranscription(model)
        result = {"text": await stt.transcribe(pcm, rate)}
    else:
        raise ValueError("unsupported speech operation")
    await pipe.send(json.dumps(result))


async def main():
    # Wait for the host to attach the process to its Job Object before imports.
    init = json.loads(read_packet())
    if "voice" in init:
        await speech(init)
        return
    from freefall.config import Config
    from freefall.server import Hub

    cfg = Config(provider=init["provider"], decider="local", app_notes=False, log_sessions=False)
    if init["key"]:
        os.environ["DESKTOP_PROVIDER_KEY"] = init.pop("key")
        cfg.set_key_env(cfg.provider.partition(":")[0], "DESKTOP_PROVIDER_KEY")
    pipe = Pipe()
    await pipe.send("freefall-ready/1 " + cfg.provider)
    await Hub(cfg).websocket(pipe)


if __name__ == "__main__":
    asyncio.run(main())

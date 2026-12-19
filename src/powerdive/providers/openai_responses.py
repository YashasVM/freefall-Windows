"""Stream text commands from the OpenAI Responses SSE endpoint."""

import base64
import os
from dataclasses import asdict

from ._http import sse_json
from .base import Frame, Message, ProviderError, StreamTiming


def image_part(frame: Frame):
    data = base64.b64encode(frame.jpeg).decode("ascii")
    return {"type": "input_image", "image_url": "data:image/jpeg;base64," + data}


def inputs(messages, images):
    items = [{"role": m.role, "content": m.content} for m in messages]
    if images:
        if not items or items[-1]["role"] != "user":
            items.append({"role": "user", "content": ""})
        text = items[-1]["content"]
        parts = [{"type": "input_text", "text": text}] if text else []
        items[-1]["content"] = parts + [image_part(f) for f in images]
    return items


class OpenAIResponses:
    supports_images = True
    supports_audio_in = False

    def __init__(self, model="gpt-6-luna", *, api_key=None, base_url="https://api.openai.com/v1"):
        self.model = model
        self.name = f"openai:{model}"
        self.api_key = api_key
        self.base_url = base_url.rstrip("/")

    async def stream(self, messages: list[Message], *, images=(), tools=(), max_tokens=800):
        self.timing = StreamTiming()
        body = {
            "model": self.model,
            "input": inputs(messages, images),
            "stream": True,
            "store": False,
            "max_output_tokens": max_tokens,
        }
        if tools:
            body["tools"] = [{"type": "function", **asdict(t)} for t in tools]
        key = self.api_key or os.environ.get("OPENAI_API_KEY")
        if not key:
            raise ProviderError("no OpenAI API key (set OPENAI_API_KEY)")
        async for event in sse_json(
            f"{self.base_url}/responses",
            headers={"Authorization": f"Bearer {key}"},
            payload=body,
            timing=self.timing,
            base_url=self.base_url,
        ):
            kind = event.get("type")
            if not isinstance(kind, str):
                raise ProviderError("OpenAI Responses: missing event type")
            if kind == "response.output_text.delta":
                if not isinstance(event.get("delta"), str):
                    raise ProviderError("OpenAI Responses: invalid text delta")
                self.timing.mark_token()
                yield event["delta"]
            elif kind == "response.completed":
                response = event.get("response")
                if not isinstance(response, dict):
                    raise ProviderError("OpenAI Responses: invalid response")
                usage = response.get("usage") or {}
                if not isinstance(usage, dict):
                    raise ProviderError("OpenAI Responses: invalid usage")
                self.timing.input_tokens = usage.get("input_tokens")
                self.timing.output_tokens = usage.get("output_tokens")
                self.timing.mark_done()
                return
            elif kind in ("error", "response.failed", "response.incomplete", "response.refusal.done"):
                raise ProviderError(f"OpenAI Responses: {kind}")
        if not self.timing.sse_done:
            raise ProviderError("Responses stream ended prematurely")
        self.timing.mark_done()


def create(model, config):
    return OpenAIResponses(
        model,
        api_key=config.api_key("openai"),
        base_url=config.base_url("openai") or "https://api.openai.com/v1",
    )

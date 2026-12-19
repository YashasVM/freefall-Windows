"""A malformed decision answer must be a ValueError, not KeyError/TypeError.

The deciders treat model output as untrusted input: every other bad value
(wrong type, out-of-range number, unknown choice) is already reported as
ValueError, which callers such as the control channel forward verbatim.
Missing or malformed fields escaped as KeyError/TypeError/AttributeError
instead, so the real reason was replaced by a generic failure message.
"""

import asyncio

import pytest

from powerdive.decide.base import Question
from powerdive.decide.structured import StructuredDecider, answers

Q = Question("done", "predicate", "Is it done?")


class Reply:
    name = "fixture"

    def __init__(self, raw):
        self.raw = raw

    async def stream(self, messages, *, images=(), max_tokens=0):
        yield self.raw


def decide(reply):
    return asyncio.run(StructuredDecider(Reply(reply)).decide([Q]))


@pytest.mark.parametrize(
    "reply",
    [
        '{"answers": [{"name": "done"}]}',  # no probability
        '{"answers": [{"name": "done", "type": "predicate"}]}',  # no probability
        '{"answers": [{"name": "done", "type": "predicate", "probabilities": "x"}]}',
        '{"answers": [{"name": "done", "type": "predicate", "probabilities": [{"value": "a"}]}]}',
        '{"answers": [42]}',  # a row that is not an object
        '{"answers": {"done": {"type": "predicate", "probability": 0.5}}}',  # not a list
        '{"no_answers": []}',  # no answers key
    ],
)
def test_malformed_decider_reply_is_a_value_error(reply):
    with pytest.raises(ValueError):
        decide(reply)


@pytest.mark.parametrize(
    "rows",
    [
        [{}],
        [{"name": "done"}],
        [{"name": "done", "type": "predicate"}],
        [{"name": "done", "type": "predicate", "probabilities": "x"}],
        [{"name": "done", "type": "predicate", "probabilities": [{"value": "a"}]}],
        ["not a row"],
    ],
)
def test_answers_rejects_malformed_rows_with_value_error(rows):
    with pytest.raises(ValueError):
        answers([Q], rows, "fixture", 0.0)


def test_answers_keeps_a_valid_answer():
    (answer,) = answers([Q], [{"name": "done", "type": "predicate", "probability": 0.25}], "fixture", 0.0)
    assert answer.probability == 0.25


def test_fences_and_fail_closed_errors():
    from powerdive.decide.base import MalformedDecision
    from powerdive.decide.jev import systemone_answers

    assert decide('``` JSON\n{"answers":[{"name":"done","probability":0.2}]}\n```')[0].probability == 0.2
    with pytest.raises(MalformedDecision):
        decide("not JSON")
    with pytest.raises(MalformedDecision):
        systemone_answers([Q], {"answers": {"done": {"type": "noul"}}}, "test", 0)


@pytest.mark.parametrize("body", [b"not json", b"{}", b'{"answers":null}'])
def test_remote_deciders_fail_closed(monkeypatch, body):
    import httpx

    from powerdive.decide import openai_decisions
    from powerdive.decide.base import MalformedDecision
    from powerdive.decide.jev import JevDecider
    from powerdive.providers import _http

    async def run():
        transport = httpx.MockTransport(lambda _: httpx.Response(200, content=body))
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(_http, "client", lambda _: client)
            monkeypatch.setattr(openai_decisions, "client", lambda _: client)
            for cls in (JevDecider, openai_decisions.OpenAIDecisions):
                with pytest.raises(MalformedDecision):
                    await cls(api_key="fixture").decide([Q])

    asyncio.run(run())

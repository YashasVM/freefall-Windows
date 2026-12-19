from powerdive.config import Config
from powerdive.providers.fake import FakeProvider
from powerdive.server import session


def test_visual_provider_scope(monkeypatch):
    from brain_host import as_brain_host

    as_brain_host(monkeypatch, "windows")
    specs = []

    def create(spec, cfg):
        specs.append(spec)
        return FakeProvider()

    monkeypatch.setattr(session, "get_provider", create)
    cfg = Config(decider="local")
    client = session.Session(cfg, ws=object())
    client.platform, client.mode = "windows", "drive"
    assert client.brain(planning=True).visual_provider is None
    cfg.windows_visual_verify = True
    assert client.brain(planning=True, model=session.NoModel()).visual_provider is None
    assert client.brain(planning=False).visual_provider is None
    assert client.brain(planning=True, provider="fake:demo").visual_provider is None
    as_brain_host(monkeypatch, "macos")
    client.platform = "macos"
    assert client.brain(planning=True).visual_provider is None
    as_brain_host(monkeypatch, "windows")
    client.platform = "windows"
    specs.clear()
    brain = client.brain(planning=True, provider="chatgpt:selected")
    assert specs == ["chatgpt:selected"]
    assert brain.visual_provider() is not brain.provider
    assert specs == ["chatgpt:selected"] * 2
    assert brain.decider.name == "local"

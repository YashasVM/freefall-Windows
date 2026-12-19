from powerdive.audio.vad import EnergyVAD


def test_empty_frame_does_not_reset_speech_onset_or_repeat_partial():
    vad = EnergyVAD(rate=1000, start_ms=20)
    pcm = b"\x00\x20" * 10

    assert vad.feed(pcm) == []
    assert vad.feed(b"") == []
    (start,) = vad.feed(pcm)
    assert (start.kind, start.t) == ("start", 0.02)
    assert vad.feed(b"") == []
    (end,) = vad.flush()
    assert end.pcm == pcm * 2


def test_odd_chunks_and_sample_based_preroll():
    vad = EnergyVAD(rate=1000, start_ms=20)
    for _ in range(100):
        vad.feed(bytes(10))
    voice = b"\x00\x20" * 40
    vad.feed(voice[:1])
    vad.feed(voice[1:40])
    assert vad.feed(voice[40:])[0].pcm == b""
    assert vad.snapshot() == bytes(560) + voice
    assert vad.flush()[0].pcm == bytes(560) + voice

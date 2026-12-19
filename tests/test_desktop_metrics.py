from powerdive.clock import SessionClock
from powerdive.telemetry import Telemetry, read_run


def test_no_task_content_in_desktop_performance_log(tmp_path):
    log = Telemetry(tmp_path, SessionClock(), metrics_only=True)
    log.event("turn_done", text="private", context="hidden", extra={"value": "secret"}, turn=2, thread_ms=1.2)
    log.close()
    record, = read_run(log.path)
    assert set(record) == {"type", "t", "turn", "thread_ms"}
    assert record["thread_ms"] == 1.2

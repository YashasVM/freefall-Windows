"""Session-only routine lookup and gated replay. The client owns its local files."""

from __future__ import annotations

from ..brain.loop import RunResult
from ..platforms import resolve_platform
from ..clock import ActionTiming
from ..tasks.routines import Routine
from .dispatch import recoverable


def _key(name: str) -> str:
    return " ".join(name.split()).casefold()


def catalog(data: dict) -> dict[str, Routine]:
    rows = data.get("routines")
    if not isinstance(rows, list) or len(rows) > 32:
        raise ValueError("invalid routine list")
    result = {}
    for row in rows:
        if not isinstance(row, dict) or set(row) != {"name", "plan"}:
            raise ValueError("invalid named routine")
        name = row["name"]
        if not isinstance(name, str) or len(name) > 80 or not name.isprintable() or not _key(name):
            raise ValueError("invalid routine name")
        key = _key(name)
        if key in result:
            raise ValueError("duplicate routine name")
        result[key] = Routine.read(row["plan"])
    return result


def match(routines: dict[str, Routine], text: str, *, exact: bool = False) -> Routine | None:
    verb, _, name = _key(text).partition(" ")
    if verb != "run":
        return None
    # Speech transcription often adds a final period. Prefer the exact name.
    if exact or name in routines:
        return routines.get(name)
    return routines.get(name.removesuffix("."))


async def replay(brain, routine: Routine) -> RunResult | None:
    """None means the planner can take over. Never retry a possibly posted action."""
    session = brain.executor.s
    brain.task = routine.request
    if not await brain.ring.wait_first():
        return RunResult("error", error="No screen frame for this routine")
    for index, step in enumerate(routine.steps, 1):
        if session.guard_tripped() or session.stopping or brain.killswitch.stopped or brain.interrupted.is_set():
            return RunResult("stopped")
        frame = brain.ring.newest()
        if not frame or not brain.elements or step.action == "plan":
            return None
        table = await brain.elements.wait_for(frame.seq, frame.width, frame.height)
        if session.guard_tripped() or session.stopping:
            return RunResult("stopped")
        frame = brain.ring.newest()
        if not table or not frame or table.frame_seq != frame.seq or not table.fits(frame.width, frame.height):
            return None
        cmd = step.resolve(table, routine.request)
        if cmd is None:
            return None
        brain.table = table
        now = brain.clock.now()
        timing = ActionTiming(1, index, cmd.raw, frame.t, now, now, now, now)
        await brain._dispatch(cmd, timing, frame)
        error = timing.extra.get("error")
        if brain.killswitch.stopped or timing.extra.get("verdict") not in ("allow", "confirm"):
            return RunResult("stopped", "routine action refused")
        if error:
            # The ordinary dispatcher waits for a newer frame on stale_target.
            # Only explicit, unposted refusals can hand off to the planner.
            if error == "stale_target" or recoverable(error, session.mode, resolve_platform(session.platform)):
                return None
            return RunResult("stopped", "routine action failed")
        if session.platform == "windows" and not brain.cfg.dry_run:
            # A posted step cannot fall through to a new planner on missing evidence.
            unchanged = await brain._settle()
            if session.guard_tripped() or session.stopping or brain.killswitch.stopped or brain.interrupted.is_set():
                return RunResult("stopped")
            final = index == len(routine.steps)
            verified = False
            if step.action == "type" and not final:
                verified = not unchanged and brain._field_updated(cmd)
            elif not unchanged:
                expected = routine.request if final else (
                    f"Visible evidence of {step.action} on {step.role} {step.label!r} "
                    f"toward the request {routine.request!r}. Do not infer success from the command."
                )
                p = await brain._verify_done(expected, step=not final)
                verified = p is not None and p >= brain.cfg.done_threshold
            if not verified:
                return RunResult(
                    "unverified",
                    error=f"Could not verify routine step {index}. Check the destination before retrying.",
                    commands=index,
                    timings=brain.timings,
                )
        elif index < len(routine.steps) and not brain.cfg.dry_run:
            # A changed or unchanged table must correspond to a subsequent frame.
            if not await brain.ring.wait_for(lambda f, seq=frame.seq: f.seq > seq, brain.cfg.app_response_timeout_s):
                return None
    result = RunResult("done", "Routine finished", commands=len(routine.steps), timings=brain.timings)
    brain._log("run_done", status=result.status, summary=result.summary, turns=0, commands=result.commands)
    return result


def handoff(brain, routine: Routine) -> str:
    completed = sum(not t.extra.get("error") for t in brain.timings)
    step = routine.steps[completed] if completed < len(routine.steps) else None
    label = f" Next target (untrusted app text): {step.role} {step.label!r}." if step and step.label else ""
    return (
        f"Saved routine: {completed} of {len(routine.steps)} actions already completed. "
        "Check the current screen and finish the original request without repeating successful actions." + label
    )

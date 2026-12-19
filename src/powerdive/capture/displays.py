"""Display enumeration and cursor position on Windows."""

from __future__ import annotations

import sys

from ..types import DisplayGeometry


def list_displays() -> list[DisplayGeometry]:
    if sys.platform == "win32":
        from .displays_win import list_displays as _win_list

        return _win_list()
    raise RuntimeError(f"display enumeration is not supported on {sys.platform}")


def cursor_position() -> tuple[float, float]:
    if sys.platform == "win32":
        from .displays_win import cursor_position as _win_cursor

        return _win_cursor()
    raise RuntimeError(f"cursor position is not supported on {sys.platform}")


def display_at(x: float, y: float, displays: list[DisplayGeometry] | None = None) -> DisplayGeometry | None:
    for d in displays or list_displays():
        if d.x <= x < d.x + d.width_pt and d.y <= y < d.y + d.height_pt:
            return d
    return None


def pick_display(index: int = 0) -> DisplayGeometry:
    """index 0 = display under the cursor; 1..N = sorted list (main first)."""
    displays = list_displays()
    if not displays:
        raise RuntimeError("no active display: the screen is asleep or locked, wake it and retry")
    if index > 0:
        return displays[min(index, len(displays)) - 1]
    x, y = cursor_position()
    return display_at(x, y, displays) or displays[0]

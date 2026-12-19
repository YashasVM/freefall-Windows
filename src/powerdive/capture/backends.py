"""Screen grab backend. Returns a PIL image already at the target size.

- mss: portable screen capture. Scales on CPU.
"""

from __future__ import annotations

from PIL import Image

from ..types import DisplayGeometry
from .gate import downscale


class CaptureError(RuntimeError):
    pass


class MSSBackend:
    name = "mss"

    def __init__(self) -> None:
        import mss

        # mss objects are thread-affine on Windows (capture runs on the
        # Capturer thread), so create one per grab instead of sharing it.
        self._mss = mss.MSS

    def grab(self, display: DisplayGeometry, max_edge: int) -> Image.Image:
        region = {
            "left": int(display.x),
            "top": int(display.y),
            "width": int(display.width_pt),
            "height": int(display.height_pt),
        }
        with self._mss() as sct:
            shot = sct.grab(region)
        img = Image.frombytes("RGB", shot.size, shot.bgra, "raw", "BGRX")
        return downscale(img, max_edge)


def make_backend(prefer: str = "auto", exclude_bundle_ids: list[str] | None = None):
    if exclude_bundle_ids:
        raise CaptureError("--exclude-app is not supported on Windows. Windows captures the entire selected display.")
    if prefer in ("sck", "screencapturekit"):
        raise CaptureError("sck is macOS-only; use --capture-backend mss on Windows")
    if prefer in ("auto", "mss"):
        try:
            return MSSBackend()
        except Exception as exc:
            raise CaptureError(f"mss: {exc}") from exc
    raise CaptureError(f"unknown capture backend {prefer}")

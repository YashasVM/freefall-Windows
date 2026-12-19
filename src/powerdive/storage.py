"""Per-user files. Keep older Windows installations in their existing folder."""

from __future__ import annotations

import os
from pathlib import Path


def default_data_dir() -> Path:
    legacy = Path.home() / ".powerdive"
    if os.name == "nt" and not legacy.exists():
        root = Path(os.environ.get("LOCALAPPDATA", ""))
        if root.is_absolute():
            return root / "Powerdive" / "brain"
    return legacy


def _windows_api():
    try:
        from . import _windows_security
    except (ImportError, OSError) as exc:
        raise PermissionError("Cannot check Windows file permissions. Repair the pywin32 installation.") from exc
    return _windows_security


def private_directory(path: Path, *, dedicated: bool = False) -> None:
    """Never change an arbitrary user-specified directory's permissions."""
    if os.name == "nt":
        _windows_api().ensure_directory(path, dedicated=dedicated)
    else:
        path.mkdir(mode=0o700, parents=True, exist_ok=True)


def check_private_file(path: Path) -> None:
    """Reject a pre-existing file with a different ACL or a redirected path."""
    if os.name == "nt":
        _windows_api().require_private_file(path)

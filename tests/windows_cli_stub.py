"""Build native test entry points from the interpreter's own pip launcher.

Like normal console scripts on Windows these invoke the chosen Python
interpreter directly. No shell, compiler, runtime install or network.
"""

import ensurepip
import io
import sys
import sysconfig
import zipfile
from pathlib import Path


def make_launcher(script: Path) -> Path:
    tag = {"win-amd64": "64", "win-arm64": "64-arm", "win32": "32"}[sysconfig.get_platform()]
    pip = next((Path(ensurepip.__file__).parent / "_bundled").glob("pip-*.whl"))
    with zipfile.ZipFile(pip) as wheel:
        launcher = wheel.read(f"pip/_vendor/distlib/t{tag}.exe")
    archive = io.BytesIO()
    with zipfile.ZipFile(archive, "w") as package:
        package.write(script, "__main__.py")
    exe = script.with_suffix(".exe")
    exe.write_bytes(launcher + f'#!"{sys.executable}"\n'.encode() + archive.getvalue())
    return exe

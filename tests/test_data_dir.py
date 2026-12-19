"""The control endpoint and task store must be private on each platform."""

import os

import pytest
from private_files import assert_private, grant_everyone

from powerdive.config import Config
from powerdive.server import socket_path
from powerdive.storage import default_data_dir
from powerdive.tasks import TaskStore


@pytest.fixture
def home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("USERPROFILE", str(tmp_path))
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "Local"))
    return tmp_path


def test_task_store_creates_a_private_data_dir(home):
    path = default_data_dir() / "tasks.sqlite"
    TaskStore(path).close()
    assert_private(path.parent)
    if os.name == "nt":
        assert_private(path)


def test_cli_then_brain_works_on_a_fresh_home(home):
    folder = home / "Local/Powerdive/brain" if os.name == "nt" else home / ".powerdive"
    assert Config().data_dir == str(folder)
    TaskStore(folder / "tasks.sqlite").close()
    suffix = "json" if os.name == "nt" else "sock"
    assert socket_path(8765) == folder / f"control-8765.{suffix}"


def test_brain_tightens_a_dir_others_could_only_read(home):
    folder = home / ".powerdive"
    folder.mkdir()
    if os.name == "nt":
        import ntsecuritycon as rights

        grant_everyone(folder, rights.FILE_GENERIC_READ)
    else:
        folder.chmod(0o755)
    assert socket_path(8765).parent == folder
    assert_private(folder)


@pytest.mark.parametrize("unsafe", [0o775, 0o777, 0o757])
def test_brain_still_refuses_a_dir_others_could_write(home, unsafe):
    folder = home / ".powerdive"
    folder.mkdir()
    if os.name == "nt":
        import ntsecuritycon as rights

        grant_everyone(
            folder, {0o775: rights.FILE_ADD_FILE, 0o777: rights.FILE_DELETE_CHILD, 0o757: rights.WRITE_DAC}[unsafe]
        )
    else:
        folder.chmod(unsafe)
    with pytest.raises(PermissionError):
        socket_path(8765)
    if os.name != "nt":
        assert folder.stat().st_mode & 0o777 == unsafe
    else:
        with pytest.raises(PermissionError):
            TaskStore(folder / "tasks.sqlite")
        assert not (folder / "tasks.sqlite").exists()

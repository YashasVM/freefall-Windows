"""Exercise Windows native ACLs, executable discovery and private state."""

import os
import shutil
import sys
from pathlib import Path

import pytest
from private_files import assert_private, grant_everyone

from powerdive.providers import chatgpt
from powerdive.storage import private_directory
from powerdive.tasks import TaskStore

pytestmark = pytest.mark.skipif(sys.platform != "win32", reason="Windows ACLs and native executable validation")


def native(folder):
    folder.mkdir(parents=True, exist_ok=True)
    return Path(shutil.copyfile(sys.executable, folder / "codex.exe"))


def test_npm_payload_wins_over_shell_wrappers_and_path(tmp_path):
    npm = tmp_path / "AppData/Roaming/npm"
    payload = native(
        npm / "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin"
    )
    other = native(tmp_path / "other")
    env = {"PATH": os.pathsep.join([str(npm), str(other.parent)]), "PATHEXT": ".CMD;.PS1;.EXE"}
    assert chatgpt.find_codex(env=env, home=tmp_path) == str(payload)
    for suffix in ("cmd", "ps1", "bat", "exe"):
        script = npm / f"codex.{suffix}"
        script.write_text("echo invalid")
        assert chatgpt.find_codex(env={**env, "POWERDIVE_CODEX_BIN": str(script)}, home=tmp_path) is None
    assert chatgpt.trusted_executable(f"{payload}:alternative.exe") is None
    assert chatgpt.trusted_executable(r"\\server\share\codex.exe") is None
    assert chatgpt.trusted_executable(r"\\?\C:\bin\codex.exe") is None


def test_case_insensitive_current_directory_is_never_searched(tmp_path, monkeypatch):
    exe = native(tmp_path / "Current")
    monkeypatch.chdir(exe.parent)
    assert chatgpt.find_codex(env={"PATH": str(exe.parent).swapcase()}, home=tmp_path) is None


def test_acl_read_error_and_untrusted_owner_refuse_a_valid_binary(tmp_path, monkeypatch):
    import win32security as security

    exe = native(tmp_path / "bin")
    assert chatgpt.trusted_executable(exe) == str(exe)
    get_info = security.GetNamedSecurityInfo

    def foreign_owner(path, *args):
        sd = get_info(path, *args)
        if Path(path) == exe:
            sd.SetSecurityDescriptorOwner(security.CreateWellKnownSid(security.WinWorldSid), False)
        return sd

    monkeypatch.setattr(security, "GetNamedSecurityInfo", foreign_owner)
    assert chatgpt.trusted_executable(exe) is None

    def missing_acl(path, *args):
        sd = get_info(path, *args)
        if Path(path) == exe:
            sd.SetSecurityDescriptorDacl(True, None, False)
        return sd

    monkeypatch.setattr(security, "GetNamedSecurityInfo", missing_acl)
    assert chatgpt.trusted_executable(exe) is None

    def unavailable(*args):
        raise PermissionError("DACL unavailable")

    monkeypatch.setattr(security, "GetNamedSecurityInfo", unavailable)
    assert chatgpt.trusted_executable(exe) is None
    with pytest.raises(PermissionError):
        private_directory(tmp_path / "data")


def test_junctions_are_refused_even_with_a_trusted_target(tmp_path):
    import _winapi

    exe = native(tmp_path / "real")
    redirected = tmp_path / "junction"
    _winapi.CreateJunction(str(exe.parent), str(redirected))
    assert chatgpt.trusted_executable(redirected / exe.name) is None
    with pytest.raises(PermissionError):
        private_directory(redirected / "data")
    assert not (exe.parent / "data").exists()


def test_untrusted_data_file_and_future_child_grants_fail_closed(tmp_path):
    import ntsecuritycon as rights
    import win32security as security

    folder = tmp_path / "data"
    private_directory(folder)
    path = folder / "tasks.sqlite"
    TaskStore(path).close()
    assert_private(path)
    grant_everyone(path, rights.FILE_GENERIC_READ)
    with pytest.raises(PermissionError):
        TaskStore(path)
    grant_everyone(folder, rights.FILE_WRITE_DATA, security.OBJECT_INHERIT_ACE | security.INHERIT_ONLY_ACE)
    with pytest.raises(PermissionError):
        private_directory(folder, dedicated=True)


def test_do_not_rewrite_permissions_on_user_supplied_folders(tmp_path):
    import ntsecuritycon as rights

    folder = tmp_path / "shared"
    folder.mkdir()
    grant_everyone(folder, rights.FILE_GENERIC_READ)
    for _ in range(2):
        with pytest.raises(PermissionError):
            private_directory(folder)

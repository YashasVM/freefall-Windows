"""Windows ownership and DACL checks for external CLIs and private storage.

Only local fixed drives with verifiable ACLs are supported. Check from the
root down so an untrusted parent cannot replace a checked child. Never grant
trust based on account names, POSIX mode bits or mere access by this user.
"""

from __future__ import annotations

import stat
from functools import lru_cache
from pathlib import Path

import ntsecuritycon as rights
import pywintypes
import win32api
import win32file
import win32security as security

# Windows Modules Installer owns system directories, including the drive root.
_TRUSTED_INSTALLER = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
_REPLACE = (
    rights.GENERIC_WRITE
    | rights.GENERIC_ALL
    | rights.WRITE_DAC
    | rights.WRITE_OWNER
    | rights.DELETE
    | rights.FILE_DELETE_CHILD
    | rights.FILE_WRITE_ATTRIBUTES
    | rights.FILE_WRITE_EA
)
# Creating an unrelated entry in an ancestor (e.g. C:\) cannot replace an
# existing child. In the actual bin/data directory, new files matter too.
_WRITE = _REPLACE | rights.FILE_WRITE_DATA | rights.FILE_APPEND_DATA


@lru_cache(maxsize=1)
def _principals():
    token = security.OpenProcessToken(win32api.GetCurrentProcess(), rights.TOKEN_QUERY)
    try:
        user = security.GetTokenInformation(token, security.TokenUser)[0]
    finally:
        token.Close()
    return (
        user,
        security.CreateWellKnownSid(security.WinLocalSystemSid),
        security.CreateWellKnownSid(security.WinBuiltinAdministratorsSid),
        security.ConvertStringSidToSid(_TRUSTED_INSTALLER),
    )


class _SharedRead(PermissionError):
    """No foreign writers, but a private data directory has readers."""


def _verify(path: Path, *, ancestor: bool = False, private: bool = False) -> None:
    """Fail closed on an unknown owner, a null DACL or an unhandled ACE.

    A deny ACE can only restrict access. Do not rely on its ordering to
    discount an untrusted allow. Check inheritable grants on data directories
    even if they apply only to future files.
    """
    if path.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise PermissionError(f"Reparse point in protected path: {path}")
    descriptor = security.GetNamedSecurityInfo(
        str(path), security.SE_FILE_OBJECT, security.OWNER_SECURITY_INFORMATION | security.DACL_SECURITY_INFORMATION
    )
    acl = descriptor.GetSecurityDescriptorDacl()
    trusted = _principals()
    if acl is None or descriptor.GetSecurityDescriptorOwner() not in trusted:
        raise PermissionError(f"Untrusted owner or missing DACL: {path}")
    shared = False
    for index in range(acl.GetAceCount()):
        ace = acl.GetAce(index)
        kind, flags = ace[0]
        if kind == security.ACCESS_DENIED_ACE_TYPE:
            continue
        if kind != security.ACCESS_ALLOWED_ACE_TYPE:
            raise PermissionError(f"Unsupported ACL entry: {path}")
        # CPython's Windows mkdir(0700) grants OWNER RIGHTS. This SID
        # represents the object's owner, whom we already checked above.
        if ace[2] in trusted or security.ConvertSidToStringSid(ace[2]) == "S-1-3-4":
            continue
        if flags & security.INHERIT_ONLY_ACE and (ancestor or security.ConvertSidToStringSid(ace[2]) == "S-1-3-0"):
            # CREATOR OWNER applies only to newly created children. An
            # unrelated user cannot create a child in a trusted bin folder.
            continue
        if ace[1] & (_REPLACE if ancestor else _WRITE):
            raise PermissionError(f"Others can modify or replace {path}")
        if private and ace[1]:
            shared = True
    if shared:
        raise _SharedRead(f"Others have access to {path}")


def _local(path: Path) -> Path:
    if not path.is_absolute() or len(path.drive) != 2 or not path.drive[0].isalpha():
        raise PermissionError("Expected an absolute local drive path")
    if any(":" in part or part.endswith((" ", ".")) for part in path.parts[1:]):
        raise PermissionError("Ambiguous Windows path or alternate data stream")
    if win32file.GetDriveType(path.anchor) != win32file.DRIVE_FIXED:
        raise PermissionError("Expected a local fixed drive")
    return path


def trusted_path(path: Path, *, executable: bool = False) -> bool:
    """Trust a CLI directory or executable and its complete parent chain."""
    try:
        path = _local(path)
        for parent in reversed(path.parents):
            _verify(parent, ancestor=parent != path.parent or not executable)
        _verify(path)
        # GetBinaryType rejects scripts and renamed non-executables. 6 is
        # SCS_64BIT_BINARY, which pywin32 does not expose as a constant.
        return not executable or win32file.GetBinaryType(str(path)) in (win32file.SCS_32BIT_BINARY, 6)
    except (OSError, pywintypes.error, ValueError):
        return False


def _private_acl():
    acl = security.ACL()
    flags = security.OBJECT_INHERIT_ACE | security.CONTAINER_INHERIT_ACE
    for sid in _principals()[:3]:
        acl.AddAccessAllowedAceEx(security.ACL_REVISION, flags, rights.FILE_ALL_ACCESS, sid)
    return acl


def _create(path: Path) -> None:
    descriptor = security.SECURITY_DESCRIPTOR()
    descriptor.SetSecurityDescriptorDacl(True, _private_acl(), False)
    descriptor.SetSecurityDescriptorControl(security.SE_DACL_PROTECTED, security.SE_DACL_PROTECTED)
    attributes = security.SECURITY_ATTRIBUTES()
    attributes.SECURITY_DESCRIPTOR = descriptor
    try:
        win32file.CreateDirectory(str(path), attributes)
    except pywintypes.error as exc:
        if exc.winerror != 183:  # ERROR_ALREADY_EXISTS: another process won the race
            raise


def ensure_directory(path: Path, *, dedicated: bool = False) -> None:
    """Create with a protected, inheritable DACL, or verify an existing directory.

    Only Powerdive's own default folder may have a read-only grant removed.
    Refuse broad write access even there, since files could have been planted.
    """
    try:
        path = _local(path.absolute())
        for parent in reversed(path.parents):
            try:
                _verify(parent, ancestor=True)
            except FileNotFoundError:
                _create(parent)
                _verify(parent, ancestor=True)
        try:
            _verify(path)
        except FileNotFoundError:
            _create(path)
            _verify(path)
        if not path.is_dir():
            raise NotADirectoryError(str(path))
        try:
            _verify(path, private=True)
        except _SharedRead:
            if not dedicated:
                raise
            security.SetNamedSecurityInfo(
                str(path),
                security.SE_FILE_OBJECT,
                security.DACL_SECURITY_INFORMATION | security.PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                _private_acl(),
                None,
            )
            _verify(path, private=True)
    except pywintypes.error as exc:
        raise PermissionError(f"Cannot verify private Windows folder {path} (WinError {exc.winerror})") from exc


def require_private_file(path: Path) -> None:
    try:
        path = _local(path.absolute())
        for parent in reversed(path.parents):
            _verify(parent, ancestor=parent != path.parent)
        _verify(path, private=True)
    except FileNotFoundError:
        return
    except pywintypes.error as exc:
        raise PermissionError(f"Cannot verify private Windows file {path} (WinError {exc.winerror})") from exc


def process_elevated(pid: int) -> bool:
    """Read TokenElevation with minimum process and token access."""
    process = win32api.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    try:
        token = security.OpenProcessToken(process, rights.TOKEN_QUERY)
        try:
            return bool(security.GetTokenInformation(token, security.TokenElevation))
        finally:
            token.Close()
    finally:
        process.Close()

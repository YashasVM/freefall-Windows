"""Assert real POSIX modes or Windows ACLs without reusing the production check."""

import os


def assert_private(path):
    if os.name != "nt":
        assert path.stat().st_mode & 0o777 == (0o700 if path.is_dir() else 0o600)
        return
    import ntsecuritycon as rights
    import win32api
    import win32security as sec

    token = sec.OpenProcessToken(win32api.GetCurrentProcess(), rights.TOKEN_QUERY)
    try:
        me = sec.GetTokenInformation(token, sec.TokenUser)[0]
    finally:
        token.Close()
    sd = sec.GetNamedSecurityInfo(
        str(path), sec.SE_FILE_OBJECT, sec.DACL_SECURITY_INFORMATION | sec.OWNER_SECURITY_INFORMATION
    )
    trusted = [
        me,
        sec.CreateWellKnownSid(sec.WinLocalSystemSid),
        sec.CreateWellKnownSid(sec.WinBuiltinAdministratorsSid),
    ]
    assert sd.GetSecurityDescriptorOwner() in trusted
    acl = sd.GetSecurityDescriptorDacl()
    assert acl is not None and acl.GetAceCount() > 0
    for i in range(acl.GetAceCount()):
        (kind, _), _, sid = acl.GetAce(i)
        assert kind == sec.ACCESS_ALLOWED_ACE_TYPE and (sid in trusted or sec.ConvertSidToStringSid(sid) == "S-1-3-4")


def grant_everyone(path, mask, flags=0):
    import win32security as sec

    info = sec.DACL_SECURITY_INFORMATION
    acl = sec.GetNamedSecurityInfo(str(path), sec.SE_FILE_OBJECT, info).GetSecurityDescriptorDacl()
    acl.AddAccessAllowedAceEx(sec.ACL_REVISION, flags, mask, sec.CreateWellKnownSid(sec.WinWorldSid))
    sec.SetNamedSecurityInfo(str(path), sec.SE_FILE_OBJECT, info, None, None, acl, None)

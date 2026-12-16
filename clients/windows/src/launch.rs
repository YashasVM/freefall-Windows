//! The shell may offer this local picker before capture starts. The worker
//! cannot use it. Only constant programs and validated Windows known folders
//! are supported. No PATH lookup, search, shell verb or command interpreter.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Notepad,
    Calculator,
    Explorer,
    Downloads,
    Documents,
    Pictures,
    Desktop,
}

fn choice(name: &str) -> Result<Choice, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "notepad" => Choice::Notepad,
        "calculator" => Choice::Calculator,
        "file explorer" => Choice::Explorer,
        "downloads" => Choice::Downloads,
        "documents" => Choice::Documents,
        "pictures" => Choice::Pictures,
        "desktop" => Choice::Desktop,
        _ => return Err("Choose an app or folder from the list.".into()),
    })
}

pub(crate) fn open(name: &str) -> Result<(), String> {
    let selected = choice(name)?;
    #[cfg(windows)]
    {
        native::open(selected)
    }
    #[cfg(not(windows))]
    {
        let _ = selected;
        Err("Opening apps requires Windows.".into())
    }
}

#[cfg(windows)]
mod native {
    use super::Choice;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};
    use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, KF_FLAG_DONT_VERIFY,
        SHGetKnownFolderPath,
    };
    use windows::core::{GUID, PCWSTR};

    const UNAVAILABLE: &str = "This Windows app or local folder is unavailable.";

    fn system_dir(explorer: bool) -> Result<PathBuf, String> {
        let mut path = [0u16; 32768];
        // SAFETY: buffer length is passed by the projection. These paths
        // come from Windows itself, never from environment variables.
        let length = unsafe {
            if explorer {
                GetSystemWindowsDirectoryW(Some(&mut path))
            } else {
                GetSystemDirectoryW(Some(&mut path))
            }
        } as usize;
        if length == 0 || length >= path.len() {
            return Err(UNAVAILABLE.into());
        }
        let path = PathBuf::from(OsString::from_wide(&path[..length]));
        if !path.is_absolute() {
            return Err(UNAVAILABLE.into());
        }
        Ok(path)
    }

    fn local_folder(value: &str) -> Result<PathBuf, String> {
        let bytes = value.as_bytes();
        if bytes.len() < 4
            || !bytes[0].is_ascii_alphabetic()
            || &bytes[1..3] != b":\\"
            || value[3..].contains(['/', ':', '"', ',', '*', '?', '<', '>', '|'])
            || value.chars().any(char::is_control)
            || value[3..].split('\\').any(|s| s.is_empty() || s.ends_with([' ', '.']))
        {
            return Err(UNAVAILABLE.into());
        }
        let root = [u16::from(bytes[0]), 58, 92, 0];
        // SAFETY: a NUL-terminated, drive-root-only path. Do not probe
        // redirected network shares or follow folder junctions.
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
            return Err(UNAVAILABLE.into());
        }
        let mut folder = PathBuf::from(&value[..3]);
        for part in value[3..].split('\\') {
            folder.push(part);
            let meta = folder.symlink_metadata().map_err(|_| UNAVAILABLE)?;
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(UNAVAILABLE.into());
            }
        }
        Ok(folder)
    }

    fn known_folder(id: &GUID) -> Result<PathBuf, String> {
        // SAFETY: shell allocates a terminated string. Copy it before
        // releasing the COM allocation on both conversion paths.
        let value = unsafe {
            let path = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).map_err(|_| UNAVAILABLE)?;
            let value = path.to_string();
            CoTaskMemFree(Some(path.0.cast()));
            value.map_err(|_| UNAVAILABLE)?
        };
        local_folder(&value)
    }

    fn executable(dir: &Path, name: &'static str) -> Result<PathBuf, String> {
        let path = dir.join(name);
        let meta = path.symlink_metadata().map_err(|_| UNAVAILABLE)?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(UNAVAILABLE.into());
        }
        Ok(path)
    }

    pub(super) fn open(selected: Choice) -> Result<(), String> {
        let (exe, id) = match selected {
            Choice::Notepad => ("notepad.exe", None),
            Choice::Calculator => ("calc.exe", None),
            Choice::Explorer => ("explorer.exe", None),
            Choice::Downloads => ("explorer.exe", Some(FOLDERID_Downloads)),
            Choice::Documents => ("explorer.exe", Some(FOLDERID_Documents)),
            Choice::Pictures => ("explorer.exe", Some(FOLDERID_Pictures)),
            Choice::Desktop => ("explorer.exe", Some(FOLDERID_Desktop)),
        };
        let dir = system_dir(exe == "explorer.exe")?;
        let mut child = Command::new(executable(&dir, exe)?);
        child
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(id) = id {
            child.arg(known_folder(&id)?);
        }
        child.spawn().map(|_| ()).map_err(|_| UNAVAILABLE.into())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn rejects_remote_device_and_ambiguous_folder_forms_before_io() {
            for path in [
                r"\\server\share",
                r"\\?\C:\Users",
                r"C:\one\..\two",
                r"Z:\",
                r"shell:Downloads",
                r"C:\folder,/select",
                r"C:\file:stream",
                r"C:\one\\two",
                r"C:\one.\two",
            ] {
                assert!(local_folder(path).is_err(), "{path}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_picker_choices_resolve() {
        for name in [
            "Notepad",
            "Calculator",
            "File Explorer",
            "Downloads",
            "Documents",
            "Pictures",
            "Desktop",
        ] {
            assert!(choice(name).is_ok());
        }
        assert_eq!(choice("NOTEPAD").unwrap(), Choice::Notepad);
        for name in [
            "",
            "notepad.exe",
            "notepad x",
            r"C:\Windows\notepad.exe",
            "https://invalid",
            r"\\server\share",
            "cmd",
            "downloads ",
            "notepad\0",
            "Downloads && powershell",
        ] {
            assert!(choice(name).is_err(), "{name:?}");
        }
    }
}

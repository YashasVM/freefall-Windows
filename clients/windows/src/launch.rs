//! The shell may offer this local picker before capture starts. The worker
//! cannot use it. Only constant programs and validated Windows known folders
//! are supported. No PATH lookup, search, shell verb or command interpreter.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    T3,
    Zen,
    Obs,
    Edge,
    Chrome,
    Code,
    Notepad,
    Calculator,
    Explorer,
    RecycleBin,
    Computer,
    Music,
    Videos,
    Downloads,
    Documents,
    Pictures,
    Desktop,
}

fn choice(name: &str) -> Result<Choice, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "t3 code" | "t3 code (nightly)" => Choice::T3,
        "zen browser" => Choice::Zen,
        "obs studio" => Choice::Obs,
        "microsoft edge" => Choice::Edge,
        "google chrome" => Choice::Chrome,
        "visual studio code" => Choice::Code,
        "notepad" => Choice::Notepad,
        "calculator" => Choice::Calculator,
        "file explorer" | "explorer" => Choice::Explorer,
        "recycle bin" => Choice::RecycleBin,
        "this pc" | "my computer" => Choice::Computer,
        "music" => Choice::Music,
        "videos" => Choice::Videos,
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
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_Music,
        FOLDERID_Pictures, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Videos, KF_FLAG_DONT_VERIFY,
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

    fn installed(selected: Choice) -> Result<PathBuf, String> {
        let (relative, exe, roots): (_, _, &[GUID]) = match selected {
            Choice::Obs => (r"obs-studio\bin\64bit", "obs64.exe", &[FOLDERID_ProgramFiles]),
            Choice::Edge => (
                r"Microsoft\Edge\Application",
                "msedge.exe",
                &[FOLDERID_ProgramFilesX86, FOLDERID_ProgramFiles],
            ),
            Choice::Chrome => (
                r"Google\Chrome\Application",
                "chrome.exe",
                &[FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_LocalAppData],
            ),
            Choice::Code => (
                r"Microsoft VS Code",
                "Code.exe",
                &[FOLDERID_LocalAppData, FOLDERID_ProgramFiles],
            ),
            _ => return Err(UNAVAILABLE.into()),
        };
        roots
            .iter()
            .find_map(|id| {
                let mut base = known_folder(id).ok()?;
                if selected == Choice::Code && *id == FOLDERID_LocalAppData {
                    base.push("Programs");
                }
                let dir = local_folder(base.join(relative).to_str()?).ok()?;
                executable(&dir, exe).ok()
            })
            .ok_or_else(|| UNAVAILABLE.into())
    }

    pub(super) fn open(selected: Choice) -> Result<(), String> {
        let (exe, id) = match selected {
            Choice::Obs | Choice::Edge | Choice::Chrome | Choice::Code => {
                let path = installed(selected)?;
                let dir = path.parent().ok_or(UNAVAILABLE)?.to_owned();
                return spawn(path, dir, None);
            }
            Choice::T3 => {
                let folder = known_folder(&FOLDERID_LocalAppData)?.join("Programs").join("t3code");
                let dir = local_folder(folder.to_str().ok_or(UNAVAILABLE)?)?;
                let path = executable(&dir, "T3 Code.exe")
                    .or_else(|_| executable(&dir, "T3 Code (Nightly).exe"))
                    .map_err(|_| "T3 Code was not found in your local Programs folder.")?;
                return spawn(path, dir, None);
            }
            Choice::Zen => ("zen.exe", None),
            Choice::Notepad => ("notepad.exe", None),
            Choice::Calculator => ("calc.exe", None),
            Choice::Music => ("explorer.exe", Some(FOLDERID_Music)),
            Choice::Videos => ("explorer.exe", Some(FOLDERID_Videos)),
            Choice::RecycleBin | Choice::Computer => {
                let dir = system_dir(true)?;
                let location = if selected == Choice::RecycleBin {
                    "shell:RecycleBinFolder"
                } else {
                    "shell:MyComputerFolder"
                };
                return Command::new(executable(&dir, "explorer.exe")?)
                    .current_dir(dir)
                    .arg(location)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map(|_| ())
                    .map_err(|_| UNAVAILABLE.into());
            }
            Choice::Explorer => ("explorer.exe", None),
            Choice::Downloads => ("explorer.exe", Some(FOLDERID_Downloads)),
            Choice::Documents => ("explorer.exe", Some(FOLDERID_Documents)),
            Choice::Pictures => ("explorer.exe", Some(FOLDERID_Pictures)),
            Choice::Desktop => ("explorer.exe", Some(FOLDERID_Desktop)),
        };
        let dir = if selected == Choice::Zen {
            let folder = known_folder(&FOLDERID_ProgramFiles)?.join("Zen Browser");
            local_folder(folder.to_str().ok_or(UNAVAILABLE)?)
                .map_err(|_| "Zen Browser was not found in Program Files.")?
        } else {
            system_dir(exe == "explorer.exe")?
        };
        spawn(executable(&dir, exe)?, dir, id)
    }

    fn spawn(path: PathBuf, dir: PathBuf, id: Option<GUID>) -> Result<(), String> {
        let mut child = Command::new(path);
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
        #[ignore = "requires a local OBS installation"]
        fn resolves_obs_without_launching() {
            let path = installed(Choice::Obs).unwrap();
            assert_eq!(
                path,
                known_folder(&FOLDERID_ProgramFiles)
                    .unwrap()
                    .join(r"obs-studio\bin\64bit\obs64.exe")
            );
        }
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
            "T3 Code",
            "T3 Code (Nightly)",
            "Zen Browser",
            "OBS Studio",
            "Google Chrome",
            "Microsoft Edge",
            "Visual Studio Code",
            "Notepad",
            "Calculator",
            "File Explorer",
            "Recycle Bin",
            "This PC",
            "Music",
            "Videos",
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
            "Zen Browser --profile",
            "OBS Studio --startrecording",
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

//! Only the provider names enumerated by the host can become Credential Manager targets.
use crate::settings::Provider;
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
use windows_sys::Win32::Security::Credentials::*;
use zeroize::{Zeroize, Zeroizing};

const UNAVAILABLE: &str = "Windows Credential Manager is unavailable. Sign in to Windows and try again.";
pub type Secret = Zeroizing<String>;

fn target(provider: Provider) -> Result<Vec<u16>, String> {
    if !provider.uses_api_key() {
        return Err("This provider does not use a stored API key.".into());
    }
    Ok(format!("in.yash0.powerdive.windows/{}\0", provider.id())
        .encode_utf16()
        .collect())
}

fn valid(key: &str) -> bool {
    !key.is_empty() && key.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize && key.bytes().all(|b| b.is_ascii_graphic())
}

pub fn write(provider: Provider, key: &mut Secret) -> Result<(), String> {
    let mut name = target(provider)?;
    if !valid(key) {
        return Err("Enter an API key without whitespace (up to 2,560 characters).".into());
    }
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        CredentialBlobSize: key.len() as u32,
        CredentialBlob: key.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: name and key own their buffers throughout the synchronous API call.
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

pub fn read(provider: Provider) -> Result<Option<Secret>, String> {
    let name = target(provider)?;
    let mut out = std::ptr::null_mut();
    // SAFETY: CredReadW returns a single buffer, including its blob. It remains
    // valid until CredFree. Never expose this buffer through a Tauri command.
    unsafe {
        if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut out) == 0 {
            return match GetLastError() {
                ERROR_NOT_FOUND => Ok(None),
                _ => Err(UNAVAILABLE.into()),
            };
        }
        let credential = &*out;
        let mut value = None;
        if !credential.CredentialBlob.is_null() && credential.CredentialBlobSize <= CRED_MAX_CREDENTIAL_BLOB_SIZE {
            let bytes =
                std::slice::from_raw_parts_mut(credential.CredentialBlob, credential.CredentialBlobSize as usize);
            value = std::str::from_utf8(bytes)
                .ok()
                .filter(|s| valid(s))
                .map(|s| Secret::new(s.to_owned()));
            bytes.zeroize();
        }
        CredFree(out.cast());
        value
            .map(Some)
            .ok_or_else(|| "Stored API key is invalid. Replace it in Settings.".into())
    }
}

pub fn remove(provider: Provider) -> Result<(), String> {
    let name = target(provider)?;
    // SAFETY: name is a live NUL-terminated UTF-16 string.
    unsafe {
        if CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 && GetLastError() != ERROR_NOT_FOUND {
            return Err(UNAVAILABLE.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_targets_only_and_printable_keys() {
        assert!(target(Provider::Fake).is_err());
        assert!(target(Provider::Ollama).is_err());
        assert!(target(Provider::Chatgpt).is_err());
        assert_ne!(target(Provider::Openai), target(Provider::Gemini));
        assert!(valid("a-b_c.99"));
        for s in ["", "x\0y", "x\ny", "x y", &"x".repeat(2561)] {
            assert!(!valid(s));
        }
    }
}

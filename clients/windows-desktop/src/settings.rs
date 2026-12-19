use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Fake,
    Ollama,
    Lmstudio,
    Vllm,
    Openai,
    Anthropic,
    Gemini,
    Openrouter,
    Vercel,
    Chatgpt,
}

impl Provider {
    pub fn id(self) -> &'static str {
        match self {
            Self::Fake => "fake",
            Self::Ollama => "ollama",
            Self::Lmstudio => "lmstudio",
            Self::Vllm => "vllm",
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Openrouter => "openrouter",
            Self::Vercel => "vercel",
            Self::Chatgpt => "chatgpt",
        }
    }

    pub fn uses_api_key(self) -> bool {
        matches!(
            self,
            Self::Openai | Self::Anthropic | Self::Gemini | Self::Openrouter | Self::Vercel
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub provider: Provider,
    pub model: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub privacy: Privacy,
    #[serde(default)]
    pub companion: bool,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub pace: u8,
    #[serde(default)]
    pub shortcut: u8,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Privacy {
    pub history: bool,
    pub recent: bool,
    pub memory: bool,
    pub notes: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: Provider::Fake,
            model: "demo".into(),
            profile: String::new(),
            privacy: Privacy::default(),
            companion: false,
            instructions: String::new(),
            pace: 0,
            shortcut: 0,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !self.profile.is_empty() && !valid_profile(&self.profile) {
            return Err("Choose a local Codex profile.".into());
        }
        if self.instructions.chars().count() > 800
            || self.instructions.contains('\0')
            || self.pace > 2
            || self.shortcut > 2
        {
            return Err("Check the assistant preferences.".into());
        }
        if self.privacy.recent && !self.privacy.history {
            return Err("Enable history before sharing recent requests.".into());
        }
        if self.provider == Provider::Fake && self.model != "demo" {
            return Err("The offline planner supports only the demo model.".into());
        }
        if !(1..=160).contains(&self.model.len())
            || self.model.contains("..")
            || !self.model.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
            || self.model.contains("://")
        {
            return Err("Enter a model ID such as family/model or model:version. URLs are not accepted.".into());
        }
        Ok(())
    }

    pub fn spec(&self) -> String {
        format!("{}:{}", self.provider.id(), self.model)
    }

    pub fn load(dir: &Path) -> Result<Self, String> {
        let bytes = match fs::read(dir.join("settings.json")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err("Could not read settings. Check your profile permissions.".into()),
        };
        let mut settings: Self =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid settings. Save them again to reset.")?;
        if settings.provider == Provider::Chatgpt && settings.profile.is_empty() {
            settings.profile = fs::read_to_string(dir.join("codex-profile"))
                .ok()
                .map(|name| name.trim().to_owned())
                .filter(|name| valid_profile(name))
                .unwrap_or_else(|| ".codex".into());
        }
        settings.validate()?;
        Ok(settings)
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| "Could not encode settings.")?;
        let next = dir.join("settings.json.new");
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&next, bytes))
            .and_then(|()| fs::rename(&next, dir.join("settings.json")))
            .map_err(|_| "Could not save settings. Check your profile permissions.".into())
    }
}

pub fn valid_profile(name: &str) -> bool {
    name == ".codex"
        || name.strip_prefix(".codex-").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
}

pub fn profiles() -> Vec<String> {
    let mut names = vec![".codex".to_owned()];
    if let Some(home) = std::env::var_os("USERPROFILE")
        && let Ok(entries) = fs::read_dir(home)
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid_profile(&name) && entry.file_type().is_ok_and(|t| t.is_dir()) {
                names.push(name);
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_settings_remain_private_and_plan_never_needs_a_key() {
        let mut settings: Settings = serde_json::from_str(r#"{"provider":"chatgpt","model":"default"}"#).unwrap();
        assert_eq!(settings.privacy, Privacy::default());
        assert!(!settings.companion);
        assert_eq!(settings.spec(), "chatgpt:default");
        assert!(!settings.provider.uses_api_key());
        assert!(Provider::Vercel.uses_api_key());
        settings.privacy.recent = true;
        assert!(settings.validate().is_err());
    }

    #[test]
    fn profile_names_cannot_escape_the_user_directory() {
        for name in [".codex", ".codex-3", ".codex-additional"] {
            assert!(valid_profile(name));
        }
        for name in [
            ".codex-",
            ".codex-..",
            ".codex-/tmp",
            "C:/Users",
            ".codex-other\\profile",
        ] {
            assert!(!valid_profile(name));
        }
    }

    #[test]
    fn strict_provider_and_model_boundary() {
        for input in [
            r#"{"provider":"codex","model":"x"}"#,
            r#"{"provider":"openai","model":"x","apiKey":"secret"}"#,
            r#"{"provider":"ollama","model":"x","url":"https://other"}"#,
        ] {
            assert!(serde_json::from_str::<Settings>(input).is_err());
        }
        for model in ["", "..", "https://bad", " bad ", "x\n", "../a", "x?key=secret"] {
            assert!(
                Settings {
                    provider: Provider::Openai,
                    model: model.into(),
                    ..Settings::default()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            Settings {
                provider: Provider::Fake,
                model: "script".into(),
                ..Settings::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Settings {
                provider: Provider::Ollama,
                model: "local/vision:7b".into(),
                ..Settings::default()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn persisted_settings_replace_cleanly() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-{}", std::process::id()));
        let settings = Settings {
            provider: Provider::Openrouter,
            model: "vendor/model".into(),
            ..Settings::default()
        };
        Settings::default().save(&dir).unwrap();
        settings.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap(), settings);
        fs::remove_file(dir.join("settings.json")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}

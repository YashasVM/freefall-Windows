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
        }
    }

    pub fn hosted(self) -> bool {
        matches!(self, Self::Openai | Self::Anthropic | Self::Gemini | Self::Openrouter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub provider: Provider,
    pub model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: Provider::Fake,
            model: "demo".into(),
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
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
        let settings: Self =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid settings. Save them again to reset.")?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
                    model: model.into()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            Settings {
                provider: Provider::Fake,
                model: "script".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            Settings {
                provider: Provider::Ollama,
                model: "local/vision:7b".into()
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
        };
        Settings::default().save(&dir).unwrap();
        settings.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap(), settings);
        fs::remove_file(dir.join("settings.json")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}

//! An editable copy of [`BrainConfig`]: every field as the text the user is typing.

use kite_brain::config::{
    BrainConfig, CliTool, Microphone, Position, ProviderConfig, SttConfig, Thinking,
};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    OpenAiCompat,
    Anthropic,
    Cli(CliTool),
}

impl ProviderKind {
    pub const ALL: [Self; 5] = [
        Self::OpenAiCompat,
        Self::Anthropic,
        Self::Cli(CliTool::Claude),
        Self::Cli(CliTool::Codex),
        Self::Cli(CliTool::OpenCode),
    ];

    fn of(config: &ProviderConfig) -> Self {
        match config {
            ProviderConfig::OpenAiCompat { .. } => Self::OpenAiCompat,
            ProviderConfig::Anthropic { .. } => Self::Anthropic,
            ProviderConfig::Cli { tool, .. } => Self::Cli(*tool),
        }
    }

    /// The local command that answers, if one does.
    pub fn cli(self) -> Option<CliTool> {
        match self {
            Self::Cli(tool) => Some(tool),
            _ => None,
        }
    }

    /// Whether requests go to a URL Kite is given, rather than through a local command.
    pub fn has_endpoint(self) -> bool {
        self.cli().is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SttKind {
    HexCli,
    OpenAiCompat,
    Disabled,
}

impl SttKind {
    pub const ALL: [Self; 3] = [Self::HexCli, Self::OpenAiCompat, Self::Disabled];

    fn of(config: &SttConfig) -> Self {
        match config {
            SttConfig::HexCli => Self::HexCli,
            SttConfig::OpenAiCompat { .. } => Self::OpenAiCompat,
            SttConfig::Disabled => Self::Disabled,
        }
    }
}

/// A text field of the settings form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Model,
    BaseUrl,
    KeyEnv,
    SttModel,
    SttBaseUrl,
    SttKeyEnv,
    MaxTurns,
    ImageMaxWidth,
    MemoryDir,
}

impl Field {
    pub const ALL: [Self; 9] = [
        Self::Model,
        Self::BaseUrl,
        Self::KeyEnv,
        Self::SttModel,
        Self::SttBaseUrl,
        Self::SttKeyEnv,
        Self::MaxTurns,
        Self::ImageMaxWidth,
        Self::MemoryDir,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsDraft {
    pub hands_free: bool,
    pub position: Position,
    pub traces: bool,
    /// None leaves it to the model.
    pub thinking: Option<Thinking>,
    /// None follows the desktop's default input.
    pub microphone: Option<Microphone>,
    /// The configuration being edited; settings the form does not show come from here.
    base: BrainConfig,
    provider: ProviderKind,
    stt: SttKind,
    text: [String; Field::ALL.len()],
}

impl SettingsDraft {
    pub fn new(config: &BrainConfig) -> Self {
        let mut draft = Self {
            hands_free: config.hands_free,
            position: config.position,
            traces: config.traces,
            thinking: config.thinking,
            microphone: config.microphone.clone(),
            base: config.clone(),
            provider: ProviderKind::of(&config.provider),
            stt: SttKind::of(&config.stt),
            text: Default::default(),
        };
        draft.load_provider(&config.provider);
        draft.load_stt(&config.stt);
        draft.set(Field::MaxTurns, config.max_turns.to_string());
        draft.set(Field::ImageMaxWidth, config.image_max_width.to_string());
        draft.set(Field::MemoryDir, config.memory_dir.display().to_string());
        draft
    }

    pub fn provider(&self) -> ProviderKind {
        self.provider
    }

    pub fn stt(&self) -> SttKind {
        self.stt
    }

    pub fn listens_always(&self) -> bool {
        self.hands_free && self.stt != SttKind::Disabled
    }

    pub fn get(&self, field: Field) -> &str {
        &self.text[field as usize]
    }

    pub fn set(&mut self, field: Field, value: impl Into<String>) {
        self.text[field as usize] = value.into();
    }

    /// Switch provider, filling in the saved values for it or else its defaults.
    pub fn set_provider(&mut self, kind: ProviderKind) {
        if kind == self.provider {
            return;
        }
        self.provider = kind;
        let config = if ProviderKind::of(&self.base.provider) == kind {
            self.base.provider.clone()
        } else {
            match kind {
                ProviderKind::OpenAiCompat => ProviderConfig::default(),
                ProviderKind::Anthropic => defaults("[provider]\ntype = \"anthropic\"").provider,
                ProviderKind::Cli(tool) => ProviderConfig::Cli { tool, model: None },
            }
        };
        self.load_provider(&config);
    }

    pub fn set_stt(&mut self, kind: SttKind) {
        if kind == self.stt {
            return;
        }
        self.stt = kind;
        if kind == SttKind::OpenAiCompat {
            let config = if SttKind::of(&self.base.stt) == kind {
                self.base.stt.clone()
            } else {
                defaults("[stt]\ntype = \"openai_compat\"").stt
            };
            self.load_stt(&config);
        }
    }

    fn load_provider(&mut self, config: &ProviderConfig) {
        let (url, key, model) = match config {
            ProviderConfig::OpenAiCompat {
                base_url,
                api_key_env,
                model,
            }
            | ProviderConfig::Anthropic {
                base_url,
                api_key_env,
                model,
            } => (base_url.as_str(), api_key_env.as_str(), model.as_str()),
            ProviderConfig::Cli { model, .. } => ("", "", model.as_deref().unwrap_or_default()),
        };
        self.set(Field::BaseUrl, url);
        self.set(Field::KeyEnv, key);
        self.set(Field::Model, model);
    }

    fn load_stt(&mut self, config: &SttConfig) {
        if let SttConfig::OpenAiCompat {
            base_url,
            api_key_env,
            model,
        } = config
        {
            self.set(Field::SttBaseUrl, base_url);
            self.set(Field::SttKeyEnv, api_key_env);
            self.set(Field::SttModel, model);
        }
    }

    /// Whether the form shows this field for the current choices.
    pub fn shows(&self, field: Field) -> bool {
        match field {
            Field::BaseUrl | Field::KeyEnv => self.provider.has_endpoint(),
            Field::SttModel | Field::SttBaseUrl | Field::SttKeyEnv => {
                self.stt == SttKind::OpenAiCompat
            }
            _ => true,
        }
    }

    /// What is wrong with a field, in the user's words.
    pub fn problem(&self, field: Field) -> Option<&'static str> {
        if !self.shows(field) {
            return None;
        }
        let value = self.get(field).trim();
        match field {
            Field::Model if value.is_empty() && self.provider.has_endpoint() => {
                Some("Enter a model name")
            }
            // OpenCode takes the level as part of the model's name.
            Field::Model
                if value.is_empty()
                    && self.thinking.is_some()
                    && self.provider == ProviderKind::Cli(CliTool::OpenCode) =>
            {
                Some("Choose a model to set its thinking")
            }
            Field::SttModel if value.is_empty() => Some("Enter a model name"),
            Field::BaseUrl | Field::SttBaseUrl if !is_http_url(value) => {
                Some("Enter a URL starting with http:// or https://")
            }
            // Keys never go in the config file, so catch one pasted here by mistake.
            Field::KeyEnv | Field::SttKeyEnv if !value.is_empty() && !is_env_name(value) => {
                Some("Enter the variable's name, not the key")
            }
            Field::MaxTurns | Field::ImageMaxWidth if parse_positive(value).is_none() => {
                Some("Enter a whole number above 0")
            }
            Field::MemoryDir if value.is_empty() => Some("Choose a folder"),
            _ => None,
        }
    }

    pub fn is_valid(&self) -> bool {
        Field::ALL.iter().all(|f| self.problem(*f).is_none())
    }

    /// The edited configuration, or the first problem with it.
    pub fn to_config(&self) -> Result<BrainConfig, &'static str> {
        if let Some(problem) = Field::ALL.iter().find_map(|f| self.problem(*f)) {
            return Err(problem);
        }
        let text = |f: Field| self.get(f).trim().to_owned();
        let number = |f: Field| parse_positive(self.get(f).trim()).ok_or("Enter a whole number");
        let provider = match self.provider {
            ProviderKind::OpenAiCompat => ProviderConfig::OpenAiCompat {
                base_url: text(Field::BaseUrl),
                api_key_env: text(Field::KeyEnv),
                model: text(Field::Model),
            },
            ProviderKind::Anthropic => ProviderConfig::Anthropic {
                base_url: text(Field::BaseUrl),
                api_key_env: text(Field::KeyEnv),
                model: text(Field::Model),
            },
            ProviderKind::Cli(tool) => ProviderConfig::Cli {
                tool,
                model: Some(text(Field::Model)).filter(|m| !m.is_empty()),
            },
        };
        let stt = match self.stt {
            SttKind::HexCli => SttConfig::HexCli,
            SttKind::OpenAiCompat => SttConfig::OpenAiCompat {
                base_url: text(Field::SttBaseUrl),
                api_key_env: text(Field::SttKeyEnv),
                model: text(Field::SttModel),
            },
            SttKind::Disabled => SttConfig::Disabled,
        };
        Ok(BrainConfig {
            provider,
            hands_free: self.hands_free,
            position: self.position,
            traces: self.traces,
            thinking: self.thinking,
            stt,
            microphone: self.microphone.clone(),
            max_turns: number(Field::MaxTurns)? as usize,
            image_max_width: number(Field::ImageMaxWidth)?,
            memory_dir: PathBuf::from(text(Field::MemoryDir)),
            ..self.base.clone()
        })
    }
}

/// The brain's own defaults for a partial config, so they live in one place.
fn defaults(toml: &str) -> BrainConfig {
    BrainConfig::from_toml(toml).unwrap_or_default()
}

fn parse_positive(value: &str) -> Option<u32> {
    value.parse().ok().filter(|n| *n > 0)
}

fn is_http_url(value: &str) -> bool {
    ["http://", "https://"]
        .iter()
        .any(|scheme| value.strip_prefix(scheme).is_some_and(|r| !r.is_empty()))
}

fn is_env_name(value: &str) -> bool {
    !value.starts_with(|c: char| c.is_ascii_digit())
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_and_stt_choice_round_trips_and_keeps_hidden_settings() {
        for toml in [
            "hands_free = true\nposition = \"top\"\ntraces = false\nthinking = \"xhigh\"\nmax_tokens = 77\nheadless_deny_confirm = false",
            "max_tokens = 77\n[provider]\ntype = \"anthropic\"\nmodel = \"m\"\n[stt]\ntype = \"disabled\"",
            "[microphone]\nid = \"pulseaudio:usb\"\nname = \"Desk\"",
            "max_tokens = 77\n[provider]\ntype = \"cli\"\ntool = \"opencode\"\nmodel = \"zai/glm-5.4\"\n[stt]\ntype = \"openai_compat\"",
        ] {
            let config = BrainConfig::from_toml(toml).unwrap();
            assert_eq!(SettingsDraft::new(&config).to_config().unwrap(), config);
        }
    }

    #[test]
    fn switching_provider_loads_its_defaults_and_switching_back_restores_saved_values() {
        let mut saved = BrainConfig::default();
        saved.provider.set_model(Some("my-model".into()));
        let mut draft = SettingsDraft::new(&saved);

        draft.set_provider(ProviderKind::Anthropic);
        assert_eq!(draft.get(Field::KeyEnv), "ANTHROPIC_API_KEY");
        assert_ne!(draft.get(Field::Model), "my-model");

        draft.set_provider(ProviderKind::OpenAiCompat);
        assert_eq!(draft.to_config().unwrap(), saved);
    }

    #[test]
    fn opencode_needs_a_model_to_set_its_thinking() {
        let mut draft = SettingsDraft::new(&BrainConfig::default());
        draft.set_provider(ProviderKind::Cli(CliTool::OpenCode));
        assert!(draft.is_valid());
        draft.thinking = Some(Thinking::Low);
        assert!(draft.problem(Field::Model).is_some());
        draft.set(Field::Model, "zai/glm-5.4");
        assert!(draft.is_valid());
    }

    #[test]
    fn a_pasted_api_key_and_a_zero_limit_are_rejected() {
        let mut draft = SettingsDraft::new(&BrainConfig::default());
        assert!(draft.is_valid());
        draft.set(Field::KeyEnv, "sk-proj-abc123");
        draft.set(Field::MaxTurns, "0");
        assert!(draft.problem(Field::KeyEnv).is_some());
        assert!(draft.problem(Field::MaxTurns).is_some());
        assert!(draft.to_config().is_err());
    }
}

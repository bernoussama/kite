//! Model, STT and loop configuration, loaded from
//! `~/.config/kite/config.toml` (or `config.json`) with environment overrides.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DEFAULT_MAX_TURNS: usize = 20;
const DEFAULT_MAX_TOKENS: u32 = 1024;
const DEFAULT_IMAGE_MAX_WIDTH: u32 = 1280;
const DEFAULT_OPENAI_BASE: &str = "http://127.0.0.1:11434/v1";
const DEFAULT_OPENAI_MODEL: &str = "qwen2.5:7b";
const DEFAULT_ANTHROPIC_BASE: &str = "https://api.anthropic.com/v1";
const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-4-5";
const DEFAULT_STT_BASE: &str = "http://127.0.0.1:8000/v1";
const DEFAULT_STT_MODEL: &str = "whisper-1";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("configuration I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid configuration: {0}")]
    Parse(String),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliTool {
    #[default]
    Claude,
    Codex,
}

impl CliTool {
    pub fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderConfig {
    /// OpenAI Chat Completions: OpenAI, OpenRouter, DeepSeek, Ollama, LM Studio,
    /// Gemini's compat endpoint, or a local CLIProxyAPI.
    #[serde(rename = "openai_compat")]
    OpenAiCompat {
        #[serde(default = "default_openai_base")]
        base_url: String,
        #[serde(default)]
        api_key_env: String,
        #[serde(default = "default_openai_model")]
        model: String,
    },
    #[serde(rename = "anthropic")]
    Anthropic {
        #[serde(default = "default_anthropic_base")]
        base_url: String,
        #[serde(default = "default_anthropic_key_env")]
        api_key_env: String,
        #[serde(default = "default_anthropic_model")]
        model: String,
    },
    #[serde(rename = "cli")]
    Cli {
        #[serde(default)]
        tool: CliTool,
        #[serde(default)]
        model: Option<String>,
    },
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self::OpenAiCompat {
            base_url: default_openai_base(),
            api_key_env: String::new(),
            model: default_openai_model(),
        }
    }
}

impl ProviderConfig {
    pub fn model(&self) -> Option<&str> {
        match self {
            Self::OpenAiCompat { model, .. } | Self::Anthropic { model, .. } => Some(model),
            Self::Cli { model, .. } => model.as_deref(),
        }
    }

    pub fn set_model(&mut self, model: Option<String>) {
        let Some(model) = model else { return };
        match self {
            Self::OpenAiCompat { model: m, .. } | Self::Anthropic { model: m, .. } => *m = model,
            Self::Cli { model: m, .. } => *m = Some(model),
        }
    }

    pub fn set_base_url(&mut self, base_url: Option<String>) {
        let Some(base_url) = base_url else { return };
        match self {
            Self::OpenAiCompat { base_url: b, .. } | Self::Anthropic { base_url: b, .. } => {
                *b = base_url
            }
            Self::Cli { .. } => {}
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SttConfig {
    /// Local Parakeet through `hex transcribe <wav> --json`.
    #[default]
    #[serde(rename = "hex_cli")]
    HexCli,
    /// Any OpenAI-compatible `/v1/audio/transcriptions` server.
    #[serde(rename = "openai_compat")]
    OpenAiCompat {
        #[serde(default = "default_stt_base")]
        base_url: String,
        #[serde(default)]
        api_key_env: String,
        #[serde(default = "default_stt_model")]
        model: String,
    },
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrainConfig {
    #[serde(default)]
    pub provider: ProviderConfig,
    #[serde(default)]
    pub stt: SttConfig,
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_image_max_width")]
    pub image_max_width: u32,
    #[serde(default = "default_memory_dir")]
    pub memory_dir: PathBuf,
    #[serde(default = "default_headless_deny_confirm")]
    pub headless_deny_confirm: bool,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            provider: ProviderConfig::default(),
            stt: SttConfig::default(),
            max_turns: default_max_turns(),
            max_tokens: default_max_tokens(),
            image_max_width: default_image_max_width(),
            memory_dir: default_memory_dir(),
            headless_deny_confirm: default_headless_deny_confirm(),
        }
    }
}

fn default_max_turns() -> usize {
    DEFAULT_MAX_TURNS
}

fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS
}

fn default_image_max_width() -> u32 {
    DEFAULT_IMAGE_MAX_WIDTH
}

fn default_headless_deny_confirm() -> bool {
    true
}

fn default_openai_base() -> String {
    DEFAULT_OPENAI_BASE.into()
}

fn default_openai_model() -> String {
    DEFAULT_OPENAI_MODEL.into()
}

fn default_anthropic_base() -> String {
    DEFAULT_ANTHROPIC_BASE.into()
}

fn default_anthropic_model() -> String {
    DEFAULT_ANTHROPIC_MODEL.into()
}

fn default_anthropic_key_env() -> String {
    "ANTHROPIC_API_KEY".into()
}

fn default_stt_base() -> String {
    DEFAULT_STT_BASE.into()
}

fn default_stt_model() -> String {
    DEFAULT_STT_MODEL.into()
}

/// `~/.config/kite/memory`, honouring `XDG_CONFIG_HOME`.
pub fn default_memory_dir() -> PathBuf {
    config_dir_with(&|key| std::env::var(key).ok())
        .map(|dir| dir.join("memory"))
        .unwrap_or_else(|| PathBuf::from(".kite/memory"))
}

fn config_dir_with(lookup: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(dir) = lookup("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        let path = PathBuf::from(dir);
        if path.is_absolute() {
            return Some(path.join("kite"));
        }
    }
    let home = lookup("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| lookup("USERPROFILE").filter(|h| !h.is_empty()))
        .map(PathBuf::from)?;
    Some(home.join(".config").join("kite"))
}

fn env_lookup(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

impl BrainConfig {
    /// Load the config file (if any) and apply environment overrides.
    pub fn load() -> Result<Self, ConfigError> {
        Self::load_with_env(env_lookup)
    }

    /// Like [`Self::load`], with an injected environment lookup for tests.
    pub fn load_with_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let path = config_dir_with(&lookup).map(|dir| {
            let toml = dir.join("config.toml");
            let json = dir.join("config.json");
            if !toml.exists() && json.is_file() {
                json
            } else {
                toml
            }
        });
        let mut config = match path {
            Some(path) if path.is_file() => Self::from_file(&path)?,
            _ => Self::default(),
        };
        config.apply_env_overrides(&lookup)?;
        Ok(config)
    }

    /// Read `config.toml` or `config.json`; missing fields keep their defaults.
    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)?;
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            Self::from_json(&text)
        } else {
            Self::from_toml(&text)
        }
    }

    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        serde_json::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    /// Apply `KITE_*` environment overrides without touching the environment.
    pub fn apply_env_overrides(
        &mut self,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        if let Some(dir) = lookup("KITE_MEMORY_DIR") {
            self.memory_dir = PathBuf::from(dir);
        }
        if let Some(value) = lookup("KITE_MAX_TURNS") {
            self.max_turns = parse_number("KITE_MAX_TURNS", &value)?;
            if self.max_turns == 0 {
                return Err(ConfigError::Invalid(
                    "KITE_MAX_TURNS must be at least 1".into(),
                ));
            }
        }
        if let Some(value) = lookup("KITE_MAX_TOKENS") {
            self.max_tokens = parse_number("KITE_MAX_TOKENS", &value)?;
            if self.max_tokens == 0 {
                return Err(ConfigError::Invalid(
                    "KITE_MAX_TOKENS must be at least 1".into(),
                ));
            }
        }
        if let Some(value) = lookup("KITE_IMAGE_MAX_WIDTH") {
            self.image_max_width = parse_number("KITE_IMAGE_MAX_WIDTH", &value)?;
            if self.image_max_width == 0 {
                return Err(ConfigError::Invalid(
                    "KITE_IMAGE_MAX_WIDTH must be at least 1".into(),
                ));
            }
        }
        if let Some(value) = lookup("KITE_HEADLESS_DENY_CONFIRM") {
            self.headless_deny_confirm = parse_bool("KITE_HEADLESS_DENY_CONFIRM", &value)?;
        }

        self.apply_stt_env(lookup);
        self.apply_provider_env(lookup)?;
        Ok(())
    }

    fn apply_stt_env(&mut self, lookup: &dyn Fn(&str) -> Option<String>) {
        let requested = lookup("KITE_STT").map(|s| s.to_ascii_lowercase());
        if let Some(kind) = requested.as_deref() {
            let (base, key_env, model) = match &self.stt {
                SttConfig::OpenAiCompat {
                    base_url,
                    api_key_env,
                    model,
                } => (base_url.clone(), api_key_env.clone(), model.clone()),
                _ => (default_stt_base(), String::new(), default_stt_model()),
            };
            match kind {
                "hex" | "hex_cli" | "hex-cli" => self.stt = SttConfig::HexCli,
                "disabled" | "none" | "off" => self.stt = SttConfig::Disabled,
                "openai_compat" | "openai-compat" | "openai" => {
                    self.stt = SttConfig::OpenAiCompat {
                        base_url: lookup("KITE_STT_BASE_URL").unwrap_or(base),
                        api_key_env: lookup("KITE_STT_API_KEY_ENV").unwrap_or(key_env),
                        model: lookup("KITE_STT_MODEL").unwrap_or(model),
                    };
                }
                _ => {}
            }
        }
        if let SttConfig::OpenAiCompat {
            base_url,
            api_key_env,
            model,
        } = &mut self.stt
        {
            if let Some(v) = lookup("KITE_STT_BASE_URL") {
                *base_url = v;
            }
            if let Some(v) = lookup("KITE_STT_API_KEY_ENV") {
                *api_key_env = v;
            }
            if let Some(v) = lookup("KITE_STT_MODEL") {
                *model = v;
            }
        }
    }

    fn apply_provider_env(
        &mut self,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        if let Some(kind) = lookup("KITE_PROVIDER") {
            let kind = kind.to_ascii_lowercase();
            let requested_model = lookup("KITE_MODEL");
            let openai = match &self.provider {
                ProviderConfig::OpenAiCompat {
                    base_url,
                    api_key_env,
                    model,
                } => Some((base_url.clone(), api_key_env.clone(), model.clone())),
                _ => None,
            };
            let anthropic = match &self.provider {
                ProviderConfig::Anthropic {
                    base_url,
                    api_key_env,
                    model,
                } => Some((base_url.clone(), api_key_env.clone(), model.clone())),
                _ => None,
            };
            let cli_model = match &self.provider {
                ProviderConfig::Cli { model, .. } => model.clone(),
                _ => None,
            };
            self.provider = match kind.as_str() {
                "openai_compat" | "openai-compat" | "openai" | "ollama" | "openrouter" => {
                    let fallback_base = if kind == "openrouter" {
                        "https://openrouter.ai/api/v1".to_owned()
                    } else {
                        default_openai_base()
                    };
                    let (base, key_env, current_model) = openai.unwrap_or_else(|| {
                        (fallback_base.clone(), String::new(), default_openai_model())
                    });
                    ProviderConfig::OpenAiCompat {
                        base_url: lookup("KITE_BASE_URL")
                            .or(Some(base))
                            .unwrap_or(fallback_base),
                        api_key_env: lookup("KITE_API_KEY_ENV")
                            .or(Some(key_env))
                            .unwrap_or_default(),
                        model: requested_model
                            .or(Some(current_model))
                            .unwrap_or_else(default_openai_model),
                    }
                }
                "anthropic" => {
                    let (base, key_env, current_model) = anthropic.unwrap_or_else(|| {
                        (
                            default_anthropic_base(),
                            default_anthropic_key_env(),
                            default_anthropic_model(),
                        )
                    });
                    ProviderConfig::Anthropic {
                        base_url: lookup("KITE_BASE_URL")
                            .or(Some(base))
                            .unwrap_or_else(default_anthropic_base),
                        api_key_env: lookup("KITE_API_KEY_ENV")
                            .or(Some(key_env))
                            .unwrap_or_else(default_anthropic_key_env),
                        model: requested_model
                            .or(Some(current_model))
                            .unwrap_or_else(default_anthropic_model),
                    }
                }
                "claude" => ProviderConfig::Cli {
                    tool: CliTool::Claude,
                    model: requested_model.or(cli_model),
                },
                "codex" => ProviderConfig::Cli {
                    tool: CliTool::Codex,
                    model: requested_model.or(cli_model),
                },
                other => {
                    return Err(ConfigError::Invalid(format!(
                        "unknown KITE_PROVIDER {other:?} (expected openai_compat, anthropic, claude or codex)"
                    )));
                }
            };
            return Ok(());
        }

        if let Some(model) = lookup("KITE_MODEL") {
            self.provider.set_model(Some(model));
        }
        if let Some(base_url) = lookup("KITE_BASE_URL") {
            self.provider.set_base_url(Some(base_url));
        }
        if let Some(key_env) = lookup("KITE_API_KEY_ENV") {
            match &mut self.provider {
                ProviderConfig::OpenAiCompat { api_key_env, .. }
                | ProviderConfig::Anthropic { api_key_env, .. } => *api_key_env = key_env,
                ProviderConfig::Cli { .. } => {}
            }
        }
        Ok(())
    }
}

fn parse_number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, ConfigError> {
    value
        .trim()
        .parse()
        .map_err(|_| ConfigError::Invalid(format!("{name} is not a valid number: {value:?}")))
}

fn parse_bool(name: &str, value: &str) -> Result<bool, ConfigError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::Invalid(format!(
            "{name} is not a boolean: {value:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_local_and_safe() {
        let cfg = BrainConfig::default();
        assert_eq!(cfg.max_turns, 20);
        assert_eq!(cfg.max_tokens, 1024);
        assert_eq!(cfg.image_max_width, 1280);
        assert!(cfg.headless_deny_confirm);
        assert_eq!(cfg.stt, SttConfig::HexCli);
        let ProviderConfig::OpenAiCompat {
            base_url,
            api_key_env,
            ..
        } = cfg.provider
        else {
            panic!("expected local openai-compatible default");
        };
        assert!(base_url.contains("127.0.0.1"));
        assert!(api_key_env.is_empty());
    }

    #[test]
    fn toml_and_json_files_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let toml_path = dir.path().join("config.toml");
        std::fs::write(
            &toml_path,
            r#"
max_turns = 7
image_max_width = 640
headless_deny_confirm = false
memory_dir = "/tmp/opencode/kite-memory"

[provider]
type = "anthropic"
base_url = "https://api.anthropic.com/v1"
api_key_env = "ANTHROPIC_API_KEY"
model = "claude-sonnet-4-5"

[stt]
type = "openai_compat"
base_url = "http://localhost:8000/v1"
model = "whisper-1"
"#,
        )
        .unwrap();
        let toml_cfg = BrainConfig::from_file(&toml_path).unwrap();
        assert_eq!(toml_cfg.max_turns, 7);
        assert_eq!(toml_cfg.image_max_width, 640);
        assert!(!toml_cfg.headless_deny_confirm);
        assert_eq!(
            toml_cfg.memory_dir,
            PathBuf::from("/tmp/opencode/kite-memory")
        );
        assert!(matches!(
            toml_cfg.provider,
            ProviderConfig::Anthropic { .. }
        ));
        assert!(matches!(toml_cfg.stt, SttConfig::OpenAiCompat { .. }));

        let json = serde_json::to_string_pretty(&toml_cfg).unwrap();
        assert_eq!(BrainConfig::from_json(&json).unwrap(), toml_cfg);
    }

    #[test]
    fn partial_config_and_env_overrides() {
        let cfg = BrainConfig::from_toml(
            r#"
max_turns = 3
[provider]
type = "cli"
tool = "codex"
model = "gpt-5-codex"
"#,
        )
        .unwrap();
        assert_eq!(cfg.max_turns, 3);
        assert_eq!(
            cfg.provider,
            ProviderConfig::Cli {
                tool: CliTool::Codex,
                model: Some("gpt-5-codex".into())
            }
        );

        let env = |key: &str| match key {
            "KITE_MAX_TURNS" => Some("9".into()),
            "KITE_MAX_TOKENS" => Some("2048".into()),
            "KITE_IMAGE_MAX_WIDTH" => Some("800".into()),
            "KITE_HEADLESS_DENY_CONFIRM" => Some("false".into()),
            "KITE_MEMORY_DIR" => Some("/tmp/opencode/mem".into()),
            "KITE_STT" => Some("disabled".into()),
            "KITE_PROVIDER" => Some("anthropic".into()),
            "KITE_MODEL" => Some("claude-test".into()),
            "KITE_API_KEY_ENV" => Some("MY_KEY".into()),
            _ => None,
        };
        let mut cfg = BrainConfig::default();
        cfg.apply_env_overrides(&env).unwrap();
        assert_eq!(cfg.max_turns, 9);
        assert_eq!(cfg.max_tokens, 2048);
        assert_eq!(cfg.image_max_width, 800);
        assert!(!cfg.headless_deny_confirm);
        assert_eq!(cfg.memory_dir, PathBuf::from("/tmp/opencode/mem"));
        assert_eq!(cfg.stt, SttConfig::Disabled);
        assert_eq!(
            cfg.provider,
            ProviderConfig::Anthropic {
                base_url: default_anthropic_base(),
                api_key_env: "MY_KEY".into(),
                model: "claude-test".into(),
            }
        );
    }

    #[test]
    fn invalid_env_numbers_are_reports() {
        let env = |key: &str| (key == "KITE_MAX_TURNS").then(|| "many".into());
        let err = BrainConfig::default()
            .apply_env_overrides(&env)
            .unwrap_err();
        assert!(err.to_string().contains("KITE_MAX_TURNS"), "{err}");
        let env = |key: &str| (key == "KITE_MAX_TURNS").then(|| "0".into());
        assert!(BrainConfig::default().apply_env_overrides(&env).is_err());
    }
}

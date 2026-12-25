//! Model, STT and loop configuration, loaded from
//! `~/.config/kite/config.toml` (or `config.json`) with environment overrides.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, TableLike};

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CliTool {
    #[default]
    Claude,
    Codex,
    OpenCode,
}

impl CliTool {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::OpenCode];

    pub fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
        }
    }
}

/// How much the model thinks before it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl Thinking {
    pub const ALL: [Self; 5] = [Self::Low, Self::Medium, Self::High, Self::XHigh, Self::Max];

    /// The name every provider uses for this level.
    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl std::str::FromStr for Thinking {
    type Err = ConfigError;

    fn from_str(value: &str) -> Result<Self, ConfigError> {
        let wanted = value.trim().to_ascii_lowercase();
        let level = Self::ALL.into_iter().find(|t| t.name() == wanted);
        level.ok_or_else(|| {
            ConfigError::Invalid(format!(
                "unknown thinking level {value:?} (expected low, medium, high, xhigh or max)"
            ))
        })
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
    /// This tool, with the requested model or else the one already chosen for the same tool.
    pub fn with_cli(&self, tool: CliTool, model: Option<String>) -> Self {
        let saved = match self {
            Self::Cli { tool: t, model } if *t == tool => model.clone(),
            _ => None,
        };
        Self::Cli {
            tool,
            model: model.or(saved),
        }
    }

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

/// An audio input the user can choose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Microphone {
    /// `host:device`. Stays the same when the device is unplugged and comes back.
    pub id: String,
    /// What the user calls it, kept so a missing one can be named.
    #[serde(default)]
    pub name: String,
}

impl Microphone {
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}

/// The screen edge the overlay sits at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Position {
    #[default]
    Bottom,
    Top,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrainConfig {
    #[serde(default)]
    pub provider: ProviderConfig,
    /// None leaves it to the model.
    #[serde(default)]
    pub thinking: Option<Thinking>,
    #[serde(default)]
    pub stt: SttConfig,
    /// None follows the desktop's default input.
    #[serde(default)]
    pub microphone: Option<Microphone>,
    /// Listen all the time and act on what is said, instead of only while asked to.
    #[serde(default)]
    pub hands_free: bool,
    #[serde(default)]
    pub position: Position,
    /// Keep a record of each run in the memory folder, screenshots included.
    #[serde(default = "default_traces")]
    pub traces: bool,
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
    #[serde(default)]
    pub hotkeys: HotkeyConfig,
}

/// Global hotkeys, written like `Super+Alt+A`. The defaults are free on a stock Omarchy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    /// Open or fold the command bar.
    pub open: String,
    pub pen: String,
    /// Hold to speak.
    pub talk: String,
    pub stop: String,
    /// Allow a prompted risky action (bound only while asking).
    pub allow: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            open: "Super+Alt+A".into(),
            pen: "Super+Alt+P".into(),
            talk: "Super+Alt+V".into(),
            stop: "Super+Alt+Escape".into(),
            allow: "Super+Alt+Y".into(),
        }
    }
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            provider: ProviderConfig::default(),
            thinking: None,
            stt: SttConfig::default(),
            microphone: None,
            hands_free: false,
            position: Position::default(),
            traces: default_traces(),
            max_turns: default_max_turns(),
            max_tokens: default_max_tokens(),
            image_max_width: default_image_max_width(),
            memory_dir: default_memory_dir(),
            headless_deny_confirm: default_headless_deny_confirm(),
            hotkeys: HotkeyConfig::default(),
        }
    }
}

fn default_traces() -> bool {
    true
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

fn config_path_with(lookup: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let dir = config_dir_with(lookup)?;
    let (toml, json) = (dir.join("config.toml"), dir.join("config.json"));
    Some(if !toml.exists() && json.is_file() {
        json
    } else {
        toml
    })
}

fn is_json(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

/// Copy the settings that differ between two versions into a TOML table, leaving the
/// others, unknown keys and comments as they are.
fn merge_toml(file: &mut dyn TableLike, old: &dyn TableLike, new: &dyn TableLike) {
    for (key, value) in new.iter() {
        let before = old.get(key);
        if before.is_some_and(|b| b.to_string() == value.to_string()) {
            continue;
        }
        let nested = (
            file.get_mut(key).and_then(Item::as_table_like_mut),
            before.and_then(Item::as_table_like),
            value.as_table_like(),
        );
        if let (Some(file), Some(old), Some(new)) = nested {
            merge_toml(file, old, new);
        } else {
            file.insert(key, value.clone());
        }
    }
    for (key, _) in old.iter().filter(|(key, _)| new.get(key).is_none()) {
        file.remove(key);
    }
}

/// [`merge_toml`] for JSON.
fn merge_json(file: &mut Map<String, Value>, old: &Map<String, Value>, new: &Map<String, Value>) {
    for (key, value) in new
        .iter()
        .filter(|(key, value)| old.get(*key) != Some(value))
    {
        match (file.get_mut(key), old.get(key), value) {
            (Some(Value::Object(file)), Some(Value::Object(old)), Value::Object(new)) => {
                merge_json(file, old, new);
            }
            _ => {
                file.insert(key.clone(), value.clone());
            }
        }
    }
    file.retain(|key, _| new.contains_key(key) || !old.contains_key(key));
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
        let mut config = match config_path_with(&lookup) {
            Some(path) if path.is_file() => Self::from_file(&path)?,
            _ => Self::default(),
        };
        config.apply_env_overrides(&lookup)?;
        Ok(config)
    }

    /// Read `config.toml` or `config.json`; missing fields keep their defaults.
    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)?;
        if is_json(path) {
            Self::from_json(&text)
        } else {
            Self::from_toml(&text)
        }
    }

    /// The file [`Self::load`] reads, whether or not it exists yet.
    pub fn path() -> Option<PathBuf> {
        config_path_with(&env_lookup)
    }

    /// Write what changed since `before` to `path`. Only those settings are touched, so
    /// environment overrides are not made permanent and hand-written notes survive.
    pub fn save_changes(&self, before: &Self, path: &Path) -> Result<(), ConfigError> {
        let parse = |e: &dyn std::fmt::Display| ConfigError::Parse(e.to_string());
        // Through a symlink, as dotfile managers use, rather than over it.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let merged = if is_json(&path) {
            let object = |config: &Self| match serde_json::to_value(config) {
                Ok(Value::Object(map)) => Ok(map),
                Ok(_) => unreachable!("a struct serialises to an object"),
                Err(e) => Err(parse(&e)),
            };
            let mut file = if text.is_empty() {
                Map::new()
            } else {
                serde_json::from_str(&text).map_err(|e| parse(&e))?
            };
            merge_json(&mut file, &object(before)?, &object(self)?);
            serde_json::to_string_pretty(&file).map_err(|e| parse(&e))? + "\n"
        } else {
            let document =
                |config: &Self| toml_edit::ser::to_document(config).map_err(|e| parse(&e));
            let mut file: DocumentMut = text.parse().map_err(|e| parse(&e))?;
            let (old, new) = (document(before)?, document(self)?);
            merge_toml(file.as_table_mut(), old.as_table(), new.as_table());
            file.to_string()
        };
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut replacement = tempfile::NamedTempFile::new_in(dir)?;
        replacement.write_all(merged.as_bytes())?;
        if let Ok(existing) = std::fs::metadata(&path) {
            replacement
                .as_file()
                .set_permissions(existing.permissions())?;
        }
        replacement.persist(&path).map_err(|e| e.error)?;
        Ok(())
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
        if let Some(value) = lookup("KITE_THINKING") {
            self.thinking = Some(value.parse()?);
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
        if let Some(value) = lookup("KITE_HANDS_FREE") {
            self.hands_free = parse_bool("KITE_HANDS_FREE", &value)?;
        }
        if let Some(value) = lookup("KITE_TRACES") {
            self.traces = parse_bool("KITE_TRACES", &value)?;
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
                other => match CliTool::ALL.into_iter().find(|t| t.program() == other) {
                    Some(tool) => self.provider.with_cli(tool, requested_model),
                    None => {
                        return Err(ConfigError::Invalid(format!(
                            "unknown KITE_PROVIDER {other:?} (expected openai_compat, anthropic, claude, codex or opencode)"
                        )));
                    }
                },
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
    fn a_microphone_is_added_to_an_old_file_and_removed_again() {
        let dir = tempfile::tempdir().unwrap();
        for (file, old) in [
            (
                "config.toml",
                "max_turns = 9 # few\n\n[stt]\ntype = \"hex_cli\"\n",
            ),
            ("config.json", "{\"max_turns\": 9}"),
        ] {
            let path = dir.path().join(file);
            std::fs::write(&path, old).unwrap();
            let before = BrainConfig::from_file(&path).unwrap();
            assert_eq!(before.microphone, None);

            let mut chosen = before.clone();
            chosen.microphone = Some(Microphone {
                id: "pulseaudio:usb".into(),
                name: "Desk".into(),
            });
            chosen.save_changes(&before, &path).unwrap();
            assert_eq!(BrainConfig::from_file(&path).unwrap(), chosen);

            before.save_changes(&chosen, &path).unwrap();
            assert_eq!(BrainConfig::from_file(&path).unwrap(), before);
        }
    }

    #[test]
    fn saving_changes_only_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let toml = "# mine\nfuture = 1\nmax_turns = 9 # few\n\n[provider]\ntype = \"openai_compat\"\n\
                    base_url = \"http://127.0.0.1:1/v1\" # local\nmodel = \"a\"\n";
        std::fs::write(&path, toml).unwrap();
        let mut before = BrainConfig::from_file(&path).unwrap();
        // An environment override, which must not become permanent.
        before.max_tokens = 7;
        let mut after = before.clone();
        after.provider.set_model(Some("b".into()));
        after.save_changes(&before, &path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(saved, toml.replace("\"a\"", "\"b\""));

        // Another provider leaves nothing of the old one behind.
        let mut cli = after.clone();
        cli.provider = ProviderConfig::Cli {
            tool: CliTool::Codex,
            model: None,
        };
        cli.save_changes(&after, &path).unwrap();
        let read = BrainConfig::from_file(&path).unwrap();
        assert_eq!((read.provider, read.max_turns), (cli.provider.clone(), 9));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("base_url") && saved.contains("# mine\nfuture = 1"));

        let json = dir.path().join("new/config.json");
        cli.save_changes(&after, &json).unwrap();
        let read = BrainConfig::from_file(&json).unwrap();
        assert_eq!(read.provider, cli.provider);
        assert!(
            !std::fs::read_to_string(&json)
                .unwrap()
                .contains("max_turns")
        );
    }

    #[test]
    fn a_cli_keeps_its_own_model_and_never_gets_another_ones() {
        let mut cfg = BrainConfig::from_toml(
            "[provider]\ntype = \"cli\"\ntool = \"opencode\"\nmodel = \"zai/glm-5.4\"",
        )
        .unwrap();
        let saved = cfg.provider.clone();
        let env = |provider: &'static str| {
            move |key: &str| (key == "KITE_PROVIDER").then(|| provider.to_owned())
        };
        cfg.apply_env_overrides(&env("opencode")).unwrap();
        assert_eq!(cfg.provider, saved);
        cfg.apply_env_overrides(&env("codex")).unwrap();
        let codex = ProviderConfig::Cli {
            tool: CliTool::Codex,
            model: None,
        };
        assert_eq!(cfg.provider, codex);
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

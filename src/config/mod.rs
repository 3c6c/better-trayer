//! Configuration, `thm` theme loader, seen-app persistence, and atomic file writes.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::{AppKey, Visibility};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RGBA color with 8-bit channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parse `#RRGGBB` or `#RRGGBBAA` (leading `#` and surrounding whitespace allowed).
    #[must_use]
    pub fn from_hex(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
        if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        let a = if hex.len() == 8 {
            u8::from_str_radix(&hex[6..8], 16).ok()?
        } else {
            255
        };
        Some(Self { r, g, b, a })
    }
}

/// Resolved UI color palette matching the 11 `thm` design tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub border: Color,
    pub fg: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_bright: Color,
    pub on_accent: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            bg: Color::rgb(0x10, 0x10, 0x14),
            surface: Color::rgb(0x1b, 0x1b, 0x1e),
            border: Color::rgb(0x32, 0x32, 0x36),
            fg: Color::rgb(0xe6, 0xe6, 0xe6),
            muted: Color::rgb(0x70, 0x70, 0x72),
            accent: Color::rgb(0x3e, 0xa7, 0xd0),
            accent_bright: Color::rgb(0x6d, 0xb9, 0xd6),
            on_accent: Color::rgb(0x0a, 0x0b, 0x0f),
            green: Color::rgb(0x45, 0x99, 0x45),
            yellow: Color::rgb(0x99, 0x99, 0x45),
            red: Color::rgb(0xa8, 0x4f, 0x4f),
        }
    }
}

/// Bar presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarMode {
    #[default]
    Strip,
    Button,
}

/// Screen edge the tray bar attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    #[default]
    Top,
    Bottom,
}

/// Horizontal alignment along the bar edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    #[default]
    Right,
}

/// Tray bar layout and placement settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    pub mode: BarMode,
    pub edge: Edge,
    pub align: Align,
    pub monitor: String,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub icon_size: u32,
    pub strut: bool,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            mode: BarMode::Strip,
            edge: Edge::Top,
            align: Align::Right,
            monitor: "primary".to_owned(),
            height: 26,
            offset_x: 0,
            offset_y: 0,
            icon_size: 16,
            strut: false,
        }
    }
}

/// Overflow drawer grid and typography settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrawerConfig {
    pub grid_columns: u32,
    pub cell_size: u32,
    pub max_height: u32,
    pub font_family: String,
    pub font_size: f32,
}

impl Default for DrawerConfig {
    fn default() -> Self {
        Self {
            grid_columns: 4,
            cell_size: 36,
            max_height: 420,
            font_family: "sans-serif".to_owned(),
            font_size: 12.0,
        }
    }
}

/// Theme source and per-token hex overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colors_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_bright: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub green: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yellow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub red: Option<String>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            colors_file: default_thm_colors_path(),
            bg: None,
            surface: None,
            border: None,
            fg: None,
            muted: None,
            accent: None,
            accent_bright: None,
            on_accent: None,
            green: None,
            yellow: None,
            red: None,
        }
    }
}

impl ThemeConfig {
    /// Resolve effective palette: `config.toml` overrides > `colors_file` JSON > built-in defaults.
    #[must_use]
    pub fn resolve_palette(&self) -> Palette {
        let mut palette = Palette::default();
        let json_tokens = self.load_colors_json();
        let obj = json_tokens.as_ref();

        macro_rules! apply {
            ($($field:ident),+ $(,)?) => {
                $(apply_token(&mut palette.$field, stringify!($field), obj, self.$field.as_deref());)+
            };
        }
        apply!(
            bg,
            surface,
            border,
            fg,
            muted,
            accent,
            accent_bright,
            on_accent,
            green,
            yellow,
            red,
        );

        palette
    }

    fn load_colors_json(&self) -> Option<Map<String, Value>> {
        let raw_path = self.colors_file.as_deref()?;
        if raw_path.as_os_str().is_empty() {
            return None;
        }
        let path = expand_tilde(raw_path);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to read theme colors file");
                return None;
            }
        };
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => Some(map),
            Ok(_) => {
                tracing::warn!(path = %path.display(), "theme colors file is not a JSON object");
                None
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to parse theme colors JSON");
                None
            }
        }
    }
}

fn apply_token(
    slot: &mut Color,
    token: &str,
    json: Option<&Map<String, Value>>,
    override_hex: Option<&str>,
) {
    if let Some(val) = json.and_then(|m| m.get(token)) {
        if let Some(color) = val.as_str().and_then(Color::from_hex) {
            *slot = color;
        } else {
            tracing::warn!(token, value = %val, "ignoring invalid hex color in theme JSON");
        }
    }
    if let Some(raw) = override_hex {
        if let Some(color) = Color::from_hex(raw) {
            *slot = color;
        } else {
            tracing::warn!(token, value = raw, "ignoring invalid hex color override");
        }
    }
}

/// Global defaults for app placement.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfig {
    pub default_visibility: Visibility,
}

/// Per-application placement and optional launcher metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRule {
    pub id: AppKey,
    pub visibility: Visibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// Root configuration loaded from `config.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub bar: BarConfig,
    pub drawer: DrawerConfig,
    pub theme: ThemeConfig,
    pub apps: AppsConfig,
    #[serde(default, rename = "app", skip_serializing_if = "Vec::is_empty")]
    pub app: Vec<AppRule>,
}

impl Config {
    /// Clamp numeric settings to safe layout bounds and sanitize non-finite floats.
    pub fn clamp_bounds(&mut self) {
        self.bar.height = self.bar.height.clamp(16, 96);
        self.bar.offset_x = self.bar.offset_x.clamp(-4096, 4096);
        self.bar.offset_y = self.bar.offset_y.clamp(-4096, 4096);
        self.bar.icon_size = self.bar.icon_size.clamp(12, 64);
        self.drawer.grid_columns = self.drawer.grid_columns.clamp(1, 10);
        self.drawer.cell_size = self.drawer.cell_size.clamp(20, 96);
        self.drawer.max_height = self.drawer.max_height.clamp(160, 1200);
        self.drawer.font_size = if self.drawer.font_size.is_finite() {
            self.drawer.font_size.clamp(8.0, 24.0)
        } else {
            12.0
        };
    }

    fn load_if_exists(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let mut cfg: Self = toml::from_str(&raw)
                    .with_context(|| format!("failed to parse config {}", path.display()))?;
                cfg.clamp_bounds();
                Ok(Some(cfg))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => {
                Err(err).with_context(|| format!("failed to read config {}", path.display()))
            }
        }
    }

    /// Load config from `path`, returning clamped defaults if the file does not exist.
    ///
    /// # Errors
    /// Returns an error if the file exists but cannot be read or parsed as valid TOML.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if let Some(cfg) = Self::load_if_exists(path)? {
            return Ok(cfg);
        }
        let mut cfg = Self::default();
        cfg.clamp_bounds();
        Ok(cfg)
    }

    /// Load config from `path`, or write clamped defaults atomically if missing.
    ///
    /// # Errors
    /// Returns an error if reading, parsing, or creating the config file fails, or if a dangling
    /// symlink already occupies `path`.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if let Some(cfg) = Self::load_if_exists(path)? {
            return Ok(cfg);
        }
        if fs::symlink_metadata(path).is_ok() {
            bail!(
                "refusing to overwrite dangling symlink at {}",
                path.display()
            );
        }
        let mut cfg = Self::default();
        cfg.clamp_bounds();
        cfg.save_atomic(path)?;
        Ok(cfg)
    }

    /// Persist a clamped copy of this config atomically as pretty-printed TOML.
    ///
    /// # Errors
    /// Returns an error if serialization or atomic file replacement fails.
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let mut clamped = self.clone();
        clamped.clamp_bounds();
        let serialized = toml::to_string_pretty(&clamped)
            .with_context(|| format!("failed to serialize config for {}", path.display()))?;
        write_atomic(path, serialized.as_bytes())
    }

    /// Insert or replace an app rule matching `rule.id`.
    pub fn upsert_app_rule(&mut self, rule: AppRule) {
        if let Some(existing) = self.app.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule;
        } else {
            self.app.push(rule);
        }
    }

    /// Remove any app rule matching `id`.
    pub fn remove_app_rule(&mut self, id: &AppKey) {
        self.app.retain(|r| &r.id != id);
    }
}

/// Persisted record of a previously observed tray application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownAppRecord {
    pub id: AppKey,
    pub name: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub last_seen_unix: u64,
}

/// Store for `known_apps.toml` seen-application metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KnownAppsStore {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<KnownAppRecord>,
}

impl KnownAppsStore {
    /// Load seen-apps store from `path`, returning an empty store if missing.
    ///
    /// # Errors
    /// Returns an error if the file exists but cannot be read or parsed as TOML.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(raw) => toml::from_str(&raw)
                .with_context(|| format!("failed to parse known apps {}", path.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => {
                Err(err).with_context(|| format!("failed to read known apps {}", path.display()))
            }
        }
    }

    /// Persist seen-apps store atomically as pretty-printed TOML.
    ///
    /// # Errors
    /// Returns an error if serialization or atomic file replacement fails.
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let serialized = toml::to_string_pretty(self)
            .with_context(|| format!("failed to serialize known apps for {}", path.display()))?;
        write_atomic(path, serialized.as_bytes())
    }

    /// Upsert a seen-app record by `id`, preserving existing non-empty `name`, `argv`, and `icon`
    /// when the incoming record omits them.
    pub fn record(&mut self, mut rec: KnownAppRecord) {
        rec.icon = rec.icon.filter(|icon| !icon.trim().is_empty());
        if let Some(existing) = self.apps.iter_mut().find(|a| a.id == rec.id) {
            if !rec.name.trim().is_empty() {
                existing.name = rec.name;
            }
            if !rec.argv.is_empty() {
                existing.argv = rec.argv;
            }
            if rec.icon.is_some() {
                existing.icon = rec.icon;
            }
            existing.last_seen_unix = existing.last_seen_unix.max(rec.last_seen_unix);
        } else {
            self.apps.push(rec);
        }
    }
}

fn xdg_dir(env_var: &str, fallback_rel: &str) -> Option<PathBuf> {
    if let Some(val) = env::var_os(env_var) {
        let path = PathBuf::from(val);
        if path.is_absolute() {
            return Some(path);
        }
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(fallback_rel))
}

/// Default config path: `$XDG_CONFIG_HOME/better-trayer/config.toml` or `~/.config/better-trayer/config.toml`.
#[must_use]
pub fn default_config_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config")
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("better-trayer")
        .join("config.toml")
}

/// Default known-apps path: `$XDG_STATE_HOME/better-trayer/known_apps.toml` or `~/.local/state/better-trayer/known_apps.toml`.
#[must_use]
pub fn default_known_apps_path() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state")
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("better-trayer")
        .join("known_apps.toml")
}

/// Default `thm` colors path: `$XDG_STATE_HOME/thm/colors.json` or `~/.local/state/thm/colors.json`.
#[must_use]
pub fn default_thm_colors_path() -> Option<PathBuf> {
    xdg_dir("XDG_STATE_HOME", ".local/state").map(|base| base.join("thm").join("colors.json"))
}

/// Expand a leading `~` or `~/` using `$HOME`.
#[must_use]
pub fn expand_tilde(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

/// Atomically write `content` to `path` via a unique sibling temporary file, `sync_all`, and rename.
///
/// # Errors
/// Returns an error if `path` has no file name or any directory creation, write, sync, or rename fails.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let Some(file_name) = path.file_name() else {
        bail!(
            "cannot atomically write path without a file name: {}",
            path.display()
        );
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let mut created = None;
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut tmp_name = OsString::from(".");
        tmp_name.push(file_name);
        tmp_name.push(format!(".{}.{seq}.tmp", std::process::id()));
        let candidate = parent.join(tmp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to create temp file {}", candidate.display())
                });
            }
        }
    }
    let Some((tmp_path, mut file)) = created else {
        bail!(
            "failed to allocate unique temp file for {} after 64 attempts",
            path.display()
        );
    };

    let result = (|| -> Result<()> {
        file.write_all(content)
            .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temp file {}", tmp_path.display()))?;
        drop(file);
        fs::rename(&tmp_path, path).with_context(|| {
            format!(
                "failed to replace {} with {}",
                path.display(),
                tmp_path.display()
            )
        })?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;
    use crate::model::{AppKey, Visibility};

    #[test]
    fn config_round_trip_and_clamping() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        let mut cfg = Config::default();
        cfg.bar.icon_size = 999;
        cfg.drawer.grid_columns = 0;
        cfg.drawer.font_size = f32::NAN;
        cfg.upsert_app_rule(AppRule {
            id: AppKey::try_new("copyq").expect("valid key"),
            visibility: Visibility::Collapsed,
            name: Some("CopyQ".to_owned()),
            command: vec!["copyq".to_owned()],
            icon: Some("copyq".to_owned()),
        });

        cfg.save_atomic(&path).expect("save config");
        let loaded = Config::load_or_default(&path).expect("load config");

        assert_eq!(loaded.bar.icon_size, 64);
        assert_eq!(loaded.drawer.grid_columns, 1);
        assert!((loaded.drawer.font_size - 12.0).abs() < f32::EPSILON);
        assert_eq!(loaded.app.len(), 1);
        assert_eq!(loaded.app[0].id.as_str(), "copyq");
        assert_eq!(loaded.app[0].visibility, Visibility::Collapsed);

        let mut loaded = loaded;
        loaded.remove_app_rule(&AppKey::try_new("copyq").expect("valid key"));
        assert!(loaded.app.is_empty());

        let created_path = dir.path().join("created.toml");
        let created = Config::load_or_create(&created_path).expect("load_or_create");
        assert!(created_path.exists());
        assert_eq!(created.bar.height, 26);
    }

    #[test]
    fn theme_loads_thm_colors_json_with_override_precedence() {
        let dir = tempdir().expect("tempdir");
        let colors_path = dir.path().join("colors.json");
        fs::write(
            &colors_path,
            r##"{"bg":"#010203","accent":"#112233","fg":"#44556680"}"##,
        )
        .expect("write colors.json");

        let theme = ThemeConfig {
            colors_file: Some(colors_path),
            accent: Some("#aabbcc".to_owned()),
            ..ThemeConfig::default()
        };

        let palette = theme.resolve_palette();
        assert_eq!(palette.bg, Color::rgb(0x01, 0x02, 0x03));
        assert_eq!(palette.accent, Color::rgb(0xaa, 0xbb, 0xcc));
        assert_eq!(palette.fg, Color::rgba(0x44, 0x55, 0x66, 0x80));
        assert_eq!(palette.surface, Palette::default().surface);

        let corrupt_path = dir.path().join("corrupt.json");
        fs::write(&corrupt_path, "{not valid json").expect("write corrupt json");
        let fallback_theme = ThemeConfig {
            colors_file: Some(corrupt_path),
            red: Some("#ff0000".to_owned()),
            ..ThemeConfig::default()
        };
        let fallback = fallback_theme.resolve_palette();
        assert_eq!(fallback.bg, Palette::default().bg);
        assert_eq!(fallback.red, Color::rgb(0xff, 0x00, 0x00));
    }

    #[test]
    fn known_apps_store_round_trip_and_preserves_command_on_update() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("known_apps.toml");

        let mut store = KnownAppsStore::default();
        let key = AppKey::try_new("ktts").expect("valid key");
        store.record(KnownAppRecord {
            id: key.clone(),
            name: "Kokoro TTS".to_owned(),
            argv: vec!["ktts".to_owned(), "--tray".to_owned()],
            icon: Some("audio-speakers".to_owned()),
            last_seen_unix: 1000,
        });
        store.record(KnownAppRecord {
            id: key.clone(),
            name: "Kokoro TTS".to_owned(),
            argv: vec![],
            icon: None,
            last_seen_unix: 2000,
        });

        store.save_atomic(&path).expect("save known apps");
        let loaded = KnownAppsStore::load_or_default(&path).expect("load known apps");
        assert_eq!(loaded.apps.len(), 1);
        assert_eq!(loaded.apps[0].argv, vec!["ktts", "--tray"]);
        assert_eq!(loaded.apps[0].icon.as_deref(), Some("audio-speakers"));
        assert_eq!(loaded.apps[0].last_seen_unix, 2000);
    }

    #[test]
    fn app_key_serde_rejects_empty_or_punctuation_only() {
        let empty: Result<AppKey, _> = serde_json::from_str(r#""""#);
        assert!(empty.is_err());

        let punct: Result<AppKey, _> = serde_json::from_str(r#""!!!   ""#);
        assert!(punct.is_err());

        let bad_toml = r#"
[[app]]
id = "!!!"
visibility = "hidden"
"#;
        let parsed: Result<Config, _> = toml::from_str(bad_toml);
        assert!(parsed.is_err());

        let normalized: AppKey = serde_json::from_str(r#""  CopyQ! ""#).expect("valid key");
        assert_eq!(normalized.as_str(), "copyq");
    }

    #[test]
    fn write_atomic_replaces_existing_file_cleanly() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("config.toml");

        write_atomic(&path, b"first").expect("initial write");
        assert_eq!(fs::read(&path).expect("read first"), b"first");

        write_atomic(&path, b"second").expect("replacement write");
        assert_eq!(fs::read(&path).expect("read second"), b"second");

        let entries: Vec<_> = fs::read_dir(path.parent().expect("parent"))
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], "config.toml");
    }

    #[test]
    fn known_apps_record_ignores_empty_and_whitespace_icon() {
        let mut store = KnownAppsStore::default();
        let key_empty = AppKey::try_new("emptyicon").expect("valid key");
        store.record(KnownAppRecord {
            id: key_empty.clone(),
            name: "Empty Icon".to_owned(),
            argv: vec!["emptyicon".to_owned()],
            icon: Some("   ".to_owned()),
            last_seen_unix: 100,
        });
        assert_eq!(store.apps[0].icon, None);

        let key = AppKey::try_new("copyq").expect("valid key");
        store.record(KnownAppRecord {
            id: key.clone(),
            name: "CopyQ".to_owned(),
            argv: vec!["copyq".to_owned()],
            icon: Some("copyq".to_owned()),
            last_seen_unix: 500,
        });
        store.record(KnownAppRecord {
            id: key.clone(),
            name: "  ".to_owned(),
            argv: vec![],
            icon: Some(String::new()),
            last_seen_unix: 300,
        });
        store.record(KnownAppRecord {
            id: key.clone(),
            name: String::new(),
            argv: vec![],
            icon: Some(" \t ".to_owned()),
            last_seen_unix: 400,
        });

        let rec = store.apps.iter().find(|a| a.id == key).expect("copyq");
        assert_eq!(rec.name, "CopyQ");
        assert_eq!(rec.argv, vec!["copyq"]);
        assert_eq!(rec.icon.as_deref(), Some("copyq"));
        assert_eq!(rec.last_seen_unix, 500);
    }

    #[test]
    fn write_atomic_rejects_missing_file_name_and_retries_existing_tmp() {
        assert!(write_atomic(Path::new("."), b"x").is_err());
        assert!(write_atomic(Path::new("/"), b"x").is_err());

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let pid = std::process::id();
        let start = TMP_COUNTER.load(Ordering::Relaxed);

        let mut decoys = Vec::new();
        for seq in std::iter::once(0).chain(start..start + 16) {
            let decoy = dir.path().join(format!(".config.toml.{pid}.{seq}.tmp"));
            fs::write(&decoy, b"keep").expect("write decoy tmp");
            decoys.push(decoy);
        }

        write_atomic(&path, b"fresh").expect("write_atomic retries past collisions");
        assert_eq!(fs::read(&path).expect("read target"), b"fresh");
        for decoy in &decoys {
            assert_eq!(fs::read(decoy).expect("decoy preserved"), b"keep");
        }
    }

    #[test]
    fn config_load_propagates_malformed_toml_and_guards_dangling_symlink() {
        let dir = tempdir().expect("tempdir");

        let malformed = dir.path().join("bad.toml");
        fs::write(&malformed, "[bar\nheight = ???").expect("write malformed toml");
        assert!(Config::load_or_default(&malformed).is_err());

        #[cfg(unix)]
        {
            let link = dir.path().join("dangling.toml");
            let missing_target = dir.path().join("nonexistent-target.toml");
            std::os::unix::fs::symlink(&missing_target, &link).expect("create dangling symlink");

            assert!(Config::load_or_create(&link).is_err());
            assert!(
                fs::symlink_metadata(&link)
                    .expect("symlink metadata")
                    .file_type()
                    .is_symlink()
            );
            assert!(!missing_target.exists());
        }
    }

    #[test]
    fn color_from_hex_rejects_invalid_and_non_ascii() {
        assert_eq!(
            Color::from_hex(" #0a1B2c "),
            Some(Color::rgb(0x0a, 0x1b, 0x2c))
        );
        assert_eq!(
            Color::from_hex("0a1b2c80"),
            Some(Color::rgba(0x0a, 0x1b, 0x2c, 0x80))
        );
        for invalid in [
            "",
            "#",
            "#fff",
            "#1234567",
            "#123456789",
            "#zzzzzz",
            "#+12345",
            "#éééééé",
            "#🦀🦀",
        ] {
            assert_eq!(Color::from_hex(invalid), None, "should reject {invalid:?}");
        }
    }
}

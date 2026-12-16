use std::{env, fs, path::{Path, PathBuf}};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub theme: ThemeMode,
    pub launch_at_login: bool,
    pub minimize_to_tray: bool,
    pub show_system_notifications: bool,
    pub clipboard_history_enabled: bool,
    pub clipboard_capture_rich_text_enabled: bool,
    pub clipboard_capture_images_enabled: bool,
    pub clipboard_capture_files_enabled: bool,
    pub clipboard_template_variable_enabled: bool,
    pub input_expansion_enabled: bool,
    /// Aggregate bandwidth cap shared by concurrent downloads, in KiB/s; zero means unlimited.
    pub download_speed_limit_kib: u32,
    /// Number of parallel HTTP range workers per download (2, 4, 8, or 16).
    pub download_connections: u32,
    /// Maximum number of simultaneous download tasks managed by the GPUI queue.
    pub download_max_concurrent_tasks: u32,
    pub language: String,
    pub ocr_rotation: String,
    pub ocr_grayscale: bool,
    pub ocr_contrast: f32,
    pub ocr_upscale: f32,
    pub ocr_max_dimension: u32,
    pub ocr_binarize_threshold: Option<u8>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            theme: ThemeMode::Dark,
            launch_at_login: false,
            minimize_to_tray: true,
            show_system_notifications: true,
            clipboard_history_enabled: false,
            clipboard_capture_rich_text_enabled: false,
            clipboard_capture_images_enabled: false,
            clipboard_capture_files_enabled: false,
            clipboard_template_variable_enabled: false,
            input_expansion_enabled: false,
            download_speed_limit_kib: 0,
            download_connections: 4,
            download_max_concurrent_tasks: 3,
            language: "system".to_owned(),
            ocr_rotation: "none".to_owned(),
            ocr_grayscale: false,
            ocr_contrast: 12.0,
            ocr_upscale: 1.0,
            ocr_max_dimension: 4096,
            ocr_binarize_threshold: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn in_directory(directory: impl Into<PathBuf>) -> Self {
        Self { path: directory.into().join("config.json") }
    }

    pub fn platform_default() -> Result<Self> {
        let root = if cfg!(target_os = "windows") {
            env::var_os("APPDATA").map(PathBuf::from)
                .context("APPDATA is not available")?
                .join("NewTools3000")
        } else if cfg!(target_os = "macos") {
            env::var_os("HOME").map(PathBuf::from)
                .context("HOME is not available")?
                .join("Library").join("Application Support").join("NewTools3000")
        } else {
            let base = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
                .context("No user configuration directory is available")?;
            base.join("newtools3000")
        };
        Ok(Self::in_directory(root))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<AppConfig> {
        if !self.path.exists() {
            return Ok(AppConfig::default());
        }
        let contents = fs::read_to_string(&self.path)
            .with_context(|| format!("Unable to read {}", self.path.display()))?;
        let mut config: AppConfig = serde_json::from_str(&contents)
            .with_context(|| format!("Invalid configuration at {}", self.path.display()))?;
        if config.schema_version == 0 {
            config.schema_version = 1;
        }
        if !matches!(config.download_connections, 2 | 4 | 8 | 16) {
            config.download_connections = 4;
        }
        if !(1..=8).contains(&config.download_max_concurrent_tasks) {
            config.download_max_concurrent_tasks = 3;
        }
        if !matches!(config.ocr_rotation.as_str(), "none" | "clockwise90" | "halfturn" | "counterclockwise90") { config.ocr_rotation = "none".to_owned(); }
        if !config.ocr_contrast.is_finite() || !(-50.0..=100.0).contains(&config.ocr_contrast) { config.ocr_contrast = 12.0; }
        if !config.ocr_upscale.is_finite() || !(1.0..=2.5).contains(&config.ocr_upscale) { config.ocr_upscale = 1.0; }
        if !(1024..=8192).contains(&config.ocr_max_dimension) { config.ocr_max_dimension = 4096; }
        if config.ocr_binarize_threshold.is_some_and(|value| !(1..=254).contains(&value)) { config.ocr_binarize_threshold = None; }
        Ok(config)
    }

    pub fn save(&self, config: &AppConfig) -> Result<()> {
        let parent = self.path.parent().context("Configuration path has no parent")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("Unable to create {}", parent.display()))?;
        let mut normalized = config.clone();
        normalized.schema_version = 1;
        if !matches!(normalized.download_connections, 2 | 4 | 8 | 16) {
            normalized.download_connections = 4;
        }
        if !(1..=8).contains(&normalized.download_max_concurrent_tasks) {
            normalized.download_max_concurrent_tasks = 3;
        }
        if !matches!(normalized.ocr_rotation.as_str(), "none" | "clockwise90" | "halfturn" | "counterclockwise90") { normalized.ocr_rotation = "none".to_owned(); }
        if !normalized.ocr_contrast.is_finite() || !(-50.0..=100.0).contains(&normalized.ocr_contrast) { normalized.ocr_contrast = 12.0; }
        if !normalized.ocr_upscale.is_finite() || !(1.0..=2.5).contains(&normalized.ocr_upscale) { normalized.ocr_upscale = 1.0; }
        if !(1024..=8192).contains(&normalized.ocr_max_dimension) { normalized.ocr_max_dimension = 4096; }
        if normalized.ocr_binarize_threshold.is_some_and(|value| !(1..=254).contains(&value)) { normalized.ocr_binarize_threshold = None; }
        let contents = serde_json::to_vec_pretty(&normalized)?;
        let mut temporary = NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut temporary, &contents)?;
        temporary.persist(&self.path)
            .with_context(|| format!("Unable to replace {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_uses_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::in_directory(dir.path());
        let config = store.load().unwrap();
        assert_eq!(config, AppConfig::default());
        assert!(!config.clipboard_template_variable_enabled);
        assert!(!config.clipboard_capture_rich_text_enabled);
        assert!(!config.clipboard_capture_images_enabled);
        assert!(!config.clipboard_capture_files_enabled);
        assert!(!config.input_expansion_enabled);
        assert_eq!(config.download_speed_limit_kib, 0);
        assert_eq!(config.download_connections, 4);
        assert_eq!(config.download_max_concurrent_tasks, 3);
    }

    #[test]
    fn legacy_config_defaults_new_clipboard_permissions_to_disabled() {
        let config: AppConfig = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert!(!config.clipboard_capture_rich_text_enabled);
        assert!(!config.clipboard_capture_images_enabled);
        assert!(!config.clipboard_capture_files_enabled);
        assert!(!config.clipboard_history_enabled);
    }

    #[test]
    fn invalid_download_connection_setting_uses_safe_default() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::in_directory(dir.path());
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(store.path(), r#"{"schema_version":1,"download_connections":99,"download_max_concurrent_tasks":99}"#).unwrap();
        assert_eq!(store.load().unwrap().download_connections, 4);
        assert_eq!(store.load().unwrap().download_max_concurrent_tasks, 3);
    }

    #[test]
    fn ocr_settings_round_trip_and_legacy_defaults() {
        let legacy: AppConfig = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert_eq!(legacy.ocr_rotation, "none");
        assert!(!legacy.ocr_grayscale);
        assert_eq!(legacy.ocr_contrast, 12.0);
        assert_eq!(legacy.ocr_upscale, 1.0);
        assert_eq!(legacy.ocr_max_dimension, 4096);
        assert_eq!(legacy.ocr_binarize_threshold, None);

        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::in_directory(dir.path());
        let config = AppConfig {
            ocr_rotation: "clockwise90".into(),
            ocr_grayscale: true,
            ocr_contrast: 25.0,
            ocr_upscale: 1.5,
            ocr_max_dimension: 6144,
            ocr_binarize_threshold: Some(190),
            ..Default::default()
        };
        store.save(&config).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.ocr_rotation, "clockwise90");
        assert!(loaded.ocr_grayscale);
        assert_eq!(loaded.ocr_contrast, 25.0);
        assert_eq!(loaded.ocr_upscale, 1.5);
        assert_eq!(loaded.ocr_max_dimension, 6144);
        assert_eq!(loaded.ocr_binarize_threshold, Some(190));
    }

    #[test]
    fn invalid_ocr_preferences_are_normalized_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::in_directory(dir.path());
        fs::write(store.path(), r#"{"schema_version":1,"ocr_rotation":"sideways","ocr_contrast":999.0,"ocr_upscale":9.0,"ocr_max_dimension":1,"ocr_binarize_threshold":255}"#).unwrap();
        let config = store.load().unwrap();
        assert_eq!(config.ocr_rotation, "none");
        assert_eq!(config.ocr_contrast, 12.0);
        assert_eq!(config.ocr_upscale, 1.0);
        assert_eq!(config.ocr_max_dimension, 4096);
        assert_eq!(config.ocr_binarize_threshold, None);
    }

    #[test]
    fn config_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::in_directory(dir.path());
        let config = AppConfig { launch_at_login: true, clipboard_template_variable_enabled: true, clipboard_capture_rich_text_enabled: true, clipboard_capture_images_enabled: true, clipboard_capture_files_enabled: true, input_expansion_enabled: true, download_speed_limit_kib: 2048, download_connections: 8, download_max_concurrent_tasks: 5, language: "zh-CN".into(), ..Default::default() };
        store.save(&config).unwrap();
        assert!(store.load().unwrap().launch_at_login);
        assert_eq!(store.load().unwrap().language, "zh-CN");
        assert_eq!(store.load().unwrap().download_speed_limit_kib, 2048);
        assert_eq!(store.load().unwrap().download_connections, 8);
        assert_eq!(store.load().unwrap().download_max_concurrent_tasks, 5);
        assert!(store.load().unwrap().clipboard_template_variable_enabled);
        assert!(store.load().unwrap().clipboard_capture_rich_text_enabled);
        assert!(store.load().unwrap().clipboard_capture_images_enabled);
        assert!(store.load().unwrap().clipboard_capture_files_enabled);
        assert!(store.load().unwrap().input_expansion_enabled);
        assert_eq!(store.load().unwrap().download_speed_limit_kib, 2048);
    }
}


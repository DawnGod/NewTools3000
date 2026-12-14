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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub theme: ThemeMode,
    pub launch_at_login: bool,
    pub minimize_to_tray: bool,
    pub show_system_notifications: bool,
    pub language: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            theme: ThemeMode::Dark,
            launch_at_login: false,
            minimize_to_tray: true,
            show_system_notifications: true,
            language: "system".to_owned(),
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
        Ok(config)
    }

    pub fn save(&self, config: &AppConfig) -> Result<()> {
        let parent = self.path.parent().context("Configuration path has no parent")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("Unable to create {}", parent.display()))?;
        let mut normalized = config.clone();
        normalized.schema_version = 1;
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
    }

    #[test]
    fn config_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::in_directory(dir.path());
        let config = AppConfig { launch_at_login: true, language: "zh-CN".into(), ..Default::default() };
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap().launch_at_login, true);
        assert_eq!(store.load().unwrap().language, "zh-CN");
    }
}

impl PartialEq for AppConfig {
    fn eq(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version
            && self.theme == other.theme
            && self.launch_at_login == other.launch_at_login
            && self.minimize_to_tray == other.minimize_to_tray
            && self.show_system_notifications == other.show_system_notifications
            && self.language == other.language
    }
}

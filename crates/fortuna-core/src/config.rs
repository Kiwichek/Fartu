use crate::error::{FortunaError, Result};
use crate::types::{HashAlgorithm, PartitionScheme, TargetFs, WriteMode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub language: String,
    pub last_image: Option<PathBuf>,
    pub last_device_id: Option<String>,
    pub mode: WriteMode,
    pub scheme: PartitionScheme,
    pub fs: TargetFs,
    pub hash: HashAlgorithm,
    pub verify: bool,
    pub wim_split: bool,
    pub show_internal: bool,
    pub check_updates: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: "ru".to_string(),
            last_image: None,
            last_device_id: None,
            mode: WriteMode::Iso,
            scheme: PartitionScheme::Mbr,
            fs: TargetFs::Fat32,
            hash: HashAlgorithm::Sha256,
            verify: true,
            wim_split: true,
            show_internal: false,
            check_updates: true,
        }
    }
}

/// Portable-приложение: файл настроек лежит рядом с исполняемым файлом.
pub fn config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("fortuna.toml")
}

pub fn load() -> Result<AppSettings> {
    let path = config_path();
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|err| FortunaError::Config(format!("{}: {err}", path.display())))?;
    toml::from_str(&text)
        .map_err(|err| FortunaError::Config(format!("{}: {err}", path.display())))
}

pub fn save(settings: &AppSettings) -> Result<()> {
    let path = config_path();
    let text = toml::to_string_pretty(settings)
        .map_err(|err| FortunaError::Config(err.to_string()))?;
    std::fs::write(&path, text)
        .map_err(|err| FortunaError::Config(format!("{}: {err}", path.display())))
}

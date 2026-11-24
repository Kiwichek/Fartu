use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// Режим записи: копирование содержимого ISO с созданием разметки, или побайтовая запись.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteMode {
    Iso,
    Dd,
}

impl Default for WriteMode {
    fn default() -> Self {
        Self::Iso
    }
}

impl fmt::Display for WriteMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Iso => "ISO",
            Self::Dd => "DD",
        })
    }
}

/// Схема разделов загрузочной флешки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartitionScheme {
    /// BIOS / UEFI-CSM, активный раздел, загрузочный код в MBR.
    Mbr,
    /// Современный UEFI, ESP-раздел.
    Gpt,
}

impl Default for PartitionScheme {
    fn default() -> Self {
        Self::Mbr
    }
}

impl fmt::Display for PartitionScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mbr => "MBR (BIOS/UEFI-CSM)",
            Self::Gpt => "GPT (UEFI)",
        })
    }
}

/// Файловая система целевого раздела.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetFs {
    Fat32,
    ExFat,
    Ntfs,
}

impl Default for TargetFs {
    fn default() -> Self {
        Self::Fat32
    }
}

impl fmt::Display for TargetFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Fat32 => "FAT32",
            Self::ExFat => "exFAT",
            Self::Ntfs => "NTFS",
        })
    }
}

/// Алгоритм хэширования образа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HashAlgorithm {
    Sha256,
    Md5,
    None,
}

impl Default for HashAlgorithm {
    fn default() -> Self {
        Self::Sha256
    }
}

impl fmt::Display for HashAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sha256 => "SHA-256",
            Self::Md5 => "MD5",
            Self::None => "нет",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageKind {
    WindowsIso,
    LinuxIso,
    RawImage,
    Unknown,
}

impl fmt::Display for ImageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WindowsIso => "Windows ISO",
            Self::LinuxIso => "Linux ISO",
            Self::RawImage => "RAW-образ (DD)",
            Self::Unknown => "неизвестный образ",
        })
    }
}

/// Информация о выбранном образе, заполняется автоопределением.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageInfo {
    pub path: PathBuf,
    pub size: u64,
    pub kind: ImageKind,
    pub label: Option<String>,
    pub wim_size: Option<u64>,
    pub bios_boot: bool,
    pub uefi_boot: bool,
    pub notes: Vec<String>,
}

impl ImageInfo {
    /// Windows-образ с install.wim больше 4 ГБ требует разбиения на .swm для FAT32.
    pub fn wim_needs_split(&self) -> bool {
        self.wim_size.is_some_and(|size| size > 4 * 1024 * 1024 * 1024)
    }
}

/// Физическое устройство, доступное для записи.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub removable: bool,
    pub bus: String,
}

impl fmt::Display for DeviceInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} — {} ({})",
            self.name,
            format_size(self.size),
            self.bus
        )
    }
}

/// Настройки операции записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteOptions {
    pub mode: WriteMode,
    pub scheme: PartitionScheme,
    pub fs: TargetFs,
    pub hash: HashAlgorithm,
    pub verify: bool,
    pub wim_split: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            mode: WriteMode::Iso,
            scheme: PartitionScheme::Mbr,
            fs: TargetFs::Fat32,
            hash: HashAlgorithm::Sha256,
            verify: true,
            wim_split: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStage {
    Preparing,
    Writing,
    Verifying,
    Finalizing,
}

impl fmt::Display for WriteStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Preparing => "подготовка",
            Self::Writing => "запись",
            Self::Verifying => "проверка",
            Self::Finalizing => "завершение",
        })
    }
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub stage: WriteStage,
    pub written: u64,
    pub total: u64,
    pub bytes_per_sec: f64,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            self.written as f32 / self.total as f32
        }
    }
}

#[derive(Debug, Clone)]
pub struct WriteReport {
    pub bytes: u64,
    pub elapsed: Duration,
    pub average_speed: f64,
    pub hash: Option<String>,
    pub verified: bool,
}

/// События движка, которые получает UI / CLI.
#[derive(Debug, Clone)]
pub enum WriteEvent {
    Progress(Progress),
    Message(String),
    Finished(WriteReport),
    Failed(String),
    Cancelled,
}

/// Человекочитаемый размер.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

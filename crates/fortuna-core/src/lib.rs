//! Ядро Fortuna: типы, движок записи, настройки.
//! Не зависит ни от GUI, ни от конкретной ОС.

mod config;
mod error;
mod types;
#[cfg(windows)]
mod windows_queue;
mod writer;

pub use config::{AppSettings, config_path, load as load_settings, save as save_settings};
pub use error::{FortunaError, Result};
pub use types::{
    DeviceInfo, HashAlgorithm, ImageInfo, ImageKind, PartitionScheme, Progress, TargetFs,
    WriteEvent, WriteMode, WriteOptions, WriteReport, WriteStage, WriteTimings, format_size,
};
pub use writer::{write_dd, write_dd_to_path, write_report};

pub use writer::{
    hash_file, is_windows_physical_disk, open_image, open_write_target, write_dd_to_path_bounded,
    write_dd_to_path_with_queue,
};

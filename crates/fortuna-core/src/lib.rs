//! Ядро Fortuna: типы, движок записи, настройки.
//! Не зависит ни от GUI, ни от конкретной ОС.

mod config;
mod error;
mod types;
mod writer;

pub use config::{config_path, load as load_settings, save as save_settings, AppSettings};
pub use error::{FortunaError, Result};
pub use types::{
    format_size, DeviceInfo, HashAlgorithm, ImageInfo, ImageKind, PartitionScheme, Progress,
    TargetFs, WriteEvent, WriteMode, WriteOptions, WriteReport, WriteStage,
};
pub use writer::{write_dd, write_dd_to_path, write_iso_stub, write_report};

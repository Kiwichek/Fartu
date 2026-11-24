//! Единая точка входа для записи: DD или ISO в зависимости от настроек.

use fortuna_core::{write_dd_to_path, Result, WriteEvent, WriteMode, WriteOptions, WriteReport};
use std::ops::ControlFlow;
use std::path::Path;

pub fn write_image(
    image: &Path,
    device: &Path,
    device_size: u64,
    options: &WriteOptions,
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    match options.mode {
        WriteMode::Dd => write_dd_to_path(image, device, options, on_event),
        WriteMode::Iso => fortuna_boot::write_iso(image, device, device_size, options, on_event),
    }
}

//! Единая точка входа для записи: DD или ISO в зависимости от настроек.

use fortuna_core::{
    Result, WriteEvent, WriteMode, WriteOptions, WriteReport, write_dd_to_path_bounded,
};
use std::ops::ControlFlow;
use std::path::Path;

pub fn write_image(
    image: &Path,
    device: &Path,
    device_size: u64,
    options: &WriteOptions,
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    let _volumes = fortuna_device::lock_target(device, device_size)?;
    match options.mode {
        WriteMode::Dd => {
            write_dd_to_path_bounded(image, device, Some(device_size), options, on_event)
        }
        WriteMode::Iso => fortuna_boot::write_iso(image, device, device_size, options, on_event),
    }
}

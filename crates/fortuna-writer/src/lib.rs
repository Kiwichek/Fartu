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
    mut on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    let volumes = fortuna_device::lock_target(device, device_size)?;
    let mut progress = |event| match event {
        WriteEvent::Finished(_) => ControlFlow::Continue(()),
        event => on_event(event),
    };
    let result = match options.mode {
        WriteMode::Dd => {
            write_dd_to_path_bounded(image, device, Some(device_size), options, &mut progress)
        }
        WriteMode::Iso => {
            fortuna_boot::write_iso(image, device, device_size, options, &mut progress)
        }
    };
    drop(volumes);
    let report = result?;
    if let Err(error) = fortuna_device::refresh_target(device) {
        let _ = on_event(WriteEvent::Message(format!(
            "Данные записаны. Windows не обновила список разделов: {error}"
        )));
    }
    let _ = on_event(WriteEvent::Finished(report.clone()));
    Ok(report)
}

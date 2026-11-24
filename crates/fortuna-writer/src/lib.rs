//! Единая точка входа для записи: DD или ISO в зависимости от настроек.

use fortuna_core::{
    FortunaError, Result, WriteEvent, WriteMode, WriteOptions, WriteReport,
    write_dd_to_path_with_queue,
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
    write_image_with_dd_queue(image, device, device_size, options, None, on_event)
}

pub fn write_image_with_dd_queue(
    image: &Path,
    device: &Path,
    device_size: u64,
    options: &WriteOptions,
    dd_queue_depth: Option<u8>,
    mut on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    if dd_queue_depth.is_some() && options.mode != WriteMode::Dd {
        return Err(FortunaError::InvalidImage(
            "очередь записи доступна только в DD-режиме".into(),
        ));
    }
    let volumes = fortuna_device::lock_target(device, device_size)?;
    let mut progress = |event| match event {
        WriteEvent::Finished(_) => ControlFlow::Continue(()),
        event => on_event(event),
    };
    let result = match options.mode {
        WriteMode::Dd => write_dd_to_path_with_queue(
            image,
            device,
            Some(device_size),
            options,
            dd_queue_depth,
            &mut progress,
        ),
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

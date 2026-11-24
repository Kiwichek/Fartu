//! Разбиение WIM штатными инструментами с подготовкой до записи на диск.

use crate::send;
use fortuna_core::{FortunaError, Result, WriteEvent};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct SplitImage {
    _directory: tempfile::TempDir,
    pub parts: Vec<(String, PathBuf, u64)>,
}

#[cfg(windows)]
fn split_command(source: &Path, output: &Path) -> Command {
    use std::os::windows::process::CommandExt;

    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(PathBuf::from(system_root).join("System32/dism.exe"));
    command.creation_flags(0x0800_0000).arg("/Split-Image");
    for (option, path) in [("/ImageFile:", source), ("/SWMFile:", output)] {
        let mut arg = std::ffi::OsString::from(option);
        arg.push(path);
        command.arg(arg);
    }
    command.arg("/FileSize:3800");
    command
}

#[cfg(not(windows))]
fn split_command(source: &Path, output: &Path) -> Command {
    let mut command = Command::new("/usr/bin/wimlib-imagex");
    command.arg("split").arg(source).arg(output).arg("3800");
    command
}

pub fn split(
    iso: &mut impl Read,
    size: u64,
    on_event: &mut impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<SplitImage> {
    send(
        on_event,
        WriteEvent::Message("Подготовка install.wim для разбиения".into()),
    )?;
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("install.wim");
    let output = directory.path().join("install.swm");
    let mut extracted = File::create(&source)?;
    let mut buffer = vec![0; 1024 * 1024];
    let mut remaining = size;
    let mut last_emit = Instant::now();
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        iso.read_exact(&mut buffer[..count])?;
        extracted.write_all(&buffer[..count])?;
        remaining -= count as u64;
        if last_emit.elapsed() >= Duration::from_millis(100) || remaining == 0 {
            send(
                on_event,
                WriteEvent::Progress(fortuna_core::Progress {
                    stage: fortuna_core::WriteStage::Preparing,
                    written: size - remaining,
                    total: size,
                    bytes_per_sec: 0.0,
                }),
            )?;
            last_emit = Instant::now();
        }
    }
    drop(extracted);
    send(
        on_event,
        WriteEvent::Message("Разбиение install.wim".into()),
    )?;
    let mut child = split_command(&source, &output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            FortunaError::InvalidImage(format!("не запустился инструмент разбиения WIM: {error}"))
        })?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => {
                return Err(FortunaError::InvalidImage(format!(
                    "ошибка разбиения WIM: {status}"
                )));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
        if on_event(WriteEvent::Progress(fortuna_core::Progress {
            stage: fortuna_core::WriteStage::Preparing,
            written: 0,
            total: 0,
            bytes_per_sec: 0.0,
        }))
        .is_break()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(FortunaError::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    let mut parts = Vec::new();
    for entry in fs::read_dir(directory.path())? {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("swm"))
        {
            let size = entry.metadata()?.len();
            let name = entry.file_name();
            if size == 0 || size > u32::MAX as u64 || !entry.file_type()?.is_file() {
                return Err(FortunaError::InvalidImage(
                    "инструмент вернул недопустимую часть SWM".into(),
                ));
            }
            parts.push((
                format!("sources/{}", name.to_string_lossy()),
                entry.path(),
                size,
            ));
        }
    }
    if !parts.iter().any(|(_, path, _)| path == &output) {
        return Err(FortunaError::InvalidImage(
            "инструмент не создал install.swm".into(),
        ));
    }
    Ok(SplitImage {
        _directory: directory,
        parts,
    })
}

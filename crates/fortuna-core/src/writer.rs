//! Движок записи. Пока реализован DD-режим; ISO-режим — этап 4.

use crate::error::{FortunaError, Result};
use crate::types::{HashAlgorithm, Progress, WriteEvent, WriteOptions, WriteReport, WriteStage};
use md5::{Digest, Md5};
use sha2::Sha256;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

/// Размер блока записи. Достаточно крупный, чтобы не дёргать диск по мелочи,
/// и достаточно мелкий, чтобы прогресс обновлялся плавно.
const CHUNK: usize = 2 * 1024 * 1024;

enum Hasher {
    Sha256(Sha256),
    Md5(Md5),
    None,
}

impl Hasher {
    fn new(algorithm: HashAlgorithm) -> Self {
        match algorithm {
            HashAlgorithm::Sha256 => Self::Sha256(Sha256::new()),
            HashAlgorithm::Md5 => Self::Md5(Md5::new()),
            HashAlgorithm::None => Self::None,
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(data),
            Self::Md5(hasher) => hasher.update(data),
            Self::None => {}
        }
    }

    fn finish(self) -> Option<String> {
        match self {
            Self::Sha256(hasher) => Some(hex(&hasher.finalize())),
            Self::Md5(hasher) => Some(hex(&hasher.finalize())),
            Self::None => None,
        }
    }
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let mut result = String::with_capacity(bytes.as_ref().len() * 2);
    for byte in bytes.as_ref() {
        result.push_str(&format!("{byte:02x}"));
    }
    result
}

fn send(
    callback: &mut impl FnMut(WriteEvent) -> ControlFlow<()>,
    event: WriteEvent,
) -> Result<()> {
    if callback(event).is_break() {
        Err(FortunaError::Cancelled)
    } else {
        Ok(())
    }
}

fn read_full<R: Read>(reader: &mut R, buffer: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = reader.read(&mut buffer[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

pub fn write_report(
    bytes: u64,
    elapsed: Duration,
    hash: Option<String>,
    verified: bool,
) -> WriteReport {
    WriteReport {
        bytes,
        average_speed: bytes as f64 / elapsed.as_secs_f64().max(1e-6),
        elapsed,
        hash,
        verified,
    }
}

/// Побайтовая запись образа на устройство или в файл.
///
/// source и target должны поддерживать `Seek`: после записи при включённой
/// верификации оба указателя возвращаются в начало и данные сравниваются.
pub fn write_dd<S, T>(
    source: &mut S,
    target: &mut T,
    total: u64,
    options: &WriteOptions,
    mut on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport>
where
    S: Read + Seek,
    T: Read + Write + Seek,
{
    if total == 0 {
        return Err(FortunaError::InvalidImage(
            "образ имеет нулевой размер".to_string(),
        ));
    }

    let started = Instant::now();
    send(
        &mut on_event,
        WriteEvent::Message(format!("Запись DD-образа, {} байт", total)),
    )?;
    source.seek(SeekFrom::Start(0))?;
    target.seek(SeekFrom::Start(0))?;

    let mut hasher = Hasher::new(options.hash);
    let mut buffer = vec![0u8; CHUNK];
    let mut written = 0u64;
    let mut last_emit = Instant::now();

    while written < total {
        let want = CHUNK.min((total - written) as usize);
        let read = read_full(source, &mut buffer[..want])?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        written += read as u64;

        if last_emit.elapsed() >= Duration::from_millis(100) || written == total {
            let speed = written as f64 / started.elapsed().as_secs_f64().max(1e-6);
            send(
                &mut on_event,
                WriteEvent::Progress(Progress {
                    stage: WriteStage::Writing,
                    written,
                    total,
                    bytes_per_sec: speed,
                }),
            )?;
            last_emit = Instant::now();
        }
    }

    if written != total {
        return Err(FortunaError::InvalidImage(format!(
            "образ оборвался: прочитано {written} из {total} байт"
        )));
    }
    target.flush()?;
    let hash = hasher.finish();

    let mut verified = false;
    if options.verify {
        send(
            &mut on_event,
            WriteEvent::Message("Проверка записанных данных".to_string()),
        )?;
        source.seek(SeekFrom::Start(0))?;
        target.seek(SeekFrom::Start(0))?;
        let mut from_source = vec![0u8; CHUNK];
        let mut from_target = vec![0u8; CHUNK];
        let mut position = 0u64;

        while position < total {
            let want = CHUNK.min((total - position) as usize);
            let a = read_full(source, &mut from_source[..want])?;
            let b = read_full(target, &mut from_target[..want])?;
            if a != b || from_source[..a] != from_target[..b] {
                return Err(FortunaError::InvalidImage(format!(
                    "несовпадение данных на смещении {position}"
                )));
            }
            if a == 0 {
                break;
            }
            position += a as u64;
            if position % (8 * CHUNK as u64) == 0 || position == total {
                send(
                    &mut on_event,
                    WriteEvent::Progress(Progress {
                        stage: WriteStage::Verifying,
                        written: position,
                        total,
                        bytes_per_sec: position as f64
                            / started.elapsed().as_secs_f64().max(1e-6),
                    }),
                )?;
            }
        }
        verified = true;
    }

    let report = write_report(written, started.elapsed(), hash, verified);
    send(&mut on_event, WriteEvent::Finished(report.clone()))?;
    Ok(report)
}

/// Удобная обёртка: образ → файл/устройство по путям.
pub fn write_dd_to_path(
    source: &Path,
    target: &Path,
    options: &WriteOptions,
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    let mut source_file = File::open(source)?;
    let total = source_file.metadata()?.len();
    let mut target_file = OpenOptions::new().read(true).write(true).open(target)?;
    write_dd(
        &mut source_file,
        &mut target_file,
        total,
        options,
        on_event,
    )
}

/// Заглушка ISO-режима до этапа 4 (разметка, ФС, загрузчики, .swm).
pub fn write_iso_stub() -> FortunaError {
    FortunaError::NotImplemented("ISO-запись появится в этапе 4")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_data() -> Vec<u8> {
        (0..300_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn dd_writes_hashes_and_verifies() {
        let data = sample_data();
        let mut source = Cursor::new(data.clone());
        let mut target = Cursor::new(vec![0u8; data.len()]);
        let options = WriteOptions {
            hash: HashAlgorithm::Sha256,
            verify: true,
            ..WriteOptions::default()
        };
        let mut events = Vec::new();
        let report = write_dd(
            &mut source,
            &mut target,
            data.len() as u64,
            &options,
            |event| {
                events.push(event);
                ControlFlow::Continue(())
            },
        )
        .unwrap();

        assert_eq!(target.into_inner(), data);
        assert!(report.verified);
        assert!(report.hash.is_some_and(|hash| hash.len() == 64));
        assert!(matches!(events.last(), Some(WriteEvent::Finished(_))));
    }

    #[test]
    fn dd_honours_cancellation() {
        let data = sample_data();
        let mut source = Cursor::new(data.clone());
        let mut target = Cursor::new(vec![0u8; data.len()]);
        let result = write_dd(
            &mut source,
            &mut target,
            data.len() as u64,
            &WriteOptions::default(),
            |event| {
                if matches!(event, WriteEvent::Progress(_)) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );
        assert!(matches!(result, Err(FortunaError::Cancelled)));
    }

    struct CorruptingTarget {
        inner: Cursor<Vec<u8>>,
        corrupted: bool,
    }

    impl Write for CorruptingTarget {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let position = self.inner.position() as usize;
            let written = self.inner.write(buf)?;
            if !self.corrupted && written > 0 {
                self.inner.get_mut()[position] ^= 0xff;
                self.corrupted = true;
            }
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }

    impl Read for CorruptingTarget {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl Seek for CorruptingTarget {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(position)
        }
    }

    #[test]
    fn dd_detects_corrupted_target() {
        let data = sample_data();
        let mut source = Cursor::new(data.clone());
        let mut target = CorruptingTarget {
            inner: Cursor::new(vec![0u8; data.len()]),
            corrupted: false,
        };
        let options = WriteOptions {
            verify: true,
            ..WriteOptions::default()
        };
        let result = write_dd(
            &mut source,
            &mut target,
            data.len() as u64,
            &options,
            |_| ControlFlow::Continue(()),
        );
        assert!(matches!(result, Err(FortunaError::InvalidImage(_))));
    }
}

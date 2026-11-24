//! Движок побайтовой записи DD и общие операции с файлами.

use crate::error::{FortunaError, Result};
use crate::types::{
    HashAlgorithm, Progress, WriteEvent, WriteOptions, WriteReport, WriteStage, WriteTimings,
};
use md5::{Digest, Md5};
use sha2::Sha256;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

pub fn open_image(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ
    }
    Ok(options.open(path)?)
}

pub fn is_windows_physical_disk(path: &Path) -> bool {
    cfg!(windows)
        && path.to_str().is_some_and(|path| {
            path.to_ascii_lowercase()
                .strip_prefix(r"\\.\physicaldrive")
                .is_some_and(|index| index.parse::<u32>().is_ok())
        })
}

pub fn open_write_target(path: &Path, source: &File, expected_size: Option<u64>) -> Result<File> {
    open_target_with_options(path, source, expected_size, OpenOptions::new())
}

fn open_target_with_options(
    path: &Path,
    source: &File,
    expected_size: Option<u64>,
    mut options: OpenOptions,
) -> Result<File> {
    options.read(true).write(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::{fs::FileTypeExt, fs::OpenOptionsExt};
        if std::fs::metadata(path)?.file_type().is_block_device() {
            options.custom_flags(libc::O_EXCL);
        }
    }
    let target = options.open(path)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::{fs::FileTypeExt, io::AsRawFd};
        if target.metadata()?.file_type().is_block_device() {
            let mut sector_size = 0i32;
            // BLKSSZGET writes the logical sector size to this integer.
            if unsafe { libc::ioctl(target.as_raw_fd(), 0x1268, &mut sector_size) } == -1 {
                return Err(std::io::Error::last_os_error().into());
            }
            if sector_size != 512 {
                return Err(FortunaError::NotImplemented(
                    "логический сектор диска должен быть 512 байт",
                ));
            }
            let capacity = (&target).seek(SeekFrom::End(0))?;
            if expected_size.is_some_and(|size| size != capacity) {
                return Err(FortunaError::DeviceNotFound(path.display().to_string()));
            }
        }
    }
    let _ = expected_size;
    if !is_windows_physical_disk(path) {
        check_distinct_files(source, &target)?;
    }
    Ok(target)
}

fn check_distinct_files(source: &File, target: &File) -> Result<()> {
    if same_file::Handle::from_file(source.try_clone()?)?
        == same_file::Handle::from_file(target.try_clone()?)?
    {
        return Err(FortunaError::InvalidImage(
            "образ и цель указывают на один файл".into(),
        ));
    }
    Ok(())
}

pub fn hash_file(
    file: &mut File,
    algorithm: HashAlgorithm,
    callback: &mut impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<Option<String>> {
    if algorithm == HashAlgorithm::None {
        return Ok(None);
    }
    let position = file.stream_position()?;
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Hasher::new(algorithm);
    let total = file.metadata()?.len();
    let mut buffer = vec![0; CHUNK];
    let mut written = 0;
    let mut last_emit = Instant::now();
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        written += count as u64;
        // Большой образ давал бы тысячи событий и столько же repaint в GUI.
        if last_emit.elapsed() >= Duration::from_millis(100) {
            send(
                callback,
                WriteEvent::Progress(Progress {
                    stage: crate::types::WriteStage::Preparing,
                    written,
                    total,
                    bytes_per_sec: 0.0,
                }),
            )?;
            last_emit = Instant::now();
        }
    }
    send(
        callback,
        WriteEvent::Progress(Progress {
            stage: crate::types::WriteStage::Preparing,
            written,
            total,
            bytes_per_sec: 0.0,
        }),
    )?;
    let hash = hasher.finish();
    file.seek(SeekFrom::Start(position))?;
    Ok(hash)
}

// Ограничивает объём одного чтения или записи.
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
            Self::Sha256(hasher) => Some(hex(hasher.finalize())),
            Self::Md5(hasher) => Some(hex(hasher.finalize())),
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

fn send(callback: &mut impl FnMut(WriteEvent) -> ControlFlow<()>, event: WriteEvent) -> Result<()> {
    if callback(event).is_break() {
        Err(FortunaError::Cancelled)
    } else {
        Ok(())
    }
}

fn read_full<R: Read + ?Sized>(reader: &mut R, buffer: &mut [u8]) -> Result<usize> {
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
        timings: WriteTimings::default(),
        bytes,
        average_speed: bytes as f64 / elapsed.as_secs_f64().max(1e-6),
        elapsed,
        hash,
        verified,
    }
}

pub(crate) trait DdSink {
    fn reader(&mut self) -> &mut dyn Read;
    fn rewind(&mut self) -> std::io::Result<()>;
    /// Return the bytes completed since the previous call.
    fn submit(&mut self, data: &[u8]) -> std::io::Result<u64>;
    fn drain(&mut self) -> std::io::Result<u64> {
        Ok(0)
    }
    fn sync(&mut self) -> std::io::Result<()>;
}

struct SyncDd<T, F> {
    file: T,
    sync_file: F,
}

impl<T: Read + Write + Seek, F: Fn(&T) -> std::io::Result<()>> DdSink for SyncDd<T, F> {
    fn reader(&mut self) -> &mut dyn Read {
        &mut self.file
    }

    fn rewind(&mut self) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        Ok(())
    }

    fn submit(&mut self, data: &[u8]) -> std::io::Result<u64> {
        self.file.write_all(data)?;
        Ok(data.len() as u64)
    }

    fn sync(&mut self) -> std::io::Result<()> {
        self.file.flush()?;
        (self.sync_file)(&self.file)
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
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport>
where
    S: Read + Seek,
    T: Read + Write + Seek,
{
    let mut output = SyncDd {
        file: target,
        sync_file: |_: &&mut T| Ok(()),
    };
    write_dd_inner(source, &mut output, total, options, on_event, CHUNK)
}

fn write_dd_inner<S: Read + Seek>(
    source: &mut S,
    target: &mut impl DdSink,
    total: u64,
    options: &WriteOptions,
    mut on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
    chunk: usize,
) -> Result<WriteReport> {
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
    target.rewind()?;

    let mut hasher = Hasher::new(options.hash);
    let mut buffer = vec![0u8; chunk];
    let mut submitted = 0u64;
    let mut written = 0u64;
    let mut last_emit = Instant::now();
    let mut timings = WriteTimings {
        preparation: started.elapsed(),
        inline_hash: (options.hash != HashAlgorithm::None).then_some(Duration::ZERO),
        ..Default::default()
    };

    while submitted < total {
        let want = (total - submitted).min(chunk as u64) as usize;
        let read_started = Instant::now();
        let read = read_full(source, &mut buffer[..want])?;
        timings.source_read += read_started.elapsed();
        if read != want {
            return Err(FortunaError::InvalidImage(format!(
                "образ оборвался: прочитано {} из {total} байт",
                submitted + read as u64
            )));
        }
        let write_started = Instant::now();
        written += target.submit(&buffer[..read])?;
        timings.target_write += write_started.elapsed();
        if let Some(elapsed) = &mut timings.inline_hash {
            let hash_started = Instant::now();
            hasher.update(&buffer[..read]);
            *elapsed += hash_started.elapsed();
        }
        submitted += read as u64;

        if written > 0 && last_emit.elapsed() >= Duration::from_millis(100) && written < total {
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

    let write_started = Instant::now();
    written += target.drain()?;
    timings.target_write += write_started.elapsed();
    debug_assert_eq!(written, total);
    send(
        &mut on_event,
        WriteEvent::Progress(Progress {
            stage: WriteStage::Writing,
            written,
            total,
            bytes_per_sec: written as f64 / started.elapsed().as_secs_f64().max(1e-6),
        }),
    )?;
    let sync_started = Instant::now();
    target.sync()?;
    timings.sync = sync_started.elapsed();

    let hash_started = Instant::now();
    let hash = hasher.finish();
    if let Some(elapsed) = &mut timings.inline_hash {
        *elapsed += hash_started.elapsed();
    }

    let mut verified = false;
    if options.verify {
        let verify_started = Instant::now();
        send(
            &mut on_event,
            WriteEvent::Message("Проверка записанных данных".to_string()),
        )?;
        source.seek(SeekFrom::Start(0))?;
        target.rewind()?;
        let mut from_source = vec![0u8; CHUNK];
        let mut from_target = vec![0u8; CHUNK];
        let mut position = 0u64;

        while position < total {
            let want = (total - position).min(CHUNK as u64) as usize;
            let a = read_full(source, &mut from_source[..want])?;
            let b = read_full(target.reader(), &mut from_target[..want])?;
            if a != want || b != want || from_source[..a] != from_target[..b] {
                return Err(FortunaError::InvalidImage(format!(
                    "несовпадение данных на смещении {position}"
                )));
            }
            position += a as u64;
            if position.is_multiple_of(8 * CHUNK as u64) || position == total {
                send(
                    &mut on_event,
                    WriteEvent::Progress(Progress {
                        stage: WriteStage::Verifying,
                        written: position,
                        total,
                        bytes_per_sec: position as f64 / started.elapsed().as_secs_f64().max(1e-6),
                    }),
                )?;
            }
        }
        timings.verification = Some(verify_started.elapsed());
        verified = true;
    }

    let mut report = write_report(written, started.elapsed(), hash, verified);
    report.timings = timings;
    let _ = on_event(WriteEvent::Finished(report.clone()));
    Ok(report)
}

/// Удобная обёртка: образ → файл/устройство по путям.
pub fn write_dd_to_path(
    source: &Path,
    target: &Path,
    options: &WriteOptions,
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    write_dd_to_path_bounded(source, target, None, options, on_event)
}

pub fn write_dd_to_path_bounded(
    source: &Path,
    target: &Path,
    capacity: Option<u64>,
    options: &WriteOptions,
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    write_dd_to_path_with_queue(source, target, capacity, options, None, on_event)
}

/// Write DD with an optional Windows overlapped queue of depth 1, 2, or 4.
pub fn write_dd_to_path_with_queue(
    source: &Path,
    target: &Path,
    capacity: Option<u64>,
    options: &WriteOptions,
    queue_depth: Option<u8>,
    on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    if let Some(depth) = queue_depth {
        if !matches!(depth, 1 | 2 | 4) {
            return Err(FortunaError::InvalidImage(
                "глубина очереди DD должна быть 1, 2 или 4".into(),
            ));
        }
        if !cfg!(windows) {
            return Err(FortunaError::NotImplemented(
                "асинхронная очередь DD доступна только в Windows",
            ));
        }
    }
    let mut source_file = open_image(source)?;
    let total = source_file.metadata()?.len();
    if capacity.is_some_and(|size| total > size) {
        return Err(FortunaError::InvalidImage(
            "образ не помещается на диск".into(),
        ));
    }
    #[cfg(target_os = "linux")]
    let linux_block_target = {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(target)?.file_type().is_block_device()
    };
    #[cfg(not(target_os = "linux"))]
    let linux_block_target = false;
    if (is_windows_physical_disk(target) || linux_block_target) && !total.is_multiple_of(512) {
        return Err(FortunaError::InvalidImage(
            "размер DD-образа должен быть кратен 512 байтам".into(),
        ));
    }
    #[cfg(windows)]
    if let Some(depth) = queue_depth {
        use crate::windows_queue::{BLOCK_SIZE, WindowsQueue};
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;

        let mut open = OpenOptions::new();
        open.custom_flags(FILE_FLAG_OVERLAPPED);
        let target_file =
            open_target_with_options(target, &source_file, capacity, open).map_err(|error| {
                match error {
                    FortunaError::Io(error) => FortunaError::Io(std::io::Error::new(
                        error.kind(),
                        format!("не удалось открыть цель для асинхронной записи: {error}"),
                    )),
                    error => error,
                }
            })?;
        let mut output = WindowsQueue::new(target_file, depth)?;
        return write_dd_inner(
            &mut source_file,
            &mut output,
            total,
            options,
            on_event,
            BLOCK_SIZE,
        );
    }
    let mut output = SyncDd {
        file: open_write_target(target, &source_file, capacity)?,
        sync_file: File::sync_all,
    };
    write_dd_inner(
        &mut source_file,
        &mut output,
        total,
        options,
        on_event,
        CHUNK,
    )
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
        assert!(report.timings.verification.is_some());
        assert!(report.timings.inline_hash.is_some());
        assert!(report.timings.image_hash.is_none());
        assert!(report.hash.is_some_and(|hash| hash.len() == 64));
        assert!(matches!(events.last(), Some(WriteEvent::Finished(_))));
    }

    #[test]
    fn hash_file_preserves_stream_position() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"hello world").unwrap();
        file.seek(SeekFrom::Start(4)).unwrap();
        let hash = hash_file(&mut file, HashAlgorithm::Sha256, &mut |_| {
            ControlFlow::Continue(())
        })
        .unwrap();
        assert!(hash.is_some());
        assert_eq!(file.stream_position().unwrap(), 4);
    }

    #[test]
    fn hash_file_throttles_progress_and_reports_final_position() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[0x5a; 8 * 1024 * 1024]).unwrap();
        let mut events = Vec::new();
        hash_file(&mut file, HashAlgorithm::Sha256, &mut |event| {
            events.push(event);
            ControlFlow::Continue(())
        })
        .unwrap();
        assert!(events.len() <= 10, "слишком много событий: {}", events.len());
        assert!(
            matches!(events.last(), Some(WriteEvent::Progress(progress)) if progress.written == progress.total)
        );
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
    #[test]
    fn dd_rejects_target_alias_and_insufficient_capacity() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.img");
        let alias = directory.path().join("alias.img");
        let destination = directory.path().join("destination.img");
        std::fs::write(&source, b"source").unwrap();
        std::fs::hard_link(&source, &alias).unwrap();
        std::fs::write(&destination, b"existing").unwrap();
        let options = WriteOptions::default();
        assert!(
            write_dd_to_path(&source, &alias, &options, |_| ControlFlow::Continue(())).is_err()
        );
        assert!(
            write_dd_to_path_bounded(&source, &destination, Some(5), &options, |_| {
                ControlFlow::Continue(())
            })
            .is_err()
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"source");
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
    }
    #[cfg(windows)]
    #[test]
    fn dd_queue_depths_write_and_verify_multiple_blocks() {
        use crate::windows_queue::BLOCK_SIZE;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.img");
        let target = directory.path().join("target.img");
        let data: Vec<_> = (0..5 * BLOCK_SIZE + 333).map(|i| (i % 251) as u8).collect();
        std::fs::write(&source, &data).unwrap();
        let options = WriteOptions::default();
        let mut expected_hash = None;
        for depth in [None, Some(1), Some(2), Some(4)] {
            File::create(&target).unwrap();
            let report = write_dd_to_path_with_queue(
                &source,
                &target,
                Some(data.len() as u64),
                &options,
                depth,
                |_| ControlFlow::Continue(()),
            )
            .unwrap();
            assert_eq!(report.bytes, data.len() as u64);
            assert!(report.verified);
            assert!(report.hash.is_some());
            if let Some(hash) = &expected_hash {
                assert_eq!(report.hash.as_ref(), Some(hash));
            } else {
                expected_hash = report.hash;
            }
            assert_eq!(std::fs::read(&target).unwrap(), data);
        }
    }
}

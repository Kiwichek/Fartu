//! Разметка MBR/GPT и перенос файлов образа на FAT32.

mod fat32;
mod tables;
mod wim;

use fat32::Fat32Writer;
use fortuna_core::{
    FortunaError, HashAlgorithm, PartitionScheme, Progress, Result, TargetFs, WriteEvent,
    WriteOptions, WriteReport, WriteStage, WriteTimings, write_report,
};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn send(callback: &mut impl FnMut(WriteEvent) -> ControlFlow<()>, event: WriteEvent) -> Result<()> {
    if callback(event).is_break() {
        Err(FortunaError::Cancelled)
    } else {
        Ok(())
    }
}

/// Подготовить целевое устройство: таблица разделов + FAT32 + файлы образа.
pub fn write_iso(
    source_iso: &Path,
    target: &Path,
    target_size: u64,
    options: &WriteOptions,
    mut on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    if options.fs != TargetFs::Fat32 {
        return Err(FortunaError::NotImplemented(
            "ISO поддерживает только FAT32",
        ));
    }
    if target_size == 0 {
        return Err(FortunaError::PermissionDenied);
    }
    let started = Instant::now();
    let mut timings = WriteTimings::default();
    let total_sectors = target_size / tables::SECTOR;
    let (partition_lba, partition_sectors) = tables::layout(options.scheme, total_sectors)?;
    let mut iso = fortuna_core::open_image(source_iso)?;
    let entries = fortuna_image::read_entries(&mut iso)?;
    let image_size = iso.metadata()?.len();
    let mut device = fortuna_core::open_write_target(target, &iso, Some(target_size))?;
    let mut fat = Fat32Writer::new(&mut device, partition_lba, partition_sectors, "FORTUNA")?;
    let mut split = None;
    for entry in entries {
        if !entry.is_dir
            && entry.size > 0
            && entry.ranges.iter().any(|range| range.end > image_size)
        {
            return Err(FortunaError::InvalidImage(format!(
                "файл выходит за пределы образа: {}",
                entry.path
            )));
        }
        if !entry.is_dir
            && entry.size > u32::MAX as u64
            && options.wim_split
            && entry.path.eq_ignore_ascii_case("sources/install.wim")
        {
            let wim_started = Instant::now();
            let output = wim::split(&mut entry.reader(&mut iso), entry.size, &mut on_event)?;
            timings.wim = Some(wim_started.elapsed());
            for (name, path, size) in &output.parts {
                fat.add_entry(
                    fortuna_image::IsoEntry {
                        path: name.clone(),
                        size: *size,
                        is_dir: false,
                        ranges: vec![],
                    },
                    Some(path.clone()),
                )?;
            }
            split = Some(output);
        } else {
            fat.add_entry(entry, None)?;
        }
    }
    fat.allocate()?;

    timings.preparation = started.elapsed() - timings.wim.unwrap_or_default();
    // Хэш всего образа считается в отдельном потоке на независимом дескрипторе:
    // проход перекрывается с копированием файлов. try_clone() делит указатель
    // чтения между дескрипторами, поэтому открываем файл заново.
    let cancel_hash = Arc::new(AtomicBool::new(false));
    let (hash_tx, hash_rx) = std::sync::mpsc::channel();
    let hash_thread = if options.hash == HashAlgorithm::None {
        None
    } else {
        let mut hash_iso = fortuna_core::open_image(source_iso)?;
        let cancel = Arc::clone(&cancel_hash);
        let algorithm = options.hash;
        Some(std::thread::Builder::new().name("fortuna-iso-hash".into()).spawn(move || {
            let started = Instant::now();
            let hash = fortuna_core::hash_file(&mut hash_iso, algorithm, &mut |event| {
                if cancel.load(Ordering::Relaxed) {
                    ControlFlow::Break(())
                } else {
                    let _ = hash_tx.send(event);
                    ControlFlow::Continue(())
                }
            });
            (hash, started.elapsed())
        })?)
    };

    let mut progress = |verify, written, total| -> Result<()> {
        while let Ok(event) = hash_rx.try_recv() {
            send(&mut on_event, event)?;
        }
        send(
            &mut on_event,
            WriteEvent::Progress(Progress {
                stage: if verify {
                    WriteStage::Verifying
                } else {
                    WriteStage::Writing
                },
                written,
                total,
                bytes_per_sec: written as f64 / started.elapsed().as_secs_f64().max(1e-6),
            }),
        )
    };
    progress(false, 0, 0)?;
    let result = fat.finish(&mut iso, options.verify, &mut timings, &mut progress);
    if result.is_err() {
        // Отмена или ошибка записи: останавливаем хэш, чтобы не читать образ зря.
        cancel_hash.store(true, Ordering::Relaxed);
    }
    let mut hash_elapsed = Duration::ZERO;
    let hash = match hash_thread {
        Some(thread) if result.is_ok() => {
            let (hash, elapsed) = thread.join().map_err(|_| {
                FortunaError::Io(std::io::Error::other("поток хэширования ISO завершился паникой"))
            })?;
            hash_elapsed = elapsed;
            hash?
        }
        Some(thread) => {
            let _ = thread.join();
            None
        }
        None => None,
    };
    while let Ok(event) = hash_rx.try_recv() {
        let _ = send(&mut on_event, event);
    }
    // Время самого хэша, а не ожидание join после копирования и проверки.
    if options.hash != HashAlgorithm::None {
        timings.image_hash = Some(hash_elapsed);
    }
    let bytes = result?;
    drop(fat);
    let metadata_started = Instant::now();
    match options.scheme {
        PartitionScheme::Mbr => tables::write_mbr(&mut device, total_sectors)?,
        PartitionScheme::Gpt | PartitionScheme::GptEsp => tables::write_gpt(
            &mut device,
            total_sectors,
            options.scheme == PartitionScheme::GptEsp,
        )?,
    };
    *timings.metadata.get_or_insert_default() += metadata_started.elapsed();
    let sync_started = Instant::now();
    device.sync_all()?;
    timings.sync += sync_started.elapsed();
    drop(split);
    let mut report = write_report(bytes, started.elapsed(), hash, options.verify);
    report.timings = timings;
    let _ = on_event(WriteEvent::Finished(report.clone()));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Seek, SeekFrom, Write};

    fn synthetic_iso() -> Vec<u8> {
        let sector = 2048usize;
        let mut image = vec![0u8; 32 * sector];
        let mut pvd = [0u8; 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[80..84].copy_from_slice(&32u32.to_le_bytes());
        pvd[128..130].copy_from_slice(&(sector as u16).to_le_bytes());
        let mut root = [0u8; 34];
        root[0] = 34;
        root[2..6].copy_from_slice(&20u32.to_le_bytes());
        root[10..14].copy_from_slice(&(sector as u32).to_le_bytes());
        root[25] = 2;
        root[32] = 1;
        root[33] = 0;
        pvd[156..190].copy_from_slice(&root);
        image[16 * sector..16 * sector + 2048].copy_from_slice(&pvd);

        let mut entry = [0u8; 38];
        entry[0] = 38;
        entry[2..6].copy_from_slice(&21u32.to_le_bytes());
        entry[10..14].copy_from_slice(&512u32.to_le_bytes());
        entry[32] = 5;
        entry[33..38].copy_from_slice(b"HELLO");
        image[20 * sector..20 * sector + 38].copy_from_slice(&entry);
        image[21 * sector..21 * sector + 512].copy_from_slice(&[0x5a; 512]);
        image
    }

    fn read_sector(file: &mut File, lba: u64) -> Vec<u8> {
        let mut buffer = vec![0u8; 512];
        file.seek(SeekFrom::Start(lba * 512)).unwrap();
        file.read_exact(&mut buffer).unwrap();
        buffer
    }

    #[test]
    fn writes_valid_fat32_filesystem() {
        let iso = tempfile::NamedTempFile::new().unwrap();
        let mut image = synthetic_iso();
        let directory = &mut image[20 * 2048 + 38..][..36];
        directory[0] = 36;
        directory[2..6].copy_from_slice(&22u32.to_le_bytes());
        directory[10..14].copy_from_slice(&2048u32.to_le_bytes());
        directory[25] = 0x02; // ISO9660 directory flag.
        directory[32] = 3;
        directory[33..36].copy_from_slice(b"DIR");
        iso.as_file().write_all(&image).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();
        write_iso(
            &iso,
            target.path(),
            64 * 1024 * 1024,
            &WriteOptions::default(),
            |_| ControlFlow::Continue(()),
        )
        .unwrap();

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target.path())
            .unwrap();
        let partition = 2048u64;
        let boot = read_sector(&mut file, partition);
        assert_eq!(&boot[3..11], b"MSWIN4.1");
        assert_eq!(&boot[71..82], b"FORTUNA    ");
        let spc = boot[13] as u64;
        let reserved = u16::from_le_bytes(boot[14..16].try_into().unwrap()) as u64;
        let fats = boot[16] as u64;
        let fat_sz = u32::from_le_bytes(boot[36..40].try_into().unwrap()) as u64;
        let data_start = partition + reserved + fats * fat_sz;

        let root = read_sector(&mut file, data_start);
        let entry = (0..16)
            .map(|index| &root[index * 32..index * 32 + 32])
            .find(|entry| &entry[..5] == b"HELLO")
            .expect("HELLO не найден в корневом каталоге");
        let cluster = u16::from_le_bytes(entry[26..28].try_into().unwrap()) as u32
            | ((u16::from_le_bytes(entry[20..22].try_into().unwrap()) as u32) << 16);
        let directory = root
            .as_chunks::<32>()
            .0
            .iter()
            .find(|entry| &entry[..11] == b"DIR        ")
            .expect("DIR не найден в корневом каталоге");
        assert_eq!(directory[11], 0x10);
        for record in [entry, directory, &root[..32]] {
            for offset in [16, 18, 24] {
                assert_eq!(&record[offset..offset + 2], &0x0021u16.to_le_bytes());
            }
        }
        let size = u32::from_le_bytes(entry[28..32].try_into().unwrap());
        assert_eq!(size, 512);
        assert!(cluster >= 2);
        let data = read_sector(&mut file, data_start + (cluster as u64 - 2) * spc);
        assert!(data.iter().all(|&byte| byte == 0x5a));
    }

    #[test]
    fn copies_multiple_iso_buffers_and_an_unaligned_tail() {
        const BLOCK: usize = 4 * 1024 * 1024;
        const SOURCE_OFFSET: usize = 21 * 2048;
        let payload = |index: usize| (index % 251) as u8;
        let size = 2 * BLOCK + 333;
        let mut image = synthetic_iso();
        image.truncate(SOURCE_OFFSET);
        image[20 * 2048 + 10..20 * 2048 + 14].copy_from_slice(&(size as u32).to_le_bytes());
        image.extend((0..size).map(payload));
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&image).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        let capacity = 64 * 1024 * 1024;
        target.as_file().set_len(capacity).unwrap();
        let mut written = Vec::new();

        let report = write_iso(
            &iso,
            target.path(),
            capacity,
            &WriteOptions::default(),
            |event| {
                if let WriteEvent::Progress(Progress {
                    stage: WriteStage::Writing,
                    written: bytes,
                    ..
                }) = event
                    && bytes > 0
                {
                    written.push(bytes);
                }
                ControlFlow::Continue(())
            },
        )
        .unwrap();
        assert_eq!(written, [BLOCK as u64, 2 * BLOCK as u64, size as u64]);
        assert_eq!(report.bytes, size as u64);
        assert!(report.verified);

        let mut file = target.reopen().unwrap();
        let boot = read_sector(&mut file, 2048);
        let reserved = u16::from_le_bytes(boot[14..16].try_into().unwrap()) as u64;
        let fats = u64::from(boot[16]);
        let fat_size = u32::from_le_bytes(boot[36..40].try_into().unwrap()) as u64;
        let data = 2048 + reserved + fats * fat_size;
        let file_cluster = data + u64::from(boot[13]);
        let last_sector = read_sector(&mut file, file_cluster + (2 * BLOCK / 512) as u64);
        assert_eq!(last_sector[..333], image[SOURCE_OFFSET + 2 * BLOCK..]);
        assert!(last_sector[333..].iter().all(|&byte| byte == 0));

        let cancelled = write_iso(
            &iso,
            target.path(),
            capacity,
            &WriteOptions::default(),
            |event| match event {
                WriteEvent::Progress(Progress {
                    stage: WriteStage::Writing,
                    written,
                    ..
                }) if written == BLOCK as u64 => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            },
        );
        assert!(matches!(cancelled, Err(FortunaError::Cancelled)));
    }

    #[test]
    fn writes_gpt_header_with_valid_crc() {
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&synthetic_iso()).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();
        let options = WriteOptions {
            scheme: PartitionScheme::Gpt,
            ..WriteOptions::default()
        };
        write_iso(&iso, target.path(), 64 * 1024 * 1024, &options, |_| {
            ControlFlow::Continue(())
        })
        .unwrap();

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target.path())
            .unwrap();
        let pmbr = read_sector(&mut file, 0);
        assert_eq!(pmbr[0x1be + 4], 0xee);
        let header = read_sector(&mut file, 1);
        assert_eq!(&header[..8], b"EFI PART");
        let stored_crc = u32::from_le_bytes(header[16..20].try_into().unwrap());
        let mut zeroed = header.clone();
        zeroed[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(stored_crc, crc32fast::hash(&zeroed[..92]));
        let last = (64 * 1024 * 1024 / 512) - 1;
        let backup = read_sector(&mut file, last);
        let table_lba = u64::from_le_bytes(backup[72..80].try_into().unwrap());
        assert_eq!(table_lba, last - 32);
        let entries = read_sector(&mut file, 2);
        assert_eq!(entries, read_sector(&mut file, table_lba));
        assert_eq!(
            &entries[..16],
            &uuid::uuid!("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7").to_bytes_le()
        );
        let boot = read_sector(&mut file, 2048);
        assert_eq!(&boot[3..11], b"MSWIN4.1");
    }

    #[test]
    fn writes_fat32_boot_sector() {
        let image = synthetic_iso();
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&image).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();

        let options = WriteOptions::default();
        write_iso(&iso, target.path(), 64 * 1024 * 1024, &options, |_| {
            ControlFlow::Continue(())
        })
        .unwrap();

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target.path())
            .unwrap();
        file.seek(SeekFrom::Start(2048 * 512)).unwrap();
        let mut boot = [0u8; 512];
        file.read_exact(&mut boot).unwrap();
        assert_eq!(&boot[3..11], b"MSWIN4.1");
        assert_eq!(&boot[82..90], b"FAT32   ");
        assert_eq!(&boot[510..512], &[0x55, 0xaa]);
    }
    #[test]
    fn rejects_invalid_iso_before_touching_target() {
        let iso = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        let capacity = 64 * 1024 * 1024;
        target.as_file().set_len(capacity).unwrap();
        let marker = [0x6d; 512];
        target.as_file().write_all(&marker).unwrap();
        assert!(
            write_iso(
                &iso,
                target.path(),
                capacity,
                &WriteOptions::default(),
                |_| { ControlFlow::Continue(()) }
            )
            .is_err()
        );
        assert_eq!(read_sector(&mut target.reopen().unwrap(), 0), marker);
    }

    #[test]
    fn iso_honours_cancellation_during_copy() {
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&synthetic_iso()).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        let capacity = 64 * 1024 * 1024;
        target.as_file().set_len(capacity).unwrap();
        let result = write_iso(
            &iso,
            target.path(),
            capacity,
            &WriteOptions::default(),
            |event| {
                if matches!(
                    event,
                    WriteEvent::Progress(Progress {
                        stage: WriteStage::Writing,
                        written: 1..,
                        ..
                    })
                ) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );
        assert!(matches!(result, Err(FortunaError::Cancelled)));
    }

    #[test]
    fn root_directory_preserves_entries_and_long_names_past_first_cluster() {
        let target = tempfile::NamedTempFile::new().unwrap();
        let mut file = target.reopen().unwrap();
        let mut filesystem = Fat32Writer::new(&mut file, 2048, 131_000, "TEST").unwrap();
        for index in 0..25 {
            filesystem
                .add_entry(
                    fortuna_image::IsoEntry {
                        path: format!("long filename {index}.txt"),
                        size: 0,
                        is_dir: false,
                        ranges: Vec::new(),
                    },
                    None,
                )
                .unwrap();
        }
        filesystem.allocate().unwrap();
        let mut iso = tempfile::tempfile().unwrap();
        filesystem
            .finish(
                &mut iso,
                true,
                &mut WriteTimings::default(),
                &mut |_, _, _| Ok(()),
            )
            .unwrap();
        let boot = read_sector(&mut file, 2048);
        let reserved = u16::from_le_bytes(boot[14..16].try_into().unwrap()) as u64;
        let fat_lba = 2048 + reserved;
        let fat_sectors = u32::from_le_bytes(boot[36..40].try_into().unwrap()) as u64;
        let fat = read_sector(&mut file, fat_lba);
        let next_root_cluster = u32::from_le_bytes(fat[8..12].try_into().unwrap());
        assert!((3..0x0fff_fff8).contains(&next_root_cluster));
        let root = fat_lba + 2 * fat_sectors;
        let last = read_sector(&mut file, root + 4);
        assert!(
            last.as_chunks::<32>()
                .0
                .iter()
                .any(|entry| &entry[..11] == b"LONGF~25TXT")
        );
        let first = read_sector(&mut file, root);
        assert_eq!(&first[32 + 26..32 + 28], &[0, 0]);
    }

    #[test]
    fn iso_detects_corruption_during_readback() {
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&synthetic_iso()).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        let mut file = target.reopen().unwrap();
        let capacity = 64 * 1024 * 1024;
        file.set_len(capacity).unwrap();
        let result = write_iso(
            &iso,
            target.path(),
            capacity,
            &WriteOptions::default(),
            |event| {
                if matches!(
                    event,
                    WriteEvent::Progress(Progress {
                        stage: WriteStage::Verifying,
                        written: 0,
                        ..
                    })
                ) {
                    let boot = read_sector(&mut file, 2048);
                    let reserved = u16::from_le_bytes(boot[14..16].try_into().unwrap()) as u64;
                    let fat_sectors = u32::from_le_bytes(boot[36..40].try_into().unwrap()) as u64;
                    let data = 2048 + reserved + 2 * fat_sectors;
                    file.seek(SeekFrom::Start((data + 1) * 512)).unwrap();
                    file.write_all(&[0x55; 512]).unwrap();
                    file.sync_all().unwrap();
                }
                ControlFlow::Continue(())
            },
        );
        assert!(matches!(result, Err(FortunaError::InvalidImage(_))));
    }

    #[test]
    fn iso_hashes_whole_image_and_throttles_preparing_events() {
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&synthetic_iso()).unwrap();
        let iso = iso.into_temp_path();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();
        let options = WriteOptions {
            hash: HashAlgorithm::Sha256,
            ..WriteOptions::default()
        };
        let mut preparing = 0;
        let report = write_iso(&iso, target.path(), 64 * 1024 * 1024, &options, |event| {
            if matches!(
                event,
                WriteEvent::Progress(Progress {
                    stage: WriteStage::Preparing,
                    ..
                })
            ) {
                preparing += 1;
            }
            ControlFlow::Continue(())
        })
        .unwrap();
        assert!(preparing <= 2, "слишком много событий хэша: {preparing}");

        let mut file = File::open(&iso).unwrap();
        let expected = fortuna_core::hash_file(&mut file, HashAlgorithm::Sha256, &mut |_| {
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(report.hash, expected);
        assert!(report.hash.as_deref().is_some_and(|hash| hash.len() == 64));
    }
}

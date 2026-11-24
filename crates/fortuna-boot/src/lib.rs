//! Разметка, FAT32 и загрузчики (этап 4).
//! UEFI загружает EFI-файлы прямо из образа (они уже подписаны вендором),
//! для BIOS используется собственный MBR-код из bootasm/mbr.asm.

mod fat32;
mod tables;
mod wim;

use fat32::Fat32Writer;
use fortuna_core::{
    format_size, write_report, FortunaError, PartitionScheme, Progress, Result, WriteEvent,
    WriteOptions, WriteReport, WriteStage,
};
use std::fs::{File, OpenOptions};
use std::ops::ControlFlow;
use std::path::Path;
use std::time::Instant;

pub use wim::{plan_wim_split, WimPart};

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

/// Подготовить целевое устройство: таблица разделов + FAT32 + файлы образа.
pub fn write_iso(
    source_iso: &Path,
    target: &Path,
    target_size: u64,
    options: &WriteOptions,
    mut on_event: impl FnMut(WriteEvent) -> ControlFlow<()>,
) -> Result<WriteReport> {
    let started = Instant::now();
    if target_size == 0 {
        return Err(FortunaError::PermissionDenied);
    }
    let total_sectors = target_size / tables::SECTOR;
    if total_sectors < 4096 {
        return Err(FortunaError::InvalidImage(format!(
            "устройство слишком мало: {}",
            format_size(target_size)
        )));
    }

    let mut iso = File::open(source_iso)?;
    let mut device = OpenOptions::new().read(true).write(true).open(target)?;

    let (partition_lba, partition_sectors) = match options.scheme {
        PartitionScheme::Mbr => tables::write_mbr(&mut device, total_sectors)?,
        PartitionScheme::Gpt => tables::write_gpt(&mut device, total_sectors)?,
    };
    send(
        &mut on_event,
        WriteEvent::Message(format!(
            "Разметка {} готова, раздел начинается с сектора {partition_lba}",
            options.scheme
        )),
    )?;

    let mut fat = Fat32Writer::new(
        &mut device,
        partition_lba,
        partition_sectors,
        "FORTUNA",
    )?;

    let entries = fortuna_image::list_entries(source_iso)?;
    let mut files_total = 0u64;
    for entry in &entries {
        if !entry.is_dir {
            files_total += entry.size;
        }
    }
    send(
        &mut on_event,
        WriteEvent::Message(format!(
            "Копирование {} записей образа ({})",
            entries.len(),
            format_size(files_total)
        )),
    )?;

    for entry in &entries {
        let is_wim = entry.path.eq_ignore_ascii_case("sources/install.wim");
        if is_wim && options.wim_split && entry.size >= 4_000_000_000 {
            for part in wim::plan_wim_split(entry.size, wim::MAX_SWM_BYTES) {
                fat.add_wim_part(
                    &part.name,
                    part.size,
                    entry.extent,
                    part.offset,
                    part.part,
                    part.total,
                )?;
            }
            send(
                &mut on_event,
                WriteEvent::Message("install.wim разбит на .swm-части".to_string()),
            )?;
        } else {
            fat.add_entry(&entry.path, entry.size, entry.extent, 0, entry.is_dir)?;
        }
    }

    fat.finalize(&mut iso, &mut |done, total| {
        let _ = send(
            &mut on_event,
            WriteEvent::Progress(Progress {
                stage: WriteStage::Writing,
                written: done,
                total,
                bytes_per_sec: done as f64 / started.elapsed().as_secs_f64().max(1e-6),
            }),
        );
    })?;

    send(
        &mut on_event,
        WriteEvent::Message("Запись ISO завершена, проверка данных не выполнялась".to_string()),
    )?;

    let report = write_report(files_total, started.elapsed(), None, false);
    send(&mut on_event, WriteEvent::Finished(report.clone()))?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    fn synthetic_iso() -> Vec<u8> {
        let sector = 2048usize;
        let mut image = vec![0u8; 32 * sector];
        let mut pvd = [0u8; 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[80..84].copy_from_slice(&32u32.to_le_bytes());
        pvd[128..130].copy_from_slice(&(sector as u16).to_be_bytes());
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
        iso.as_file().write_all(&synthetic_iso()).unwrap();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();
        write_iso(iso.path(), target.path(), 64 * 1024 * 1024, &WriteOptions::default(), |_| {
            ControlFlow::Continue(())
        })
        .unwrap();

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target.path())
            .unwrap();
        let partition = 2048u64;
        let boot = read_sector(&mut file, partition);
        assert_eq!(&boot[3..11], b"MSWIN4.1");
        assert_eq!(&boot[0x1c7..0x1d2], b"FORTUNA    ");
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
        let size = u32::from_le_bytes(entry[28..32].try_into().unwrap());
        assert_eq!(size, 512);
        assert!(cluster >= 2);
        let data = read_sector(&mut file, data_start + (cluster as u64 - 2) * spc);
        assert!(data.iter().all(|&byte| byte == 0x5a));
    }

    #[test]
    fn writes_gpt_header_with_valid_crc() {
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&synthetic_iso()).unwrap();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();
        let options = WriteOptions {
            scheme: PartitionScheme::Gpt,
            ..WriteOptions::default()
        };
        write_iso(iso.path(), target.path(), 64 * 1024 * 1024, &options, |_| {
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
        let boot = read_sector(&mut file, 34);
        assert_eq!(&boot[3..11], b"MSWIN4.1");
    }

    #[test]
    fn writes_bootable_fat32_image() {
        let image = synthetic_iso();
        let iso = tempfile::NamedTempFile::new().unwrap();
        iso.as_file().write_all(&image).unwrap();
        let target = tempfile::NamedTempFile::new().unwrap();
        target.as_file().set_len(64 * 1024 * 1024).unwrap();

        let options = WriteOptions::default();
        write_iso(iso.path(), target.path(), 64 * 1024 * 1024, &options, |_| {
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
        assert_eq!(&boot[0x1d2..0x1da], b"FAT32   ");
        assert_eq!(&boot[510..512], &[0x55, 0xaa]);
    }
}

//! Распознавание образов: ISO9660 (PVD, El Torito, дерево каталогов).
//! Поддержка UDF для больших Windows-образов планируется в этапе 2.

use fortuna_core::{FortunaError, ImageInfo, ImageKind, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const SECTOR: usize = 2048;

/// Запись каталога ISO9660: путь, номер сектора (LBA), размер и признак каталога.
#[derive(Debug, Clone)]
pub struct IsoEntry {
    pub path: String,
    pub extent: u64,
    pub size: u64,
    pub is_dir: bool,
}

/// Определить тип образа и собрать информацию для интерфейса.
pub fn inspect(path: &Path) -> Result<ImageInfo> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut notes = Vec::new();

    let mut descriptor = [0u8; SECTOR];
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    let read = file.read(&mut descriptor)?;
    if read < SECTOR || &descriptor[1..6] != b"CD001" {
        notes.push("ISO-дескриптор не найден: образ трактуется как RAW".to_string());
        return Ok(ImageInfo {
            path: path.to_path_buf(),
            size,
            kind: ImageKind::RawImage,
            label: None,
            wim_size: None,
            bios_boot: false,
            uefi_boot: false,
            notes,
        });
    }

    let label = clean_identifier(&descriptor[40..72]);
    let sector_size = u16::from_be_bytes([descriptor[128], descriptor[129]]) as usize;
    let sector_size = if sector_size == 0 { SECTOR } else { sector_size };

    let root = &descriptor[156..190];
    let root_extent = u32::from_le_bytes(root[2..6].try_into().unwrap()) as u64;
    let root_size = u32::from_le_bytes(root[10..14].try_into().unwrap()) as u64;

    let mut entries = Vec::new();
    walk(
        &mut file,
        root_extent,
        root_size,
        sector_size,
        "",
        &mut entries,
        0,
    )?;

    let wim = entries
        .iter()
        .find(|entry| entry.path.eq_ignore_ascii_case("sources/install.wim"));
    let wim_size = wim.map(|entry| entry.size);
    let uefi_boot = entries
        .iter()
        .any(|entry| entry.path.to_ascii_lowercase().ends_with(".efi"));
    let bios_boot = has_el_torito(&mut file)?;
    let looks_linux = entries.iter().any(|entry| {
        let lower = entry.path.to_ascii_lowercase();
        lower.contains("casper/")
            || lower.contains("/live/")
            || lower.contains("isolinux/")
            || lower.contains("syslinux/")
    });

    let kind = if wim.is_some() {
        ImageKind::WindowsIso
    } else if uefi_boot || looks_linux {
        ImageKind::LinuxIso
    } else {
        ImageKind::Unknown
    };

    if wim_size.is_some_and(|bytes| bytes > 4 * 1024 * 1024 * 1024) {
        notes.push(
            "install.wim больше 4 ГБ: для FAT32 потребуется разбиение на .swm".to_string(),
        );
    }
    if !bios_boot {
        notes.push("BIOS-загрузка (El Torito) не обнаружена".to_string());
    }
    if label.is_empty() {
        notes.push("Метка тома не задана".to_string());
    }

    Ok(ImageInfo {
        path: path.to_path_buf(),
        size,
        kind,
        label: Some(label),
        wim_size,
        bios_boot,
        uefi_boot,
        notes,
    })
}

/// Все записи каталогов ISO — используются при копировании на флешку.
pub fn list_entries(path: &Path) -> Result<Vec<IsoEntry>> {
    let mut file = File::open(path)?;
    let mut descriptor = [0u8; SECTOR];
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    if file.read(&mut descriptor)? < SECTOR || &descriptor[1..6] != b"CD001" {
        return Err(FortunaError::InvalidImage(
            "не ISO9660-образ: список записей недоступен".to_string(),
        ));
    }
    let sector_size = u16::from_be_bytes([descriptor[128], descriptor[129]]) as usize;
    let sector_size = if sector_size == 0 { SECTOR } else { sector_size };
    let root = &descriptor[156..190];
    let root_extent = u32::from_le_bytes(root[2..6].try_into().unwrap()) as u64;
    let root_size = u32::from_le_bytes(root[10..14].try_into().unwrap()) as u64;

    let mut entries = Vec::new();
    walk(
        &mut file,
        root_extent,
        root_size,
        sector_size,
        "",
        &mut entries,
        0,
    )?;
    Ok(entries)
}

/// Обход каталогов ISO9660 по record-структурам (ограничиваем глубину и число записей).
fn walk(
    file: &mut File,
    extent: u64,
    size: u64,
    sector_size: usize,
    prefix: &str,
    out: &mut Vec<IsoEntry>,
    depth: usize,
) -> Result<()> {
    if depth > 8 || out.len() > 20_000 || size == 0 {
        return Ok(());
    }
    let mut data = vec![0u8; size.min(64 * 1024 * 1024) as usize];
    file.seek(SeekFrom::Start(extent * sector_size as u64))?;
    let read = read_full(file, &mut data)?;
    data.truncate(read);

    let mut position = 0usize;
    while position + 34 <= data.len() {
        let length = data[position] as usize;
        if length == 0 {
            position = (position / sector_size + 1) * sector_size;
            continue;
        }
        if position + length > data.len() {
            break;
        }
        let record = &data[position..position + length];
        let id_len = record[32] as usize;
        if 33 + id_len > record.len() {
            break;
        }
        let raw_name = String::from_utf8_lossy(&record[33..33 + id_len]);
        let name = clean_identifier(raw_name.as_bytes());
        if name.is_empty() || name.as_bytes()[0] == 1 {
            position += length;
            continue;
        }
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let is_dir = record[25] & 0x02 != 0;
        let child_extent = u32::from_le_bytes(record[2..6].try_into().unwrap()) as u64;
        let child_size = u32::from_le_bytes(record[10..14].try_into().unwrap()) as u64;

        out.push(IsoEntry {
            path: path.clone(),
            extent: child_extent,
            size: child_size,
            is_dir,
        });
        if is_dir {
            walk(
                file,
                child_extent,
                child_size,
                sector_size,
                &path,
                out,
                depth + 1,
            )?;
        }
        position += length;
    }
    Ok(())
}

fn read_full(file: &mut File, buffer: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = file.read(&mut buffer[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

/// ISO9660-идентификаторы имеют хвост `;1` и дополняются нулями/пробелами.
fn clean_identifier(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.split(';').next().unwrap_or("");
    text.trim_matches(|c: char| c == '\0' || c == '\u{1}' || c == ' ')
        .to_string()
}

/// Наличие El Torito в загрузочном дескрипторе (сектор 17).
fn has_el_torito(file: &mut File) -> Result<bool> {
    let mut boot_record = [0u8; SECTOR];
    file.seek(SeekFrom::Start(17 * SECTOR as u64))?;
    if file.read(&mut boot_record)? < SECTOR {
        return Ok(false);
    }
    if boot_record[0] != 0 || &boot_record[7..30] != b"EL TORITO SPECIFICATION" {
        return Ok(false);
    }
    let catalog_lba = u32::from_le_bytes(boot_record[71..75].try_into().unwrap()) as u64;
    let mut validation = [0u8; 32];
    file.seek(SeekFrom::Start(catalog_lba * SECTOR as u64))?;
    if file.read_exact(&mut validation).is_err() {
        return Err(FortunaError::InvalidImage(
            "не удалось прочитать каталог El Torito".to_string(),
        ));
    }
    Ok(validation[30] == 0x55 && validation[31] == 0xaa)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn put(sector: usize, data: &[u8], image: &mut [u8]) {
        let offset = sector * SECTOR;
        image[offset..offset + data.len()].copy_from_slice(data);
    }

    fn file_record(extent: u32, size: u32, name: &str, is_dir: bool) -> Vec<u8> {
        let mut record = vec![0u8; 33 + name.len()];
        record[0] = record.len() as u8;
        record[2..6].copy_from_slice(&extent.to_le_bytes());
        record[10..14].copy_from_slice(&size.to_le_bytes());
        record[25] = if is_dir { 0x02 } else { 0 };
        record[32] = name.len() as u8;
        record[33..].copy_from_slice(name.as_bytes());
        record
    }

    #[test]
    fn detects_windows_iso_with_large_wim() {
        let mut image = vec![0u8; 24 * SECTOR];
        let mut pvd = [0u8; SECTOR];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[40..48].copy_from_slice(b"WIN11X64");
        pvd[80..84].copy_from_slice(&24u32.to_le_bytes());
        pvd[128..130].copy_from_slice(&(SECTOR as u16).to_be_bytes());
        let root = file_record(19, SECTOR as u32, "\x00", true);
        pvd[156..156 + root.len()].copy_from_slice(&root);
        put(16, &pvd, &mut image);

        let mut boot = [0u8; SECTOR];
        boot[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
        boot[71..75].copy_from_slice(&20u32.to_le_bytes());
        put(17, &boot, &mut image);
        let mut validation = [0u8; 32];
        validation[30] = 0x55;
        validation[31] = 0xaa;
        put(20, &validation, &mut image);

        let directory = file_record(21, SECTOR as u32, "SOURCES", true);
        put(19, &directory, &mut image);
        let wim = file_record(22, u32::MAX, "INSTALL.WIM;1", false);
        put(21, &wim, &mut image);

        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().write_all(&image).unwrap();
        let info = inspect(file.path()).unwrap();
        assert_eq!(info.kind, ImageKind::WindowsIso);
        assert_eq!(info.label.as_deref(), Some("WIN11X64"));
        assert!(info.bios_boot);
        // Точный размер >4 ГБ хранится в UDF; ISO9660 здесь даёт только u32::MAX.
        assert_eq!(info.wim_size, Some(u32::MAX as u64));
    }

    #[test]
    fn large_wim_requires_split() {
        let info = ImageInfo {
            path: PathBuf::from("windows.iso"),
            size: 6 * 1024 * 1024 * 1024,
            kind: ImageKind::WindowsIso,
            label: None,
            wim_size: Some(5 * 1024 * 1024 * 1024),
            bios_boot: true,
            uefi_boot: true,
            notes: Vec::new(),
        };
        assert!(info.wim_needs_split());
    }

    #[test]
    fn non_iso_is_raw_image() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().write_all(&[0u8; 4096]).unwrap();
        let info = inspect(file.path()).unwrap();
        assert_eq!(info.kind, ImageKind::RawImage);
        assert!(!info.notes.is_empty());
    }
}

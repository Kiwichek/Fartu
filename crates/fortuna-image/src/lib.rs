//! Чтение образов ISO9660 и UDF, поиск установочных и загрузочных файлов.

mod udf;

use fortuna_core::{FortunaError, ImageInfo, ImageKind, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const SECTOR: usize = 2048;

/// Запись каталога ISO9660: путь, номер сектора (LBA), размер и признак каталога.
#[derive(Debug, Clone)]
pub struct IsoEntry {
    pub path: String,
    pub ranges: Vec<std::ops::Range<u64>>,
    pub size: u64,
    pub is_dir: bool,
}

impl IsoEntry {
    pub fn reader<'a>(&'a self, image: &'a mut File) -> impl Read + 'a {
        struct Contents<'a> {
            image: &'a mut File,
            ranges: std::slice::Iter<'a, std::ops::Range<u64>>,
            remaining: u64,
        }
        impl Read for Contents<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                while self.remaining == 0 {
                    let Some(range) = self.ranges.next() else {
                        return Ok(0);
                    };
                    self.image.seek(SeekFrom::Start(range.start))?;
                    self.remaining = range.end - range.start;
                }
                let want = self.remaining.min(buffer.len() as u64) as usize;
                self.image.read_exact(&mut buffer[..want])?;
                self.remaining -= want as u64;
                Ok(want)
            }
        }
        Contents {
            image,
            ranges: self.ranges.iter(),
            remaining: 0,
        }
    }
}

/// Определить тип образа и собрать информацию для интерфейса.
pub fn inspect(path: &Path) -> Result<ImageInfo> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut notes = Vec::new();

    let descriptor = primary_descriptor(&mut file)?;
    // Гибридные ISO/UDF-образы могут иметь повреждённую UDF-часть при
    // полностью корректном ISO9660. Не теряем такой образ из-за ошибки UDF.
    let udf_image = match udf::read(&mut file) {
        Ok(image) => image,
        Err(error) if descriptor.is_some() => {
            notes.push(format!("UDF не прочитан, используется ISO9660: {error}"));
            None
        }
        Err(error) => return Err(error),
    };
    if descriptor.is_none() && udf_image.is_none() {
        return Ok(raw_image(
            path,
            size,
            "Файловая система ISO9660 или UDF не обнаружена".into(),
        ));
    }

    let (label, entries) = match udf_image {
        Some(udf) => (udf.label, udf.entries),
        None => {
            let descriptor = descriptor.ok_or_else(|| {
                FortunaError::InvalidImage("не найден основной дескриптор ISO9660".into())
            })?;
            (
                clean_identifier(&descriptor[40..72]),
                iso_entries(&mut file, &descriptor)?,
            )
        }
    };

    let wim = entries
        .iter()
        .find(|entry| !entry.is_dir && entry.path.eq_ignore_ascii_case("sources/install.wim"));
    let wim_size = wim.map(|entry| entry.size);
    let uefi_boot = entries.iter().any(|entry| {
        !entry.is_dir
            && entry.path.to_ascii_lowercase().starts_with("efi/boot/boot")
            && entry.path.to_ascii_lowercase().ends_with(".efi")
    });
    let bios_boot = has_el_torito(&mut file)?;
    let looks_linux = entries.iter().any(|entry| {
        let lower = entry.path.to_ascii_lowercase();
        lower.contains("casper/")
            || lower.contains("live/")
            || lower.contains("isolinux/")
            || lower.contains("syslinux/")
    });

    let kind = if looks_windows(&entries) {
        ImageKind::WindowsIso
    } else if uefi_boot || looks_linux {
        ImageKind::LinuxIso
    } else {
        ImageKind::Unknown
    };

    if wim_size.is_some_and(|bytes| bytes > u32::MAX as u64) {
        notes.push("install.wim больше 4 ГБ: для FAT32 потребуется разбиение на .swm".to_string());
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

/// Получить сведения об образе для побайтовой записи даже при ошибке чтения ФС.
pub fn inspect_for_dd(path: &Path) -> Result<ImageInfo> {
    match inspect(path) {
        Ok(info) => Ok(info),
        Err(error) => Ok(raw_image(path, path.metadata()?.len(), error.to_string())),
    }
}

fn raw_image(path: &Path, size: u64, note: String) -> ImageInfo {
    ImageInfo {
        path: path.to_path_buf(),
        size,
        kind: ImageKind::RawImage,
        label: None,
        wim_size: None,
        bios_boot: false,
        uefi_boot: false,
        notes: vec![note],
    }
}

/// Признаки установщика Windows. Не все образы кладут WIM в `sources/` —
/// компактные сборки используют `boot/boot.wim` и `bootmgr` в корне.
fn looks_windows(entries: &[IsoEntry]) -> bool {
    entries.iter().any(|entry| {
        if entry.is_dir {
            return false;
        }
        let lower = entry.path.to_ascii_lowercase();
        lower == "sources/install.wim"
            || lower == "sources/install.esd"
            || lower.ends_with("/boot.wim")
            || lower == "bootmgr"
            || lower == "bootmgr.efi"
    })
}

/// Все записи каталогов ISO — используются при копировании на флешку.
pub fn list_entries(path: &Path) -> Result<Vec<IsoEntry>> {
    read_entries(&mut File::open(path)?)
}

pub fn read_entries(file: &mut File) -> Result<Vec<IsoEntry>> {
    let descriptor = primary_descriptor(file)?;
    match udf::read(file) {
        Ok(Some(udf)) => return Ok(udf.entries),
        Ok(None) => {}
        // ISO9660-дескриптор есть — читаем образ даже при битой UDF-части.
        Err(_) if descriptor.is_some() => {}
        Err(error) => return Err(error),
    }
    let descriptor = descriptor.ok_or_else(|| {
        FortunaError::InvalidImage("не найден основной дескриптор ISO9660".into())
    })?;
    iso_entries(file, &descriptor)
}

fn primary_descriptor(file: &mut File) -> Result<Option<[u8; SECTOR]>> {
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    let mut descriptor = [0; SECTOR];
    for _ in 0..64 {
        if read_full(file, &mut descriptor)? != SECTOR || &descriptor[1..6] != b"CD001" {
            return Ok(None);
        }
        match descriptor[0] {
            1 => return Ok(Some(descriptor)),
            255 => break,
            _ => {}
        }
    }
    Ok(None)
}

fn iso_entries(file: &mut File, descriptor: &[u8; SECTOR]) -> Result<Vec<IsoEntry>> {
    let sector_size = u16::from_le_bytes([descriptor[128], descriptor[129]]) as usize;
    if sector_size != SECTOR {
        return Err(FortunaError::InvalidImage(
            "ISO9660: поддерживаются блоки размером 2048 байт".into(),
        ));
    }
    let root = &descriptor[156..190];
    let root_extent = u32::from_le_bytes(root[2..6].try_into().unwrap()) as u64;
    let root_size = u32::from_le_bytes(root[10..14].try_into().unwrap()) as u64;

    let mut entries = Vec::new();
    walk(
        file,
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
    if depth > 16 || size == 0 || size > 16 * 1024 * 1024 {
        return Err(FortunaError::InvalidImage(
            "ISO9660: неверный размер или глубина каталога".into(),
        ));
    }
    let mut data = vec![0; size as usize];
    file.seek(SeekFrom::Start(extent * sector_size as u64))?;
    file.read_exact(&mut data)?;
    let mut pending: Option<IsoEntry> = None;

    let mut position = 0usize;
    while position < data.len() {
        let length = data[position] as usize;
        if length == 0 {
            position = (position / sector_size + 1) * sector_size;
            continue;
        }
        if length < 34
            || position + length > data.len()
            || position % sector_size + length > sector_size
        {
            return Err(FortunaError::InvalidImage(
                "ISO9660: повреждённая запись каталога".into(),
            ));
        }
        let record = &data[position..position + length];
        let id_len = record[32] as usize;
        if id_len == 0 || 33 + id_len > record.len() {
            return Err(FortunaError::InvalidImage(
                "ISO9660: неверное имя записи".into(),
            ));
        }
        let identifier = &record[33..33 + id_len];
        position += length;
        if identifier == [0] || identifier == [1] {
            continue;
        }
        let name = clean_identifier(identifier)
            .trim_end_matches('.')
            .to_string();
        if name.is_empty() || name.contains('/') || record[26] != 0 || record[27] != 0 {
            return Err(FortunaError::InvalidImage(
                "ISO9660: неподдерживаемая запись каталога".into(),
            ));
        }
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let is_dir = record[25] & 0x02 != 0;
        let child_extent = u32::from_le_bytes(record[2..6].try_into().unwrap()) as u64;
        let child_size = u32::from_le_bytes(record[10..14].try_into().unwrap()) as u64;

        if out.len() >= 20_000 {
            return Err(FortunaError::InvalidImage(
                "ISO9660: слишком много записей".into(),
            ));
        }
        let block = child_extent + u64::from(record[1]);
        let start = block * sector_size as u64;
        let is_multi = record[25] & 0x80 != 0;
        let entry = pending.get_or_insert_with(|| IsoEntry {
            path: path.clone(),
            ranges: Vec::new(),
            size: 0,
            is_dir,
        });
        if entry.path != path || (is_dir && (is_multi || !entry.ranges.is_empty())) {
            return Err(FortunaError::InvalidImage(
                "ISO9660: повреждённый многоэкстентный файл".into(),
            ));
        }
        if !is_dir {
            if entry.ranges.len() >= 4096 {
                return Err(FortunaError::InvalidImage(
                    "ISO9660: слишком много экстентов файла".into(),
                ));
            }
            entry.ranges.push(start..start + child_size);
        }
        entry.size += child_size;
        if is_multi {
            continue;
        }
        out.push(pending.take().unwrap());
        if is_dir {
            walk(file, block, child_size, sector_size, &path, out, depth + 1)?;
        }
    }
    if pending.is_some() {
        return Err(FortunaError::InvalidImage(
            "ISO9660: отсутствует последний экстент файла".into(),
        ));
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

/// Проверить, есть ли загрузочная запись BIOS в стандартном каталоге El Torito.
fn has_el_torito(file: &mut File) -> Result<bool> {
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    let mut descriptor = [0; SECTOR];
    for _ in 0..64 {
        if read_full(file, &mut descriptor)? != SECTOR
            || &descriptor[1..6] != b"CD001"
            || descriptor[0] == 255
        {
            break;
        }
        if descriptor[0] != 0 || &descriptor[7..30] != b"EL TORITO SPECIFICATION" {
            continue;
        }
        let catalog_lba = u32::from_le_bytes(descriptor[71..75].try_into().unwrap()) as u64;
        let mut catalog = [0; SECTOR];
        file.seek(SeekFrom::Start(catalog_lba * SECTOR as u64))?;
        if read_full(file, &mut catalog)? != SECTOR {
            return Ok(false);
        }
        let checksum = catalog[..32]
            .as_chunks::<2>()
            .0
            .iter()
            .fold(0u16, |sum, word| {
                sum.wrapping_add(u16::from_le_bytes([word[0], word[1]]))
            });
        if catalog[0] != 1 || catalog[30..32] != [0x55, 0xaa] || checksum != 0 {
            return Ok(false);
        }
        if catalog[1] == 0 && catalog[32] == 0x88 {
            return Ok(true);
        }
        let mut position = 64;
        while position + 32 <= catalog.len() && matches!(catalog[position], 0x90 | 0x91) {
            let header = &catalog[position..position + 32];
            let count = u16::from_le_bytes([header[2], header[3]]) as usize;
            let start = position + 32;
            let end = start + count * 32;
            let Some(entries) = catalog.get(start..end) else {
                break;
            };
            if header[1] == 0
                && entries
                    .as_chunks::<32>()
                    .0
                    .iter()
                    .any(|entry| entry[0] == 0x88)
            {
                return Ok(true);
            }
            if header[0] == 0x91 {
                break;
            }
            position = end;
        }
        break;
    }
    Ok(false)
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
        pvd[128..130].copy_from_slice(&(SECTOR as u16).to_le_bytes());
        let root = file_record(19, SECTOR as u32, "\x00", true);
        pvd[156..156 + root.len()].copy_from_slice(&root);
        put(16, &pvd, &mut image);

        let mut boot = [0u8; SECTOR];
        boot[1..6].copy_from_slice(b"CD001");
        boot[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
        boot[71..75].copy_from_slice(&20u32.to_le_bytes());
        put(17, &boot, &mut image);
        let mut validation = [0u8; 64];
        validation[0] = 1;
        validation[28..30].copy_from_slice(&0x55aau16.to_le_bytes());
        validation[32] = 0x88;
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

    #[test]
    fn detects_windows_layout_without_sources_directory() {
        let entries = vec![
            IsoEntry {
                path: "bootmgr".into(),
                ranges: Vec::new(),
                size: 0,
                is_dir: false,
            },
            IsoEntry {
                path: "boot/boot.wim".into(),
                ranges: Vec::new(),
                size: 0,
                is_dir: false,
            },
        ];
        assert!(looks_windows(&entries));
        let linux = vec![IsoEntry {
            path: "live/vmlinuz".into(),
            ranges: Vec::new(),
            size: 0,
            is_dir: false,
        }];
        assert!(!looks_windows(&linux));
    }

    #[test]
    fn falls_back_to_iso_when_udf_is_corrupt() {
        let mut image = vec![0u8; 24 * SECTOR];
        let mut pvd = [0u8; SECTOR];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[80..84].copy_from_slice(&24u32.to_le_bytes());
        pvd[128..130].copy_from_slice(&(SECTOR as u16).to_le_bytes());
        let root = file_record(20, SECTOR as u32, "\x00", true);
        pvd[156..156 + root.len()].copy_from_slice(&root);
        put(16, &pvd, &mut image);

        // UDF-дескриптор после PVD, но без валидной файловой системы.
        let mut nsr = [0u8; SECTOR];
        nsr[1..6].copy_from_slice(b"NSR02");
        put(17, &nsr, &mut image);

        let record = file_record(21, 512, "HELLO.TXT;1", false);
        put(20, &record, &mut image);

        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().write_all(&image).unwrap();
        let info = inspect(file.path()).unwrap();
        assert!(info.notes.iter().any(|note| note.contains("UDF")));
        let entries = read_entries(file.as_file_mut()).unwrap();
        assert!(entries.iter().any(|entry| entry.path == "HELLO.TXT"));
    }
}

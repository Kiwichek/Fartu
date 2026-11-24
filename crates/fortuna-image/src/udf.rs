use crate::{IsoEntry, SECTOR};
use fortuna_core::{FortunaError, Result};
use hadris_fs::{DirCursor, Extent, FileType, MountOptions, NodeId, sync::FileSystem};
use hadris_storage::{BlockSize, host::FileDevice};
use hadris_udf::{UdfId, sync::UdfFs};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub struct UdfImage {
    pub label: String,
    pub entries: Vec<IsoEntry>,
}

pub fn read(file: &mut File) -> Result<Option<UdfImage>> {
    file.seek(SeekFrom::Start(16 * SECTOR as u64))?;
    let mut sector = [0; SECTOR];
    let mut recognized = false;
    for _ in 0..64 {
        match file.read_exact(&mut sector) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        }
        match &sector[1..6] {
            b"NSR02" | b"NSR03" => {
                recognized = true;
                break;
            }
            b"CD001" | b"BEA01" | b"CDW02" => {}
            _ => break,
        }
    }
    if !recognized {
        return Ok(None);
    }

    let size = file.metadata()?.len();
    let dev =
        FileDevice::with_block_size(file.try_clone()?, BlockSize::new(SECTOR as u32).unwrap())?;
    let mut fs = UdfFs::mount(dev, MountOptions::new()).map_err(invalid)?;
    let label = fs.info().id(UdfId::LogicalVolume).to_string();
    let root = fs.root();
    let mut entries = Vec::new();
    walk(&mut fs, root, "", size, &mut entries, 0)?;
    Ok(Some(UdfImage { label, entries }))
}

fn walk(
    fs: &mut UdfFs<FileDevice>,
    directory: NodeId,
    prefix: &str,
    image_size: u64,
    entries: &mut Vec<IsoEntry>,
    depth: usize,
) -> Result<()> {
    if depth > 16 {
        return Err(invalid("слишком глубокое дерево каталогов"));
    }
    let mut cursor = DirCursor::START;
    while let Some(entry) = fs.readdir(directory, cursor).map_err(invalid)? {
        // UDF-имена могут быть в кодировке ФС, а не в UTF-8. Display заменяет
        // нечитаемые последовательности на U+FFFD и сохраняет остальной путь,
        // вместо того чтобы отклонять весь образ.
        let name = name_of(entry.name());
        if entries.len() >= 20_000 || entry.next_cursor().into_raw() <= cursor.into_raw() {
            return Err(invalid(
                "слишком много записей или повреждён указатель каталога",
            ));
        }
        cursor = entry.next_cursor();
        if name == "." || name == ".." {
            continue;
        }
        let path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs.stat(entry.node()).map_err(invalid)?;
        let is_dir = meta.file_type() == FileType::Dir;
        let size = if is_dir { 0 } else { meta.len() };
        let mut ranges = Vec::new();
        if !is_dir {
            if meta.file_type() != FileType::File {
                return Err(invalid(format!("неподдерживаемый тип файла {path}")));
            }
            let mut position = 0;
            let mut extents = [Extent::new(0, 0); 64];
            while position < size {
                let count = fs
                    .extents(entry.node(), position, &mut extents)
                    .map_err(invalid)?;
                if count == 0 || ranges.len() + count > 4096 {
                    return Err(invalid(format!("неверное число экстентов {path}")));
                }
                for extent in &extents[..count] {
                    let end = extent.offset().checked_add(extent.len());
                    if extent.is_unwritten()
                        || extent.file_offset() != position
                        || extent.is_empty()
                        || extent.len() > size - position
                        || end.is_none_or(|end| end > image_size)
                    {
                        return Err(invalid(format!(
                            "неподдерживаемый или повреждённый экстент {path}"
                        )));
                    }
                    ranges.push(extent.offset()..end.unwrap());
                    position += extent.len();
                }
            }
        }
        entries.push(IsoEntry {
            path: path.clone(),
            ranges,
            size,
            is_dir,
        });
        if is_dir {
            walk(fs, entry.node(), &path, image_size, entries, depth + 1)?;
        }
    }
    Ok(())
}

fn name_of(name: &hadris_fs::Name) -> String {
    name.to_string()
}

fn invalid(error: impl std::fmt::Display) -> FortunaError {
    FortunaError::InvalidImage(format!("UDF: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hadris_fs::{Content, Node, Tree};
    use hadris_storage::MemDevice;
    use hadris_udf::{UdfOptions, plan, sync::write};
    use std::io::Write;

    #[test]
    fn reads_files_from_a_udf_only_image() {
        let mut tree = Tree::new();
        tree.insert(
            "sources/install.wim",
            Node::file(Content::bytes("test-wim")),
        )
        .unwrap();
        tree.insert(
            "efi/boot/bootx64.efi",
            Node::file(Content::bytes("test-efi")),
        )
        .unwrap();
        let options = UdfOptions::new().with_id(UdfId::LogicalVolume, "FORTUNA TEST");
        let size = plan(&tree, &options).unwrap().size();
        let mut disk = vec![0; size as usize];
        write(
            &mut MemDevice::new(disk.as_mut_slice(), BlockSize::new(SECTOR as u32).unwrap()),
            &tree,
            &options,
        )
        .unwrap();

        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&disk).unwrap();
        let info = crate::inspect(file.path()).unwrap();
        assert_eq!(info.kind, fortuna_core::ImageKind::WindowsIso);
        assert_eq!(info.wim_size, Some(8));
        assert!(info.uefi_boot);
        let entries = crate::read_entries(file.as_file_mut()).unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry.path == "sources/install.wim")
            .unwrap();
        let mut data = Vec::new();
        entry
            .reader(file.as_file_mut())
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, b"test-wim");
    }

    #[test]
    fn non_utf8_names_do_not_reject_the_image() {
        let name = hadris_fs::Name::from_bytes(&[0xff, 0xfe, b'A']);
        let converted = name_of(name);
        assert!(converted.contains('\u{fffd}'));
        assert!(converted.ends_with('A'));
    }
}

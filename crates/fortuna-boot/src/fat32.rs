//! Минимальный FAT32-форматтер и копировщик без внешних утилит.
//! Поддерживает короткие и длинные (VFAT LFN) имена, цепочки кластеров,
//! резервные копии загрузочного сектора и FSInfo.

use fortuna_core::{FortunaError, Result};
use std::io::{Read, Seek, SeekFrom, Write};

const SECTOR: u64 = 512;
const END_CHAIN: u32 = 0x0fff_ffff;

struct Node {
    name: String,
    parent: usize,
    is_dir: bool,
    first_cluster: Option<u32>,
    size: u64,
    extent: u64,
    offset: u64,
    short: [u8; 11],
    lfn: Option<Vec<u16>>,
    header_patch: Option<(u16, u16)>,
}

pub struct Fat32Writer<T: Write + Seek> {
    target: T,
    partition_lba: u64,
    partition_sectors: u64,
    spc: u64,
    reserved: u64,
    num_fats: u64,
    fat_sectors: u64,
    data_start: u64,
    clusters: u64,
    fat: Vec<u32>,
    next_free: u32,
    label: [u8; 11],
    volume_id: u32,
    nodes: Vec<Node>,
}

impl<T: Write + Seek> Fat32Writer<T> {
    pub fn new(
        target: T,
        partition_lba: u64,
        partition_sectors: u64,
        label: &str,
    ) -> Result<Self> {
        let spc = choose_cluster_size(partition_sectors);
        let reserved = 32u64;
        let num_fats = 2u64;

        let mut fat_sectors = 1u64;
        let mut clusters = 0u64;
        for _ in 0..8 {
            let data = partition_sectors
                .saturating_sub(reserved + num_fats * fat_sectors);
            clusters = data / spc;
            let needed = ((clusters + 2) * 4 + SECTOR - 1) / SECTOR;
            if needed == fat_sectors {
                break;
            }
            fat_sectors = needed;
        }
        if clusters < 8 {
            return Err(FortunaError::InvalidImage(
                "раздел слишком мал для FAT32".to_string(),
            ));
        }

        let mut label_bytes = [b' '; 11];
        let truncated: String = label.chars().take(11).collect();
        for (index, byte) in truncated.bytes().enumerate() {
            label_bytes[index] = byte.to_ascii_uppercase();
        }

        let mut fat = vec![0u32; (clusters + 2) as usize];
        fat[0] = 0x0fff_fff8;
        fat[1] = 0x0fff_ffff;
        fat[2] = END_CHAIN; // корневой каталог

        let volume_id = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as u32)
            .unwrap_or(0x1234_5678))
            ^ 0x0f0f_0f0f;

        Ok(Self {
            target,
            partition_lba,
            partition_sectors,
            spc,
            reserved,
            num_fats,
            fat_sectors,
            data_start: reserved + num_fats * fat_sectors,
            clusters,
            fat,
            next_free: 3,
            label: label_bytes,
            volume_id,
            nodes: vec![Node {
                name: String::new(),
                parent: 0,
                is_dir: true,
                first_cluster: Some(2),
                size: 0,
                extent: 0,
                offset: 0,
                short: [b' '; 11],
                lfn: None,
                header_patch: None,
            }],
        })
    }

    /// Добавить запись из ISO. Промежуточные каталоги создаются автоматически.
    pub fn add_entry(
        &mut self,
        path: &str,
        size: u64,
        extent: u64,
        offset: u64,
        is_dir: bool,
    ) -> Result<usize> {
        let parts: Vec<&str> = path
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return Ok(0);
        }
        let mut parent = 0usize;
        for (index, part) in parts.iter().enumerate() {
            let last = index + 1 == parts.len();
            let directory = !last || is_dir;
            if let Some(found) = self.nodes.iter().position(|node| {
                node.parent == parent && node.name.eq_ignore_ascii_case(part)
            }) {
                parent = found;
                continue;
            }
            let (short, lfn) = self.make_short_name(parent, part);
            let index = self.nodes.len();
            self.nodes.push(Node {
                name: (*part).to_string(),
                parent,
                is_dir: directory,
                first_cluster: None,
                size: if last && !is_dir { size } else { 0 },
                extent,
                offset,
                short,
                lfn,
                header_patch: None,
            });
            parent = index;
        }
        Ok(parent)
    }

    /// Добавить часть разбитого WIM: в заголовок первой строки записываются
    /// флаг SPANNED, номер части и общее число частей.
    pub fn add_wim_part(
        &mut self,
        path: &str,
        size: u64,
        extent: u64,
        offset: u64,
        part: u16,
        total: u16,
    ) -> Result<()> {
        let index = self.add_entry(path, size, extent, offset, false)?;
        self.nodes[index].header_patch = Some((part, total));
        Ok(())
    }

    fn make_short_name(&self, parent: usize, name: &str) -> ([u8; 11], Option<Vec<u16>>) {
        let ascii = name.chars().all(|c| c.is_ascii());
        let upper = name.to_ascii_uppercase();
        let (stem, ext) = match upper.rsplit_once('.') {
            Some((a, b)) if !a.is_empty() && b.len() <= 3 => (a, b),
            _ => (upper.as_str(), ""),
        };
        let is_83 = ascii
            && stem.len() <= 8
            && ext.len() <= 3
            && stem.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && ext.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());

        let mut short = [b' '; 11];
        if is_83 {
            short[..stem.len()].copy_from_slice(stem.as_bytes());
            short[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
            return (short, None);
        }

        let clean: String = upper
            .chars()
            .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
            .take(6)
            .collect();
        let clean = if clean.is_empty() {
            "FILE".to_string()
        } else {
            clean
        };
        let mut number = 1u32;
        loop {
            let suffix = format!("~{number}");
            let mut candidate = [b' '; 11];
            let base = format!("{clean}{suffix}");
            candidate[..base.len().min(8)].copy_from_slice(&base.as_bytes()[..base.len().min(8)]);
            candidate[8..8 + ext.len().min(3)].copy_from_slice(&ext.as_bytes()[..ext.len().min(3)]);
            let taken = self.nodes.iter().any(|node| {
                node.parent == parent && node.short == candidate
            });
            if !taken {
                return (candidate, Some(name.encode_utf16().collect()));
            }
            number += 1;
        }
    }

    fn alloc_clusters(&mut self, count: u32) -> Result<u32> {
        if self.next_free as u64 + count as u64 > self.clusters + 2 {
            return Err(FortunaError::InvalidImage("FAT32: нет свободных кластеров".to_string()));
        }
        let first = self.next_free;
        for offset in 0..count {
            let cluster = first + offset;
            self.fat[cluster as usize] = if offset + 1 == count {
                END_CHAIN
            } else {
                cluster + 1
            };
        }
        self.next_free += count;
        Ok(first)
    }

    fn cluster_offset(&self, cluster: u32) -> u64 {
        self.partition_lba * SECTOR
            + (self.data_start + (cluster as u64 - 2) * self.spc) * SECTOR
    }

    fn write_at(&mut self, lba: u64, data: &[u8]) -> Result<()> {
        self.target.seek(SeekFrom::Start(lba * SECTOR))?;
        self.target.write_all(data)?;
        Ok(())
    }

    /// Записать Structures FAT32 и все файлы. `iso` — открытый ISO-образ.
    pub fn finalize<R: Read + Seek>(
        &mut self,
        iso: &mut R,
        on_progress: &mut impl FnMut(u64, u64),
    ) -> Result<()> {
        self.write_boot_sectors()?;

        let cluster_bytes = (self.spc * SECTOR) as usize;
        let mut total_bytes = 0u64;
        for node in &self.nodes {
            if !node.is_dir {
                total_bytes += node.size;
            }
        }
        let mut done = 0u64;

        // Pass A: выделить кластеры и скопировать данные файлов.
        let file_indices: Vec<usize> = (1..self.nodes.len())
            .filter(|&index| !self.nodes[index].is_dir)
            .collect();
        for index in file_indices {
            let node = &self.nodes[index];
            let clusters = ((node.size + cluster_bytes as u64 - 1) / cluster_bytes as u64).max(1);
            let first = self.alloc_clusters(clusters as u32)?;
            self.nodes[index].first_cluster = Some(first);
            self.copy_file(iso, index, first, cluster_bytes, &mut done, total_bytes, on_progress)?;
        }

        // Pass B: выделить кластеры под каталоги.
        let dir_indices: Vec<usize> = (0..self.nodes.len())
            .filter(|&index| self.nodes[index].is_dir)
            .collect();
        for &index in &dir_indices {
            if index == 0 {
                continue;
            }
            let child_count = self.nodes.iter().filter(|node| node.parent == index).count() + 2;
            let bytes = (child_count as u64 * 32 + 15) / 16 * 16;
            let clusters = (bytes + cluster_bytes as u64 - 1) / cluster_bytes as u64;
            let first = self.alloc_clusters(clusters.max(1) as u32)?;
            self.nodes[index].first_cluster = Some(first);
        }

        // Pass C: записать содержимое каталогов.
        for index in dir_indices {
            self.write_directory(index, cluster_bytes)?;
        }

        self.write_fat()?;
        self.write_fsinfo()?;
        self.target.flush()?;
        Ok(())
    }

    fn copy_file<R: Read + Seek>(
        &mut self,
        iso: &mut R,
        index: usize,
        first: u32,
        cluster_bytes: usize,
        done: &mut u64,
        total: u64,
        on_progress: &mut impl FnMut(u64, u64),
    ) -> Result<()> {
        let node = &self.nodes[index];
        let mut position = 0u64;
        let mut cluster = first;
        let mut buffer = vec![0u8; cluster_bytes.min(1024 * 1024)];
        while position < node.size {
            let want = buffer.len().min((node.size - position) as usize);
            read_at(
                iso,
                node.extent * 2048 + node.offset + position,
                &mut buffer[..want],
            )?;
            if position == 0 && want >= 44 {
                if let Some((part, total)) = node.header_patch {
                    let flags = u32::from_le_bytes(buffer[16..20].try_into().unwrap());
                    buffer[16..20].copy_from_slice(&(flags | 0x08).to_le_bytes());
                    buffer[40..42].copy_from_slice(&part.to_le_bytes());
                    buffer[42..44].copy_from_slice(&total.to_le_bytes());
                }
            }
            let target_offset = self.cluster_offset(cluster)
                + (position % cluster_bytes as u64);
            self.target.seek(SeekFrom::Start(target_offset))?;
            self.target.write_all(&buffer[..want])?;
            position += want as u64;
            *done += want as u64;
            if position % (cluster_bytes as u64 * 32) == 0 || position == node.size {
                on_progress(*done, total);
            }
            if position % cluster_bytes as u64 == 0 {
                cluster = self.fat[cluster as usize];
                if cluster >= 0x0fff_fff0 {
                    break;
                }
            }
        }
        Ok(())
    }

    fn write_directory(&mut self, index: usize, cluster_bytes: usize) -> Result<()> {
        let mut entries: Vec<[u8; 32]> = Vec::new();
        if index == 0 {
            let mut volume = [0u8; 32];
            volume[..11].copy_from_slice(&self.label);
            volume[11] = 0x08;
            entries.push(volume);
        } else {
            let node = &self.nodes[index];
            let parent_cluster = self.nodes[node.parent].first_cluster.unwrap_or(0);
            entries.push(dot_entry(b".          ", 0x10, node.first_cluster.unwrap()));
            entries.push(dot_entry(b"..         ", 0x10, parent_cluster));
        }

        let children: Vec<usize> = (1..self.nodes.len())
            .filter(|&child| self.nodes[child].parent == index)
            .collect();
        for child in children {
            let node = &self.nodes[child];
            let attr = if node.is_dir { 0x10 } else { 0x20 };
            let cluster = node.first_cluster.unwrap_or(0);
            if let Some(lfn) = &node.lfn {
                let checksum = lfn_checksum(&node.short);
                let chunks = lfn.chunks(13).collect::<Vec<_>>();
                let count = chunks.len().min(20);
                for position in (0..count).rev() {
                    let order = (position as u8 + 1) | if position + 1 == count { 0x40 } else { 0 };
                    entries.push(lfn_entry(order, chunks[position], checksum));
                }
            }
            entries.push(main_entry(&node.short, attr, cluster, node.size.min(u32::MAX as u64) as u32));
        }

        let first = self.nodes[index].first_cluster.unwrap();
        let mut cluster = first;
        let per_cluster = cluster_bytes / 32;
        let mut chunk = Vec::with_capacity(entries.len());
        for entry in entries {
            chunk.push(entry);
            if chunk.len() == per_cluster {
                self.write_cluster(cluster, &chunk, cluster_bytes)?;
                chunk.clear();
                cluster = self.fat[cluster as usize];
                if cluster >= 0x0fff_fff0 {
                    break;
                }
            }
        }
        if !chunk.is_empty() {
            self.write_cluster(cluster, &chunk, cluster_bytes)?;
        }
        Ok(())
    }

    fn write_cluster(&mut self, cluster: u32, entries: &[[u8; 32]], cluster_bytes: usize) -> Result<()> {
        let mut data = vec![0u8; cluster_bytes];
        for (index, entry) in entries.iter().enumerate() {
            data[index * 32..index * 32 + 32].copy_from_slice(entry);
        }
        let offset = self.cluster_offset(cluster);
        self.target.seek(SeekFrom::Start(offset))?;
        self.target.write_all(&data)?;
        Ok(())
    }

    fn write_fat(&mut self) -> Result<()> {
        let mut data = vec![0u8; (self.fat_sectors * SECTOR) as usize];
        for (index, value) in self.fat.iter().enumerate() {
            let offset = index * 4;
            if offset + 4 <= data.len() {
                data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        for fat_index in 0..self.num_fats {
            let lba = self.partition_lba + self.reserved + fat_index * self.fat_sectors;
            self.write_at(lba, &data)?;
        }
        Ok(())
    }

    fn write_boot_sectors(&mut self) -> Result<()> {
        let mut boot = [0u8; 512];
        boot[0..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
        boot[3..11].copy_from_slice(b"MSWIN4.1");
        boot[11..13].copy_from_slice(&512u16.to_le_bytes());
        boot[13] = self.spc as u8;
        boot[14..16].copy_from_slice(&(self.reserved as u16).to_le_bytes());
        boot[16] = self.num_fats as u8;
        boot[21] = 0xf8;
        boot[24..26].copy_from_slice(&63u16.to_le_bytes());
        boot[26..28].copy_from_slice(&255u16.to_le_bytes());
        boot[28..32].copy_from_slice(&(self.partition_lba as u32).to_le_bytes());
        boot[32..36].copy_from_slice(&(self.partition_sectors.min(u32::MAX as u64) as u32).to_le_bytes());
        boot[36..40].copy_from_slice(&(self.fat_sectors as u32).to_le_bytes());
        boot[44..48].copy_from_slice(&2u32.to_le_bytes());
        boot[48..50].copy_from_slice(&1u16.to_le_bytes());
        boot[50..52].copy_from_slice(&6u16.to_le_bytes());
        boot[0x5a..0x5c].copy_from_slice(&[0xeb, 0xfe]); // бесконечный цикл
        boot[0x1c0] = 0x80;
        boot[0x1c2] = 0x29;
        boot[0x1c3..0x1c7].copy_from_slice(&self.volume_id.to_le_bytes());
        boot[0x1c7..0x1d2].copy_from_slice(&self.label);
        boot[0x1d2..0x1da].copy_from_slice(b"FAT32   ");
        boot[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
        self.write_at(self.partition_lba, &boot)?;
        self.write_at(self.partition_lba + 6, &boot)?;
        Ok(())
    }

    fn write_fsinfo(&mut self) -> Result<()> {
        let mut info = [0u8; 512];
        info[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
        info[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
        let free = self.clusters.saturating_sub(self.next_free as u64 - 3);
        info[488..492].copy_from_slice(&(free.min(u32::MAX as u64) as u32).to_le_bytes());
        info[492..496].copy_from_slice(&self.next_free.to_le_bytes());
        info[508..512].copy_from_slice(&0xaa55_0000u32.to_le_bytes());
        self.write_at(self.partition_lba + 1, &info)?;
        self.write_at(self.partition_lba + 7, &info)?;
        Ok(())
    }
}

fn read_at<R: Read + Seek>(reader: &mut R, offset: u64, buffer: &mut [u8]) -> Result<()> {
    reader.seek(SeekFrom::Start(offset))?;
    let mut filled = 0;
    while filled < buffer.len() {
        let read = reader.read(&mut buffer[filled..])?;
        if read == 0 {
            return Err(FortunaError::InvalidImage("ISO оборвался при чтении файла".to_string()));
        }
        filled += read;
    }
    Ok(())
}

fn choose_cluster_size(partition_sectors: u64) -> u64 {
    let mib = partition_sectors / 2048;
    if mib <= 260 {
        1
    } else if mib <= 8 * 1024 {
        8
    } else if mib <= 16 * 1024 {
        16
    } else if mib <= 32 * 1024 {
        32
    } else {
        64
    }
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &byte in short {
        sum = sum.rotate_right(1).wrapping_add(byte);
    }
    sum
}

fn lfn_entry(order: u8, chars: &[u16], checksum: u8) -> [u8; 32] {
    let mut entry = [0xffu8; 32];
    entry[0] = order;
    entry[11] = 0x0f;
    entry[12] = 0;
    entry[13] = checksum;
    entry[26..28].copy_from_slice(&[0xff, 0xff]);
    let slots: [(usize, usize); 3] = [(1, 5), (14, 6), (28, 2)];
    let mut position = 0;
    for (start, capacity) in slots {
        for index in 0..capacity {
            let value = chars.get(position).copied().unwrap_or(0xffff);
            entry[start + index * 2..start + index * 2 + 2].copy_from_slice(&value.to_le_bytes());
            position += 1;
        }
    }
    entry
}

fn dot_entry(name: &[u8; 11], attr: u8, cluster: u32) -> [u8; 32] {
    main_entry(name, attr, cluster, 0)
}

fn main_entry(short: &[u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
    let mut entry = [0u8; 32];
    entry[..11].copy_from_slice(short);
    entry[11] = attr;
    entry[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    entry[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    entry[28..32].copy_from_slice(&size.to_le_bytes());
    entry
}

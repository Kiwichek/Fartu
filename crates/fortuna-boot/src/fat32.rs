//! Минимальный FAT32-форматтер и копировщик без внешних утилит.
//! Поддерживает короткие и длинные (VFAT LFN) имена, цепочки кластеров,
//! резервные копии загрузочного сектора и FSInfo.

use fortuna_core::{FortunaError, Result, WriteTimings};
use fortuna_image::IsoEntry;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const SECTOR: u64 = 512;
const END_CHAIN: u32 = 0x0fff_ffff;
const WRITE_BUFFER_SIZE: usize = 4 * 1024 * 1024;

struct Node {
    name: String,
    parent: usize,
    is_dir: bool,
    first_cluster: Option<u32>,
    size: u64,
    image_entry: Option<IsoEntry>,
    source: Option<PathBuf>,
    short: [u8; 11],
    lfn: Option<Vec<u16>>,
}

impl Node {
    fn with_reader(
        &self,
        iso: &mut File,
        read: impl FnOnce(&mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        if let Some(path) = &self.source {
            read(&mut File::open(path)?)
        } else {
            read(&mut self.image_entry.as_ref().unwrap().reader(iso))
        }
    }
}

struct WriteBlock {
    buffer: Vec<u8>,
    offset: u64,
    len: usize,
    aligned_len: usize,
    read_time: Duration,
}

pub struct Fat32Writer<'a> {
    target: &'a mut std::fs::File,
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

impl<'a> Fat32Writer<'a> {
    pub fn new(
        target: &'a mut std::fs::File,
        partition_lba: u64,
        partition_sectors: u64,
        label: &str,
    ) -> Result<Self> {
        let spc = choose_cluster_size(partition_sectors);
        let reserved = 32u64;
        let num_fats = 2u64;

        if partition_sectors > u32::MAX as u64 {
            return Err(FortunaError::InvalidImage(
                "раздел слишком велик для FAT32".into(),
            ));
        }
        let available = partition_sectors.saturating_sub(reserved);
        let fat_sectors = (available + 2 * spc).div_ceil(128 * spc + num_fats);
        let clusters = available.saturating_sub(num_fats * fat_sectors) / spc;
        if !(65_525..0x0fff_ffee).contains(&clusters) {
            return Err(FortunaError::InvalidImage(
                "размер раздела вне допустимого диапазона FAT32".into(),
            ));
        }

        let mut label_bytes = [b' '; 11];
        for (index, byte) in label.bytes().take(11).enumerate() {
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
                image_entry: None,
                source: None,
                short: [b' '; 11],
                lfn: None,
            }],
        })
    }

    /// Добавить запись из ISO. Промежуточные каталоги создаются автоматически.
    pub fn add_entry(&mut self, entry: IsoEntry, source: Option<PathBuf>) -> Result<()> {
        let IsoEntry {
            path, size, is_dir, ..
        } = &entry;
        let (size, is_dir) = (*size, *is_dir);
        if !is_dir && size > u32::MAX as u64 {
            return Err(FortunaError::InvalidImage(format!(
                "файл слишком велик для FAT32: {path}"
            )));
        }
        let parts: Vec<_> = path.split('/').collect();
        let mut parent = 0usize;
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty()
                || part.len() > 4 * 255
                || part.encode_utf16().count() > 255
                || part.ends_with([' ', '.'])
                || part
                    .chars()
                    .any(|c| c.is_control() || "\"*:<>?\\|".contains(c))
            {
                return Err(FortunaError::InvalidImage(format!(
                    "недопустимое имя FAT32: {path}"
                )));
            }
            let last = index + 1 == parts.len();
            let directory = !last || is_dir;
            if let Some(found) = self
                .nodes
                .iter()
                .position(|node| node.parent == parent && node.name.eq_ignore_ascii_case(part))
            {
                if !directory || !self.nodes[found].is_dir {
                    return Err(FortunaError::InvalidImage(format!(
                        "конфликт имён FAT32: {path}"
                    )));
                }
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
                image_entry: last.then(|| entry.clone()),
                source: if last { source.clone() } else { None },
                short,
                lfn,
            });
            parent = index;
        }
        Ok(())
    }

    fn make_short_name(&self, parent: usize, name: &str) -> ([u8; 11], Option<Vec<u16>>) {
        let ascii = name.is_ascii();
        let upper = name.to_ascii_uppercase();
        let (stem, ext) = match upper.rsplit_once('.') {
            Some((a, b)) if !a.is_empty() && b.len() <= 3 => (a, b),
            _ => (upper.as_str(), ""),
        };
        let is_83 = ascii
            && stem.len() <= 8
            && ext.len() <= 3
            && stem
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && ext
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());

        let mut short = [b' '; 11];
        if is_83 {
            short[..stem.len()].copy_from_slice(stem.as_bytes());
            short[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
            if !self
                .nodes
                .iter()
                .any(|node| node.parent == parent && node.short == short)
            {
                let long = (name != upper).then(|| name.encode_utf16().collect());
                return (short, long);
            }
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
            let base = format!("{}{suffix}", &clean[..clean.len().min(8 - suffix.len())]);
            candidate[..base.len().min(8)].copy_from_slice(&base.as_bytes()[..base.len().min(8)]);
            candidate[8..8 + ext.len().min(3)].copy_from_slice(&ext.as_bytes()[..ext.len().min(3)]);
            let taken = self
                .nodes
                .iter()
                .any(|node| node.parent == parent && node.short == candidate);
            if !taken {
                return (candidate, Some(name.encode_utf16().collect()));
            }
            number += 1;
        }
    }

    fn alloc_clusters(&mut self, count: u32) -> Result<u32> {
        if self.next_free as u64 + count as u64 > self.clusters + 2 {
            return Err(FortunaError::InvalidImage(
                "FAT32: нет свободных кластеров".to_string(),
            ));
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
        self.partition_lba * SECTOR + (self.data_start + (cluster as u64 - 2) * self.spc) * SECTOR
    }

    fn write_at(&mut self, lba: u64, data: &[u8]) -> Result<()> {
        self.target.seek(SeekFrom::Start(lba * SECTOR))?;
        self.target.write_all(data)?;
        Ok(())
    }

    /// Выделить место для файлов и записей каталогов до первой записи на диск.
    pub fn allocate(&mut self) -> Result<()> {
        let cluster_bytes = self.spc * SECTOR;
        let mut directory_slots = vec![2u64; self.nodes.len()];
        directory_slots[0] = 1;
        for node in &self.nodes[1..] {
            directory_slots[node.parent] += 1 + node
                .lfn
                .as_ref()
                .map_or(0, |name| name.len().div_ceil(13) as u64);
        }
        for (index, slots) in directory_slots.into_iter().enumerate() {
            let node = &self.nodes[index];
            let bytes = if node.is_dir { slots * 32 } else { node.size };
            let count = bytes.div_ceil(cluster_bytes) as u32;
            if index == 0 {
                if count > 1 {
                    self.fat[2] = self.alloc_clusters(count - 1)?;
                }
            } else if count > 0 {
                self.nodes[index].first_cluster = Some(self.alloc_clusters(count)?);
            }
        }
        Ok(())
    }

    pub fn finish(
        &mut self,
        iso: &mut std::fs::File,
        verify: bool,
        timings: &mut WriteTimings,
        on_progress: &mut impl FnMut(bool, u64, u64) -> Result<()>,
    ) -> Result<u64> {
        let metadata_started = Instant::now();
        self.write_boot_sectors()?;
        let boot_elapsed = metadata_started.elapsed();
        let total = self
            .nodes
            .iter()
            .filter(|node| !node.is_dir)
            .map(|node| node.size)
            .sum();
        self.copy_files(iso, total, timings, on_progress)?;
        let metadata_started = Instant::now();
        let cluster_bytes = (self.spc * SECTOR) as usize;
        for index in 0..self.nodes.len() {
            if self.nodes[index].is_dir {
                self.write_directory(index, cluster_bytes)?;
            }
        }
        self.write_fat()?;
        self.write_fsinfo()?;
        timings.metadata = Some(boot_elapsed + metadata_started.elapsed());
        let sync_started = Instant::now();
        self.target.sync_all()?;
        timings.sync += sync_started.elapsed();
        if verify {
            let verify_started = Instant::now();
            self.verify_files(iso, total, on_progress)?;
            timings.verification = Some(verify_started.elapsed());
        }
        Ok(total)
    }

    fn copy_files(
        &mut self,
        iso: &mut File,
        total: u64,
        timings: &mut WriteTimings,
        on_progress: &mut impl FnMut(bool, u64, u64) -> Result<()>,
    ) -> Result<()> {
        on_progress(false, 0, total)?;
        if total == 0 {
            return Ok(());
        }

        let data_offset = self.cluster_offset(2);
        let cluster_bytes = self.spc * SECTOR;
        let nodes = &self.nodes;
        let target = &mut *self.target;
        std::thread::scope(|scope| {
            let (recycle, available) = mpsc::sync_channel(2);
            let (filled, ready) = mpsc::sync_channel(2);
            for _ in 0..2 {
                // The receiver is still owned by this scope.
                recycle.send(vec![0; WRITE_BUFFER_SIZE]).unwrap();
            }

            let reader =
                std::thread::Builder::new().spawn_scoped(scope, move || -> Result<()> {
                    for node in nodes.iter().filter(|node| !node.is_dir && node.size > 0) {
                        let cluster = u64::from(node.first_cluster.unwrap());
                        let mut offset = data_offset + (cluster - 2) * cluster_bytes;
                        let mut remaining = node.size;
                        node.with_reader(iso, |source| {
                            while remaining > 0 {
                                let Ok(mut buffer) = available.recv() else {
                                    break;
                                };
                                let len = remaining.min(WRITE_BUFFER_SIZE as u64) as usize;
                                let aligned_len = len.next_multiple_of(SECTOR as usize);
                                let started = Instant::now();
                                source.read_exact(&mut buffer[..len])?;
                                let read_time = started.elapsed();
                                buffer[len..aligned_len].fill(0);
                                let block = WriteBlock {
                                    buffer,
                                    offset,
                                    len,
                                    aligned_len,
                                    read_time,
                                };
                                if filled.send(block).is_err() {
                                    break;
                                }
                                remaining -= len as u64;
                                offset += aligned_len as u64;
                            }
                            Ok(())
                        })?;
                        if remaining > 0 {
                            break; // The writer stopped and closed the channels.
                        }
                    }
                    Ok(())
                })?;

            let written = (|| -> Result<()> {
                let mut done = 0;
                let mut next_offset = None;
                for block in &ready {
                    timings.source_read += block.read_time;
                    if next_offset != Some(block.offset) {
                        target.seek(SeekFrom::Start(block.offset))?;
                    }
                    let started = Instant::now();
                    target.write_all(&block.buffer[..block.aligned_len])?;
                    timings.target_write += started.elapsed();
                    next_offset = Some(block.offset + block.aligned_len as u64);
                    done += block.len as u64;
                    on_progress(false, done, total)?;
                    // The reader can exit after submitting the final block.
                    let _ = recycle.send(block.buffer);
                }
                Ok(())
            })();
            // Unblock the reader on cancellation or a failed target write before joining.
            drop(ready);
            drop(recycle);
            let read = reader
                .join()
                .map_err(|_| io::Error::other("ISO reader thread panicked"));
            written?;
            read?
        })
    }

    fn verify_files(
        &mut self,
        iso: &mut File,
        total: u64,
        on_progress: &mut impl FnMut(bool, u64, u64) -> Result<()>,
    ) -> Result<()> {
        let mut expected = vec![0; 1024 * 1024];
        let mut actual = vec![0; expected.len()];
        let mut done = 0;
        let mut last_emit = Instant::now();
        on_progress(true, done, total)?;
        for node in self
            .nodes
            .iter()
            .filter(|node| !node.is_dir && node.size > 0)
        {
            let first = node.first_cluster.unwrap();
            self.target
                .seek(SeekFrom::Start(self.cluster_offset(first)))?;
            node.with_reader(iso, |source| {
                let mut remaining = node.size;
                while remaining > 0 {
                    let len = remaining.min(expected.len() as u64) as usize;
                    let aligned = len.next_multiple_of(SECTOR as usize);
                    source.read_exact(&mut expected[..len])?;
                    self.target.read_exact(&mut actual[..aligned])?;
                    if actual[..len] != expected[..len] {
                        return Err(FortunaError::InvalidImage(format!(
                            "данные файла {} на диске отличаются от образа",
                            node.name
                        )));
                    }
                    remaining -= len as u64;
                    done += len as u64;
                    if last_emit.elapsed() >= Duration::from_millis(100) || remaining == 0 {
                        on_progress(true, done, total)?;
                        last_emit = Instant::now();
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn write_directory(&mut self, index: usize, cluster_bytes: usize) -> Result<()> {
        let mut entries: Vec<[u8; 32]> = Vec::new();
        if index == 0 {
            entries.push(main_entry(&self.label, 0x08, 0, 0));
        } else {
            let node = &self.nodes[index];
            let parent_cluster = if node.parent == 0 {
                0
            } else {
                self.nodes[node.parent].first_cluster.unwrap()
            };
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
                let count = chunks.len();
                for position in (0..count).rev() {
                    let order = (position as u8 + 1) | if position + 1 == count { 0x40 } else { 0 };
                    entries.push(lfn_entry(order, chunks[position], checksum));
                }
            }
            entries.push(main_entry(&node.short, attr, cluster, node.size as u32));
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

    fn write_cluster(
        &mut self,
        cluster: u32,
        entries: &[[u8; 32]],
        cluster_bytes: usize,
    ) -> Result<()> {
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
        boot[32..36]
            .copy_from_slice(&(self.partition_sectors.min(u32::MAX as u64) as u32).to_le_bytes());
        boot[36..40].copy_from_slice(&(self.fat_sectors as u32).to_le_bytes());
        boot[44..48].copy_from_slice(&2u32.to_le_bytes());
        boot[48..50].copy_from_slice(&1u16.to_le_bytes());
        boot[50..52].copy_from_slice(&6u16.to_le_bytes());
        boot[90..96].copy_from_slice(&[0xcd, 0x18, 0xfa, 0xf4, 0xeb, 0xfd]);
        boot[64] = 0x80;
        boot[66] = 0x29;
        boot[67..71].copy_from_slice(&self.volume_id.to_le_bytes());
        boot[71..82].copy_from_slice(&self.label);
        boot[82..90].copy_from_slice(b"FAT32   ");
        boot[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
        self.write_at(self.partition_lba, &boot)?;
        self.write_at(self.partition_lba + 6, &boot)?;
        Ok(())
    }

    fn write_fsinfo(&mut self) -> Result<()> {
        let mut info = [0u8; 512];
        info[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
        info[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
        let free = self.clusters.saturating_sub(self.next_free as u64 - 2);
        info[488..492].copy_from_slice(&(free.min(u32::MAX as u64) as u32).to_le_bytes());
        let next_free = if free > 0 { self.next_free } else { u32::MAX };
        info[492..496].copy_from_slice(&next_free.to_le_bytes());
        info[508..512].copy_from_slice(&0xaa55_0000u32.to_le_bytes());
        self.write_at(self.partition_lba + 1, &info)?;
        self.write_at(self.partition_lba + 7, &info)?;
        Ok(())
    }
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
    entry[26..28].fill(0);
    let slots: [(usize, usize); 3] = [(1, 5), (14, 6), (28, 2)];
    let mut position = 0;
    for (start, capacity) in slots {
        for index in 0..capacity {
            let value = chars
                .get(position)
                .copied()
                .unwrap_or(if position == chars.len() { 0 } else { 0xffff });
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
    // Sources without timestamps get the first valid FAT date, 1980-01-01.
    // A zero modification date has invalid month and day fields.
    let date = 0x0021u16.to_le_bytes();
    for offset in [16, 18, 24] {
        entry[offset..offset + 2].copy_from_slice(&date);
    }
    entry[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    entry[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    entry[28..32].copy_from_slice(&size.to_le_bytes());
    entry
}

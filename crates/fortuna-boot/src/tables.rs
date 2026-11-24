//! MBR/GPT-таблицы разделов. Только прямая запись секторов, без внешних утилит.

use fortuna_core::{FortunaError, PartitionScheme, Result};
use std::io::{Seek, SeekFrom, Write};

pub const SECTOR: u64 = 512;

const BASIC_DATA_GUID: [u8; 16] = [
    0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7,
];

const ESP_GUID: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];

fn write_at<T: Write + Seek>(target: &mut T, lba: u64, data: &[u8]) -> Result<()> {
    target.seek(SeekFrom::Start(lba * SECTOR))?;
    target.write_all(data)?;
    Ok(())
}

fn zero_range<T: Write + Seek>(target: &mut T, start_lba: u64, sectors: u64) -> Result<()> {
    let zeros = vec![0u8; 64 * SECTOR as usize];
    let mut left = sectors;
    let mut lba = start_lba;
    while left > 0 {
        let chunk = left.min(64);
        write_at(target, lba, &zeros[..(chunk * SECTOR) as usize])?;
        lba += chunk;
        left -= chunk;
    }
    Ok(())
}

fn put_u32(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(buffer: &mut [u8], offset: usize, value: u64) {
    buffer[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

pub fn layout(scheme: PartitionScheme, total: u64) -> Result<(u64, u64)> {
    let start = 2048;
    let reserved_tail = 33;
    let size = total.saturating_sub(start + reserved_tail);
    if size == 0
        || size > u32::MAX as u64
        || (scheme == PartitionScheme::Mbr && total > u32::MAX as u64 + 1)
    {
        return Err(FortunaError::InvalidImage(
            "неподдерживаемый размер диска".into(),
        ));
    }
    Ok((start, size))
}

/// Создать MBR с FAT32-разделом, выровненным по 1 МиБ.
pub fn write_mbr<T: Write + Seek>(target: &mut T, total_sectors: u64) -> Result<(u64, u64)> {
    let (start, size) = layout(PartitionScheme::Mbr, total_sectors)?;
    let mut mbr = [0u8; 512];
    let entry = &mut mbr[0x1be..0x1ce];
    entry[4] = 0x0c; // FAT32 LBA
    entry[5] = 0xfe;
    entry[6] = 0xff;
    entry[7] = 0xff;
    put_u32(entry, 8, start as u32);
    put_u32(entry, 12, size as u32);
    mbr[0x1fe] = 0x55;
    mbr[0x1ff] = 0xaa;

    write_at(target, 0, &mbr)?;
    zero_range(target, 1, start - 1)?;
    zero_range(target, total_sectors - 33, 33)?;
    Ok((start, size))
}

/// Создать GPT с одним FAT32-разделом и защитным MBR.
pub fn write_gpt<T: Write + Seek>(
    target: &mut T,
    total_sectors: u64,
    esp: bool,
) -> Result<(u64, u64)> {
    let (start, size) = layout(PartitionScheme::Gpt, total_sectors)?;
    let last = total_sectors - 1;
    let last_usable = start + size - 1;

    // Protective MBR.
    let mut pmbr = [0u8; 512];
    let entry = &mut pmbr[0x1be..0x1ce];
    entry[4] = 0xee;
    put_u32(entry, 8, 1);
    put_u32(entry, 12, (last.min(u32::MAX as u64)) as u32);
    pmbr[0x1fe] = 0x55;
    pmbr[0x1ff] = 0xaa;
    write_at(target, 0, &pmbr)?;

    // Массив записей (128 entries × 128 bytes).
    let mut entries = vec![0u8; 128 * 128];
    let partition = &mut entries[0..128];
    partition[0..16].copy_from_slice(if esp { &ESP_GUID } else { &BASIC_DATA_GUID });
    partition[16..32].copy_from_slice(&uuid::Uuid::new_v4().to_bytes_le());
    put_u64(partition, 32, start);
    put_u64(partition, 40, last_usable);
    let name = "Fortuna".encode_utf16().flat_map(u16::to_le_bytes);
    for (index, byte) in name.enumerate() {
        partition[56 + index] = byte;
    }

    let entries_crc = crc32fast::hash(&entries);
    let disk_guid = uuid::Uuid::new_v4().to_bytes_le();

    let build_header = |primary: bool| -> [u8; 512] {
        let mut header = [0u8; 512];
        header[0..8].copy_from_slice(b"EFI PART");
        put_u32(&mut header, 8, 0x0001_0000);
        put_u32(&mut header, 12, 92);
        put_u64(&mut header, 24, if primary { 1 } else { last });
        put_u64(&mut header, 32, if primary { last } else { 1 });
        put_u64(&mut header, 40, 34);
        put_u64(&mut header, 48, last_usable);
        header[56..72].copy_from_slice(&disk_guid);
        put_u64(&mut header, 72, if primary { 2 } else { last - 32 });
        put_u32(&mut header, 80, 128);
        put_u32(&mut header, 84, 128);
        put_u32(&mut header, 88, entries_crc);
        let crc = crc32fast::hash(&header[..92]);
        put_u32(&mut header, 16, crc);
        header
    };

    let primary = build_header(true);
    let backup = build_header(false);
    write_at(target, 1, &primary)?;
    write_at(target, 2, &entries)?;
    write_at(target, last, &backup)?;
    write_at(target, last - 32, &entries)?;
    Ok((start, size))
}

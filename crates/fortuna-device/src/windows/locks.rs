use super::{open, query_length};
use fortuna_core::{FortunaError, Result};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_NO_MORE_FILES, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{FindFirstVolumeW, FindNextVolumeW, FindVolumeClose};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_EXTENT, DISK_GEOMETRY, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME,
    IOCTL_DISK_GET_DRIVE_GEOMETRY, IOCTL_DISK_UPDATE_PROPERTIES, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    STORAGE_DEVICE_NUMBER, VOLUME_DISK_EXTENTS,
};

const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

struct VolumeSearch(HANDLE);

impl Drop for VolumeSearch {
    fn drop(&mut self) {
        unsafe { FindVolumeClose(self.0) };
    }
}

pub fn lock_target(path: &Path, expected_size: u64) -> Result<Vec<File>> {
    let path = path
        .to_str()
        .ok_or_else(|| FortunaError::DeviceNotFound(path.display().to_string()))?;
    let number: u32 = path
        .get(r"\\.\PhysicalDrive".len()..)
        .and_then(|number| number.parse().ok())
        .ok_or_else(|| FortunaError::DeviceNotFound(path.to_string()))?;
    let disk = open_file(path, GENERIC_READ)?;
    if expected_size == 0 || query_length(disk.as_raw_handle()) != expected_size {
        return Err(FortunaError::DeviceNotFound(path.to_string()));
    }
    let mut geometry = DISK_GEOMETRY::default();
    query(
        &disk,
        IOCTL_DISK_GET_DRIVE_GEOMETRY,
        std::slice::from_mut(&mut geometry),
    )?;
    if geometry.BytesPerSector != 512 {
        return Err(FortunaError::NotImplemented(
            "логический сектор диска должен быть 512 байт",
        ));
    }

    let mut name = [0u16; 1024];
    let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
            Ok(Vec::new())
        } else {
            Err(error.into())
        };
    }
    let _search = VolumeSearch(find);
    let mut volumes = Vec::new();
    loop {
        let length = name
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(name.len());
        let volume = std::ffi::OsString::from_wide(&name[..length]);
        let volume = volume.to_string_lossy();
        let volume = volume.trim_end_matches('\\');
        let probe = open_file(volume, 0)?;
        if on_disk(&probe, number)? {
            let handle = open_file(volume, GENERIC_READ | GENERIC_WRITE)?;
            query::<u8>(&handle, FSCTL_LOCK_VOLUME, &mut []).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("не удалось заблокировать том {volume}: {error}"),
                )
            })?;
            query::<u8>(&handle, FSCTL_DISMOUNT_VOLUME, &mut []).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("не удалось размонтировать том {volume}: {error}"),
                )
            })?;
            volumes.push(handle);
        }
        if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(error.into());
        }
    }
    Ok(volumes)
}

pub fn refresh_target(path: &Path) -> io::Result<()> {
    let path = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let disk = open_file(path, GENERIC_READ | GENERIC_WRITE)?;
    query::<u8>(&disk, IOCTL_DISK_UPDATE_PROPERTIES, &mut [])?;
    Ok(())
}

fn on_disk(volume: &File, number: u32) -> io::Result<bool> {
    // The first field is a count followed by alignment padding and DISK_EXTENT records.
    let offset = std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents);
    let record = std::mem::size_of::<DISK_EXTENT>();
    let mut bytes = vec![0u64; (offset + record * 8).div_ceil(8)];
    loop {
        match query(volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut bytes) {
            Ok(returned) => {
                let count = bytes[0] as u32 as usize;
                if returned < offset || count > (returned - offset) / record {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid volume extents",
                    ));
                }
                let base = bytes.as_ptr().cast::<u8>();
                return Ok((0..count).any(|i| unsafe {
                    base.add(offset + i * record)
                        .cast::<DISK_EXTENT>()
                        .read_unaligned()
                        .DiskNumber
                        == number
                }));
            }
            Err(error) if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) => {
                let count = bytes[0] as u32 as usize;
                if count > 4096 {
                    return Err(error);
                }
                let needed = (offset + count * record).div_ceil(8);
                if needed <= bytes.len() {
                    return Err(error);
                }
                bytes.resize(needed, 0);
            }
            Err(error) if matches!(error.raw_os_error(), Some(1 | 21 | 50)) => {
                // Older removable devices and optical drives may not expose disk extents.
                let mut device = STORAGE_DEVICE_NUMBER::default();
                return match query(
                    volume,
                    IOCTL_STORAGE_GET_DEVICE_NUMBER,
                    std::slice::from_mut(&mut device),
                ) {
                    Ok(_) => Ok(device.DeviceType == 7 && device.DeviceNumber == number),
                    Err(_) if error.raw_os_error() == Some(21) => Ok(false),
                    Err(_) => Err(error),
                };
            }
            Err(error) => return Err(error),
        }
    }
}

fn open_file(path: &str, access: u32) -> io::Result<File> {
    open(path, access)
        .map(|handle| unsafe { File::from_raw_handle(handle) })
        .ok_or_else(io::Error::last_os_error)
}

fn query<T>(file: &File, control: u32, buffer: &mut [T]) -> io::Result<usize> {
    let mut returned = 0;
    let output = if buffer.is_empty() {
        ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    let result = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            control,
            ptr::null(),
            0,
            output,
            std::mem::size_of_val(buffer) as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(returned as usize)
}

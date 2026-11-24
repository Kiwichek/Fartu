//! Перечисление физических устройств. По умолчанию только съёмные.

use fortuna_core::{DeviceInfo, Result};

/// Получить список дисков, доступных для записи.
pub fn list_devices(include_internal: bool) -> Result<Vec<DeviceInfo>> {
    let mut devices = platform_devices(include_internal)?;
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(devices)
}

#[cfg(windows)]
fn platform_devices(include_internal: bool) -> Result<Vec<DeviceInfo>> {
    windows::list(include_internal)
}

#[cfg(target_os = "linux")]
fn platform_devices(include_internal: bool) -> Result<Vec<DeviceInfo>> {
    linux::list(include_internal)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_devices(_include_internal: bool) -> Result<Vec<DeviceInfo>> {
    Ok(Vec::new())
}

#[cfg(windows)]
mod windows {
    use fortuna_core::{DeviceInfo, Result};
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002d_1400;
    const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405c;

    pub fn list(include_internal: bool) -> Result<Vec<DeviceInfo>> {
        let mut devices = Vec::new();
        for index in 0..32 {
            let path = format!(r"\\.\PhysicalDrive{index}");
            // Полный доступ нужен только для запроса размера; без прав
            // всё равно показываем диск, размер останется нулевым.
            let full_access = open(&path, GENERIC_READ);
            let handle = full_access.or_else(|| open(&path, 0));
            let Some(handle) = handle else { continue };
            let descriptor = query_descriptor(handle);
            let size = if full_access.is_some() {
                query_length(handle)
            } else {
                0
            };
            unsafe { CloseHandle(handle) };

            let Some((removable, bus_id, vendor, product)) = descriptor else {
                continue;
            };
            if !removable && !include_internal {
                continue;
            }
            let name = [vendor, product]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            devices.push(DeviceInfo {
                id: format!("physical:{index}"),
                path: path.into(),
                name: if name.is_empty() {
                    format!("PhysicalDrive{index}")
                } else {
                    name
                },
                size,
                removable,
                bus: bus_name(bus_id),
            });
        }
        Ok(devices)
    }

    fn open(path: &str, desired_access: u32) -> Option<HANDLE> {
        let wide: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                desired_access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then_some(handle)
    }

    /// STORAGE_DEVICE_DESCRIPTOR: RemovableMedia — смещение 10, BusType — 28.
    fn query_descriptor(handle: HANDLE) -> Option<(bool, u32, String, String)> {
        // sizeof(STORAGE_PROPERTY_QUERY) == 12: PropertyId, QueryType и
        // AdditionalParameters[1] с выравниванием до 4 байт.
        let query = [0u8; 12];
        let mut buffer = [0u8; 1024];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                query.as_ptr() as *const c_void,
                query.len() as u32, // 12
                buffer.as_mut_ptr() as *mut c_void,
                buffer.len() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 || (returned as usize) < 36 {
            return None;
        }
        let vendor = string_at(&buffer, u32::from_ne_bytes(buffer[12..16].try_into().unwrap()));
        let product = string_at(&buffer, u32::from_ne_bytes(buffer[16..20].try_into().unwrap()));
        Some((
            buffer[10] != 0,
            u32::from_ne_bytes(buffer[28..32].try_into().unwrap()),
            vendor,
            product,
        ))
    }

    fn query_length(handle: HANDLE) -> u64 {
        let mut length = [0u8; 16];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_DISK_GET_LENGTH_INFO,
                ptr::null(),
                0,
                length.as_mut_ptr() as *mut c_void,
                length.len() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            0
        } else {
            u64::from_ne_bytes(length[0..8].try_into().unwrap())
        }
    }

    fn string_at(buffer: &[u8], offset: u32) -> String {
        if offset == 0 || offset as usize >= buffer.len() {
            return String::new();
        }
        let rest = &buffer[offset as usize..];
        let end = rest.iter().position(|byte| *byte == 0).unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).trim().to_string()
    }

    fn bus_name(id: u32) -> String {
        match id {
            1 => "SCSI".to_string(),
            3 => "USB".to_string(),
            4 => "IEEE 1394".to_string(),
            7 => "ATA".to_string(),
            9 => "SAS".to_string(),
            11 => "NVMe".to_string(),
            0 => "неизвестно".to_string(),
            other => format!("шина {other}"),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use fortuna_core::{DeviceInfo, Result};
    use std::fs;
    use std::path::Path;

    pub fn list(include_internal: bool) -> Result<Vec<DeviceInfo>> {
        let mut devices = Vec::new();
        let entries = fs::read_dir("/sys/class/block")?;
        for entry in entries {
            let entry = entry?;
            let sys_path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if sys_path.join("partition").exists() {
                continue;
            }
            let removable = fs::read_to_string(sys_path.join("removable"))
                .is_ok_and(|text| text.trim() == "1");
            if !removable && !include_internal {
                continue;
            }
            let size = fs::read_to_string(sys_path.join("size"))
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(0)
                * 512;
            let model = model_of(&sys_path).unwrap_or_default();
            devices.push(DeviceInfo {
                id: format!("block:{name}"),
                path: Path::new("/dev").join(&name),
                name: if model.is_empty() {
                    name.clone()
                } else {
                    format!("{name} — {model}")
                },
                size,
                removable,
                bus: if removable { "USB" } else { "внутренний" }.to_string(),
            });
        }
        Ok(devices)
    }

    fn model_of(sys_path: &Path) -> Option<String> {
        let text = fs::read_to_string(sys_path.join("device/model")).ok()?;
        let model = text.trim();
        (!model.is_empty()).then(|| model.to_string())
    }
}

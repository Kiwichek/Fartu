//! Работа с правами: проверка и перезапуск от администратора/root.
//! GUI остаётся обычным процессом; привилегии нужны только на время записи.

use fortuna_core::{FortunaError, Result};

/// Проверка наличия прав на запись физических дисков.
#[cfg(windows)]
pub fn is_elevated() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[cfg(target_os = "linux")]
pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn is_elevated() -> bool {
    false
}

/// Перезапустить программу с повышенными правами, сохранив аргументы.
/// После успешного вызова текущий процесс должен завершиться.
#[cfg(windows)]
pub fn elevate(args: &[String]) -> Result<()> {
    use std::ffi::OsStr;
    use std::ptr;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let executable = std::env::current_exe()?;
    let parameters = args
        .iter()
        .map(|arg| format!("\"{}\"", arg.replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(" ");
    let file = wide(OsStr::new(&executable));
    let params = wide(OsStr::new(&parameters));
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            wide(OsStr::new("runas")).as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            ptr::null(),
            5, // SW_SHOW
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(FortunaError::PermissionDenied)
    }
}

#[cfg(windows)]
fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "linux")]
pub fn elevate(args: &[String]) -> Result<()> {
    use std::process::Command;

    let executable = std::env::current_exe()?;
    for helper in ["pkexec", "sudo"] {
        match Command::new(helper).arg(&executable).args(args).spawn() {
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(FortunaError::PermissionDenied)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn elevate(_args: &[String]) -> Result<()> {
    Err(FortunaError::PermissionDenied)
}

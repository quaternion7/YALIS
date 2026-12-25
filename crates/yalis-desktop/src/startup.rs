use std::{io, path::PathBuf};
pub fn log_directory() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Yalis/logs")
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/state")
            })
            .join("yalis/logs")
    }
}
#[cfg(windows)]
pub fn configure(enabled: bool) -> io::Result<()> {
    use windows_sys::Win32::System::Registry::*;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    // SAFETY: Only this interactive user's fixed Run value, never another user's
    // hive or a service command. No administrator privilege is required.
    unsafe {
        let mut key = std::ptr::null_mut();
        let mut disposition = 0;
        let code = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(r"Software\Microsoft\Windows\CurrentVersion\Run").as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            &mut disposition,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let code = if enabled {
            let value = wide(&format!(
                "\"{}\" --minimized",
                std::env::current_exe()?.display()
            ));
            RegSetValueExW(
                key,
                wide("YALIS").as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(key, wide("YALIS").as_ptr())
        };
        RegCloseKey(key);
        if code == 0 || !enabled && code == 2 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }
}
#[cfg(not(windows))]
pub fn configure(enabled: bool) -> io::Result<()> {
    let result = std::process::Command::new("systemctl")
        .args([
            "--user",
            if enabled { "enable" } else { "disable" },
            "yalis-tray.service",
        ])
        .output()?;
    if result.status.success() {
        Ok(())
    } else {
        Err(io::Error::other("Check the installed YALIS tray service"))
    }
}

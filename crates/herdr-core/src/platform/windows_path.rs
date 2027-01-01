//! The PATH of the user, which new programs get from the registry.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is open, and nobody uses it after this.
        unsafe { RegCloseKey(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text).encode_wide().chain([0]).collect()
}

fn checked(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code.cast_signed())) }
}

/// Puts `to` in the place of `from`. A PATH without `from` stays as it is.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let name = wide("Path");
    let mut key: HKEY = null_mut();
    // SAFETY: the texts end with a zero, and the call only fills the key.
    checked(unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, wide("Environment").as_ptr(), 0, KEY_QUERY_VALUE | KEY_SET_VALUE, &raw mut key)
    })?;
    let key = Key(key);
    let (mut kind, mut size) = (0, 0);
    // SAFETY: without a buffer, the call only tells the type and the size.
    let code = unsafe { RegQueryValueExW(key.0, name.as_ptr(), null(), &raw mut kind, null_mut(), &raw mut size) };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    checked(code)?;
    if kind != REG_SZ && kind != REG_EXPAND_SZ {
        return Ok(());
    }
    let mut value = vec![0u16; (size as usize).div_ceil(2)];
    // SAFETY: the buffer has the size that the call gets.
    checked(unsafe {
        RegQueryValueExW(key.0, name.as_ptr(), null(), &raw mut kind, value.as_mut_ptr().cast(), &raw mut size)
    })?;
    value.truncate(value.iter().position(|&unit| unit == 0).unwrap_or(value.len()));
    // Another program can have put a text there that is no Unicode. It must stay whole.
    let Ok(path) = String::from_utf16(&value) else { return Ok(()) };
    let Some(new) = replaced(&path, &from.to_string_lossy(), &to.to_string_lossy()) else { return Ok(()) };
    let new = wide(&new);
    let bytes = u32::try_from(new.len() * 2).map_err(io::Error::other)?;
    // SAFETY: the text has this many bytes, with the zero at its end.
    checked(unsafe { RegSetValueExW(key.0, name.as_ptr(), 0, kind, new.as_ptr().cast(), bytes) })?;
    // The desktop reads the new PATH and gives it to the programs that it starts.
    // SAFETY: the text lives until the call returns.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            wide("Environment").as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            null_mut(),
        )
    };
    Ok(())
}

fn replaced(path: &str, from: &str, to: &str) -> Option<String> {
    let plain = |folder: &str| folder.trim().trim_end_matches('\\').to_lowercase();
    let is_from = |folder: &&str| plain(folder) == plain(from);
    path.split(';').find(is_from)?;
    Some(path.split(';').map(|folder| if is_from(&folder) { to } else { folder }).collect::<Vec<_>>().join(";"))
}

#[cfg(test)]
mod tests {
    use super::replaced;

    #[test]
    fn only_the_folder_of_the_core_changes() {
        let path = r"%USERPROFILE%\bin;C:\Programs\Herdr-Core\;C:\Programs\herdr-core-2";
        let new = replaced(path, r"C:\Programs\herdr-core", r"C:\Programs\circus-core");
        assert_eq!(new.as_deref(), Some(r"%USERPROFILE%\bin;C:\Programs\circus-core;C:\Programs\herdr-core-2"));
        assert_eq!(replaced(r"C:\bin", r"C:\Programs\herdr-core", r"C:\new"), None);
    }
}

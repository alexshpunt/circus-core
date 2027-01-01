//! Who may use the pipes and the folders of Circus Core on Windows, and which file a program is. The core and the agent
//! host share this.
#![cfg(windows)]

use std::ffi::OsStr;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, HANDLE, LocalFree};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::BOOL;

pub fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

pub fn check(ok: BOOL) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The file that Windows starts for this name: `path` is PATH, and `exts` is PATHEXT. npm installs programs as `.cmd`.
pub fn resolve(program: &str, path: &str, exts: &str) -> Option<PathBuf> {
    let with_exts = |base: PathBuf| -> Option<PathBuf> {
        if base.extension().is_some() && base.is_file() {
            return Some(base);
        }
        exts.split(';')
            .filter(|e| !e.is_empty())
            .map(|e| PathBuf::from(format!("{}{e}", base.display())))
            .find(|p| p.is_file())
    };
    let p = Path::new(program);
    if p.components().count() > 1 || p.is_absolute() {
        return with_exts(p.to_path_buf());
    }
    std::env::split_paths(path).find_map(|dir| with_exts(dir.join(program)))
}

fn owner_sid_and_level() -> io::Result<(String, &'static str)> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::*;
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token as RawHandle);
        let mut n = 0u32;
        GetTokenInformation(token.as_raw_handle() as HANDLE, TokenUser, null_mut(), 0, &mut n);
        let mut user = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
        check(GetTokenInformation(token.as_raw_handle() as HANDLE, TokenUser, user.as_mut_ptr().cast(), n, &mut n))?;
        let mut sid = null_mut();
        check(ConvertSidToStringSidW((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid))?;
        let sid_text =
            String::from_utf16_lossy(std::slice::from_raw_parts(sid, (0..).take_while(|&i| *sid.add(i) != 0).count()));
        LocalFree(sid.cast());
        let mut elevation: TOKEN_ELEVATION = zeroed();
        check(GetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut n,
        ))?;
        let level = if elevation.TokenIsElevated != 0 { "HI" } else { "ME" };
        Ok((sid_text, level))
    }
}

fn security_attributes_from_sddl(
    cache: &std::sync::OnceLock<usize>,
    build: impl FnOnce() -> io::Result<String>,
) -> io::Result<*const SECURITY_ATTRIBUTES> {
    use windows_sys::Win32::Security::Authorization::*;
    if let Some(sa) = cache.get() {
        return Ok(*sa as *const SECURITY_ATTRIBUTES);
    }
    let sddl = wide(build()?.as_ref());
    unsafe {
        let mut sd = null_mut();
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        ))?;
        // Made once, kept for the life of the process.
        let sa = Box::leak(Box::new(SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        }));
        Ok(*cache.get_or_init(|| sa as *const _ as usize) as *const SECURITY_ATTRIBUTES)
    }
}

/// Who may open our pipes: this account and SYSTEM (the default also lets
/// everyone read, and names Administrators as owner when elevated). The
/// integrity label keeps lower processes out: an unelevated program can't
/// drive an elevated circus.
pub fn pipe_security() -> io::Result<*const SECURITY_ATTRIBUTES> {
    static MADE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    security_attributes_from_sddl(&MADE, || {
        let (sid_text, level) = owner_sid_and_level()?;
        Ok(format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid_text})S:(ML;;NRNW;;;{level})"))
    })
}

/// Protected owner-only DACL for state directories (no inherited ACLs; files created
/// inside inherit SYSTEM + current user full control).
pub fn dir_security() -> io::Result<*const SECURITY_ATTRIBUTES> {
    static MADE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    security_attributes_from_sddl(&MADE, || {
        let (sid_text, _) = owner_sid_and_level()?;
        Ok(format!("D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;{sid_text})"))
    })
}
/// Makes the folder and the ones above it. Only this account and SYSTEM can open a new one.
pub fn private_dir(path: &Path) -> io::Result<()> {
    if path.as_os_str().to_string_lossy().starts_with(r"\\.\pipe") {
        return Ok(());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let sa = dir_security()?;
    let name = wide(path.as_os_str());
    unsafe {
        if CreateDirectoryW(name.as_ptr(), sa) == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                return Err(err);
            }
        }
    }
    Ok(())
}

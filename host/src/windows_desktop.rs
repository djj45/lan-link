//! Windows desktop operations stay on the logged-in user's current desktop.

use windows_sys::Win32::{
    System::{
        StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_IO},
        Threading::GetCurrentThreadId,
    },
    UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
};

use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::{
    core::{w, GUID},
    Win32::{
        System::Com::CoTaskMemFree,
        UI::{
            Shell::{
                FOLDERID_Downloads, FOLDERID_LocalAppData, SHGetKnownFolderPath, ShellExecuteW,
            },
            WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, SW_SHOWNORMAL},
        },
    },
};

/// Capture, monitor rectangles and input must all use physical pixels, including
/// when the window is dragged between monitors with different scale factors.
pub fn configure_dpi() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Query this thread's desktop. Do not open, switch to, or capture a
/// different desktop when the workstation is locked or showing secure UI.
pub(crate) fn interactive() -> bool {
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        let mut receiving_input: i32 = 0;
        !desktop.is_null()
            && GetUserObjectInformationW(
                desktop,
                UOI_IO,
                (&mut receiving_input as *mut i32).cast(),
                size_of::<i32>() as u32,
                null_mut(),
            ) != 0
            && receiving_input != 0
    }
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let mut ptr = null_mut();
        let result = SHGetKnownFolderPath(id, 0, null_mut(), &mut ptr);
        if ptr.is_null() {
            return None;
        }
        let path = (result >= 0).then(|| {
            let mut len = 0;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(ptr, len)))
        });
        CoTaskMemFree(ptr.cast());
        path.filter(|p| p.is_absolute())
    }
}

pub fn downloads_directory() -> Option<PathBuf> {
    known_folder(&FOLDERID_Downloads)
}

pub fn data_directory() -> io::Result<PathBuf> {
    known_folder(&FOLDERID_LocalAppData)
        .map(|dir| dir.join("LAN Control"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Windows local app data unavailable",
            )
        })
}

/// Before starting a listener or issuing credentials, verify that the
/// per-user profile actually preserves the requested permissions.
pub fn prepare_data_directory() -> io::Result<PathBuf> {
    let path = data_directory()?;
    std::fs::create_dir_all(&path)?;
    crate::storage::windows::verify_private_storage(&path).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "Cannot verify private Windows storage in {}. {e}",
                path.display()
            ),
        )
    })?;
    Ok(path)
}

/// Open a fixed loopback URL with the registered browser. No shell command
/// interpreter or remote-supplied arguments are involved.
pub fn open_console(port: u16) -> bool {
    let url: Vec<_> = format!("http://127.0.0.1:{port}/host")
        .encode_utf16()
        .chain([0])
        .collect();
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            w!("open"),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    result as isize > 32
}

/// A console created by Explorer closes on exit. Preserve the error long
/// enough to explain a port conflict or an inaccessible profile.
pub fn show_startup_error(error: &io::Error) {
    let detail = match error.kind() {
        io::ErrorKind::AddrInUse => "端口已被占用。请确认 LAN Control 是否已经启动。",
        io::ErrorKind::PermissionDenied => {
            "请检查当前用户的数据目录与文件权限，建议使用本地 NTFS 磁盘。"
        }
        _ => "请检查本机配置和证书文件。",
    };
    let message: Vec<_> = format!("{detail}\r\n\r\n{error}")
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            w!("LAN Control 启动失败"),
            MB_ICONERROR | MB_OK,
        );
    }
}

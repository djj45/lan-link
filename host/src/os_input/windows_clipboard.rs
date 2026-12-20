//! CF_UNICODETEXT requires a movable allocation and a non-null window owner.
//! Keep the window, clipboard lock and transfer of memory on the same thread.
use std::{
    ptr::{self, null, null_mut},
    thread,
    time::Duration,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{GlobalFree, HWND},
        System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT},
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    },
};

const FORMAT: u32 = CF_UNICODETEXT as u32;
const MAX_BYTES: usize = 4 * 1024 * 1024;

struct Clipboard(HWND);

impl Clipboard {
    fn open() -> Option<Self> {
        if !crate::windows_desktop::interactive() {
            return None;
        }
        unsafe {
            let owner = CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            );
            if owner.is_null() {
                return None;
            }
            for attempt in 0..5 {
                if OpenClipboard(owner) != 0 {
                    return Some(Self(owner));
                }
                if attempt < 4 {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            DestroyWindow(owner);
            None
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
            DestroyWindow(self.0);
        }
    }
}

pub(super) fn sequence() -> u64 {
    if !crate::windows_desktop::interactive() {
        return 0;
    }
    u64::from(unsafe { GetClipboardSequenceNumber() })
}

pub(super) fn read() -> Option<String> {
    let _clipboard = Clipboard::open()?;
    unsafe {
        if IsClipboardFormatAvailable(FORMAT) == 0 {
            return Some(String::new());
        }
        let handle = GetClipboardData(FORMAT);
        if handle.is_null() {
            return None;
        }
        let bytes = GlobalSize(handle);
        if !(2..=MAX_BYTES).contains(&bytes) {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        // Clipboard data is untrusted and may not have a terminator.
        let words = std::slice::from_raw_parts(ptr, bytes / 2);
        let result = words
            .iter()
            .position(|c| *c == 0)
            .and_then(|end| String::from_utf16(&words[..end]).ok());
        GlobalUnlock(handle);
        result.map(|s| s.replace("\r\n", "\n"))
    }
}

pub(super) fn write(text: &str) -> bool {
    if text.contains('\0') || text.len() > MAX_BYTES {
        return false;
    }
    let wide: Vec<_> = text
        .replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .encode_utf16()
        .chain([0])
        .collect();
    let bytes = wide.len() * 2;
    if bytes > MAX_BYTES {
        return false;
    }
    let Some(_clipboard) = Clipboard::open() else {
        return false;
    };
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if handle.is_null() {
            return false;
        }
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            GlobalFree(handle);
            return false;
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), data, wide.len());
        GlobalUnlock(handle);
        if EmptyClipboard() == 0 || SetClipboardData(FORMAT, handle).is_null() {
            GlobalFree(handle);
            return false;
        }
        // Ownership passed to Windows.
        true
    }
}

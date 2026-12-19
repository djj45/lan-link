//! Windows desktop capture. All GDI handles are created, used and released by
//! the capture thread. Only owned JPEG bytes travel to the WebSocket tasks.
use std::{
    ptr::{null, null_mut},
    sync::{atomic::Ordering, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use jpeg_encoder::{ColorType, Encoder};
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};

use super::{
    LogicalDisplayRect, ScreenFrame, ScreenQualityPreset, ScreenStreamConfig, SharedCaptureContext,
};
use crate::windows_desktop::interactive;

impl ScreenFrame {
    pub fn from_windows_bgra(
        seq: u32,
        display: (u8, u8),
        logical_rect: LogicalDisplayRect,
        size: (u16, u16),
        preset: ScreenQualityPreset,
        pixels: &[u8],
    ) -> Option<Self> {
        let (w, h) = size;
        if !(1..=4096).contains(&w)
            || !(1..=4096).contains(&h)
            || pixels.len() != usize::from(w) * usize::from(h) * 4
        {
            return None;
        }
        let mut jpeg = Vec::new();
        let quality = (preset.params().2 * 100.).round() as u8;
        Encoder::new(&mut jpeg, quality)
            .encode(pixels, w, h, ColorType::Bgra)
            .ok()?;
        Some(Self::encode_new(
            seq,
            display.0,
            display.1,
            w,
            h,
            logical_rect,
            &jpeg,
        ))
    }
}

unsafe extern "system" fn enumerate(handle: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
    let monitors = &mut *(data as *mut Vec<MONITORINFO>);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(handle, &mut info) != 0
        && info.rcMonitor.right > info.rcMonitor.left
        && info.rcMonitor.bottom > info.rcMonitor.top
    {
        monitors.push(info);
    }
    1
}

fn monitors() -> Vec<MONITORINFO> {
    let mut all = Vec::<MONITORINFO>::new();
    // EnumDisplayMonitors calls enumerate synchronously, so the vector remains live.
    let data = &mut all as *mut _ as LPARAM;
    if unsafe { EnumDisplayMonitors(null_mut(), null(), Some(enumerate), data) } == 0 {
        return vec![];
    }
    all.sort_by_key(|m| {
        (
            m.dwFlags & MONITORINFOF_PRIMARY == 0,
            m.rcMonitor.left,
            m.rcMonitor.top,
        )
    });
    all.truncate(u8::MAX as usize);
    all
}

pub(super) fn available() -> bool {
    interactive() && !monitors().is_empty()
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *const u8,
    size: (u16, u16),
}

impl Surface {
    fn new(size: (u16, u16)) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: i32::from(size.0),
                biHeight: -i32::from(size.1), // Top-down BGRA. Each row is DWORD-aligned.
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut surface = Self {
                dc,
                bitmap: null_mut(),
                previous: null_mut(),
                bits: null(),
                size,
            };
            let mut bits = null_mut();
            surface.bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if surface.bitmap.is_null() || bits.is_null() {
                return None;
            }
            surface.bits = bits.cast();
            surface.previous = SelectObject(dc, surface.bitmap);
            if surface.previous.is_null() {
                return None;
            }
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, null_mut());
            Some(surface)
        }
    }

    fn capture(&mut self, r: RECT) -> Option<&[u8]> {
        let (width, height) = (i32::from(self.size.0), i32::from(self.size.1));
        let (sw, sh) = (r.right - r.left, r.bottom - r.top);
        unsafe {
            let src = GetDC(null_mut());
            if src.is_null() {
                return None;
            }
            let ok = if (width, height) == (sw, sh) {
                BitBlt(
                    self.dc,
                    0,
                    0,
                    width,
                    height,
                    src,
                    r.left,
                    r.top,
                    SRCCOPY | CAPTUREBLT,
                )
            } else {
                StretchBlt(
                    self.dc,
                    0,
                    0,
                    width,
                    height,
                    src,
                    r.left,
                    r.top,
                    sw,
                    sh,
                    SRCCOPY | CAPTUREBLT,
                )
            };
            ReleaseDC(null_mut(), src);
            if ok == 0 {
                return None;
            }
            self.cursor(r);
            if GdiFlush() == 0 {
                return None;
            }
            // GdiFlush synchronizes DIB writes before CPU reads. The mutable
            // borrow prevents a new capture until the encoder is done.
            Some(std::slice::from_raw_parts(
                self.bits,
                width as usize * height as usize * 4,
            ))
        }
    }

    unsafe fn cursor(&self, r: RECT) {
        let mut cursor = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut cursor) == 0 || cursor.flags != CURSOR_SHOWING {
            return;
        }
        let mut icon = ICONINFO::default();
        if GetIconInfo(cursor.hCursor, &mut icon) == 0 {
            return;
        }
        let mut image = BITMAP::default();
        let mono = icon.hbmColor.is_null();
        let bitmap = if mono { icon.hbmMask } else { icon.hbmColor };
        if GetObjectW(
            bitmap,
            size_of::<BITMAP>() as i32,
            (&mut image as *mut BITMAP).cast(),
        ) != 0
        {
            let sx = f64::from(self.size.0) / f64::from(r.right - r.left);
            let sy = f64::from(self.size.1) / f64::from(r.bottom - r.top);
            let x = f64::from(cursor.ptScreenPos.x - r.left) - f64::from(icon.xHotspot);
            let y = f64::from(cursor.ptScreenPos.y - r.top) - f64::from(icon.yHotspot);
            let h = if mono {
                image.bmHeight / 2
            } else {
                image.bmHeight
            };
            DrawIconEx(
                self.dc,
                (x * sx).round() as i32,
                (y * sy).round() as i32,
                cursor.hCursor,
                (f64::from(image.bmWidth) * sx).round().max(1.) as i32,
                (f64::from(h) * sy).round().max(1.) as i32,
                0,
                null_mut(),
                DI_NORMAL,
            );
        }
        // The cursor is borrowed, but GetIconInfo returns two owned bitmaps.
        if !icon.hbmColor.is_null() {
            DeleteObject(icon.hbmColor);
        }
        if !icon.hbmMask.is_null() {
            DeleteObject(icon.hbmMask);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_null() {
                SelectObject(self.dc, self.previous);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            DeleteDC(self.dc);
        }
    }
}

fn next_frame(
    config: ScreenStreamConfig,
    ctx: &SharedCaptureContext,
    buffer: &mut Option<Surface>,
) -> Option<ScreenFrame> {
    if !interactive() {
        return None;
    }
    let all = monitors();
    if all.is_empty() {
        return None;
    }
    let idx = (config.display_index as usize).min(all.len() - 1);
    let r = all[idx].rcMonitor;
    let (width, height) = (r.right - r.left, r.bottom - r.top);
    let size = config.preset.output_size(width, height)?;
    if buffer.as_ref().map(|b| b.size) != Some(size) {
        *buffer = Surface::new(size);
    }
    let pixels = buffer.as_mut()?.capture(r)?;
    let rect = LogicalDisplayRect {
        x: f64::from(r.left),
        y: f64::from(r.top),
        width: f64::from(width),
        height: f64::from(height),
    };
    let seq = ctx.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    ScreenFrame::from_windows_bgra(
        seq,
        (idx as u8, all.len() as u8),
        rect,
        size,
        config.preset,
        pixels,
    )
}

pub(super) struct Worker {
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn start(config: ScreenStreamConfig, ctx: SharedCaptureContext) -> Option<Self> {
        let (stop, cancelled) = mpsc::channel();
        let fps = config.preset.params().1;
        let interval = Duration::from_secs_f64(1. / f64::from(fps));
        let thread = thread::Builder::new()
            .name("windows-screen".into())
            .spawn(move || {
                let mut buffer = None;
                let mut unavailable = false;
                loop {
                    let started = Instant::now();
                    let frame = next_frame(config, &ctx, &mut buffer).filter(|_| interactive());
                    if cancelled.try_recv().is_ok() {
                        break;
                    }
                    if let Ok(mut rect) = ctx.active_rect.lock() {
                        *rect = frame.as_ref().map(|f| f.logical_rect);
                    }
                    let timeout = if let Some(frame) = frame {
                        unavailable = false;
                        ctx.watch_tx.send_replace(Some(Arc::new(frame)));
                        interval.saturating_sub(started.elapsed())
                    } else {
                        // Release stale screen data while locked. Retry after unlock
                        // or monitor hot-plug without requiring another pairing.
                        buffer = None;
                        if !unavailable {
                            ctx.watch_tx.send_replace(None);
                            unavailable = true;
                        }
                        Duration::from_millis(500)
                    };
                    if !matches!(
                        cancelled.recv_timeout(timeout),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

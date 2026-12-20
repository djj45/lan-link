//! Windows desktop capture. Prefers DXGI Desktop Duplication (with a D3D11 3D
//! pixel-shader downscaler, zero-cost static-frame skipping, and a 2-worker
//! parallel 4:2:0 JPEG encoding pipeline) and automatically falls back to GDI
//! when DXGI is unavailable (e.g. RDP or rotated/unsupported mode).
//! All D3D11/DXGI/GDI handles stay on the capture thread; only owned JPEG bytes
//! travel to WebSocket tasks.
pub(super) mod detail;
mod dxgi;
mod jpeg;
pub(super) mod motion_png;
mod region;

use std::{
    ptr::{null, null_mut},
    sync::{atomic::Ordering, mpsc, Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

use jpeg_encoder::SamplingFactor;
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT as SysRect},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};

use self::dxgi::{DxgiCapture, DxgiError, DxgiStep};
use super::{
    CapturePlan, DesktopStream, DetailWindow, LogicalDisplayRect, ScreenFrame, ScreenQualityPreset,
    SharedCaptureContext,
};
use crate::windows_desktop::interactive;

const LARGE_FRAME_PIXELS: usize = 5_000_000; // > ~2880x1700 (e.g. full 4K 3840x2160)
const MEDIUM_FRAME_PIXELS: usize = 2_500_000; // > 1920x1080 (e.g. 2.5K)
const NATIVE_SETTLED_JPEG_QUALITY: u8 = 97;
const DXGI_RETRY_BACKOFF: Duration = Duration::from_secs(3);
const ENCODE_WORKERS: usize = 2;
const MAX_RECYCLED_BUFFERS: usize = 3;

// Keep expensive full-frame refreshes out of short wheel/trackpad pauses.
// Small crops and JPEG-only streams can still refine quickly.
fn settle_delay(desktop: DesktopStream, size: (u16, u16)) -> Duration {
    let large_png = matches!(desktop, DesktopStream::Text | DesktopStream::Regions)
        && u32::from(size.0) * u32::from(size.1) > 2_000_000;
    Duration::from_millis(if large_png || desktop == DesktopStream::Adaptive {
        450
    } else {
        150
    })
}

/// Target capture frame rate on Windows DXGI. All presets unlock up to 60 fps
/// while WebSocket ack backpressure adapts smoothly to the client and Wi-Fi link.
pub(crate) fn windows_target_fps(preset: ScreenQualityPreset) -> u32 {
    match preset {
        ScreenQualityPreset::Eco
        | ScreenQualityPreset::Balanced
        | ScreenQualityPreset::Hd
        | ScreenQualityPreset::Native => 60,
    }
}

fn pace_interval_for(fps: u32) -> Duration {
    if fps >= 60 {
        // Leave ~2.6ms headroom before a 60Hz VSync so AcquireNextFrame locks
        // cleanly onto DWM VSync instead of beating down to 30fps, while still
        // capping 120/144/240Hz monitors around ~60-66fps.
        Duration::from_millis(14)
    } else {
        Duration::from_secs_f64(1. / f64::from(fps.max(1)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameMotion {
    /// Large-area desktop update (> 6% of pixels: scrolling, dragging, video).
    Major,
    /// Cursor-only move or localized micro-animation (caret, clock, spinner).
    Minor,
    /// Idle desktop refresh frame after motion pauses.
    Settled,
}

/// Chooses the Windows JPEG quality and chroma subsampling factor for a frame.
/// - `Native` preserves full 4:4:4 chroma on settled and localized/cursor updates
///   so Windows ClearType and colored UI text stay razor-sharp on high-DPI tablets,
///   dropping only to Q=84 / 4:2:2 during large-area scrolling or video motion.
/// - `Hd` / `Balanced` / `Eco` keep 4:2:0 chroma for maximum 60fps throughput.
pub(crate) fn windows_jpeg_params(
    preset: ScreenQualityPreset,
    size: (u16, u16),
    motion: FrameMotion,
) -> (u8, SamplingFactor) {
    let base = (preset.params().2 * 100.).round().clamp(1., 100.) as u8;
    let pixels = usize::from(size.0) * usize::from(size.1);
    match preset {
        ScreenQualityPreset::Native => match motion {
            FrameMotion::Settled | FrameMotion::Minor => {
                (NATIVE_SETTLED_JPEG_QUALITY, SamplingFactor::R_4_4_4)
            }
            FrameMotion::Major => {
                let q = if pixels > LARGE_FRAME_PIXELS {
                    base.min(84)
                } else {
                    base.min(88)
                };
                (q, SamplingFactor::F_2_1)
            }
        },
        ScreenQualityPreset::Hd | ScreenQualityPreset::Balanced | ScreenQualityPreset::Eco => {
            let settled = !matches!(motion, FrameMotion::Major);
            let q = if pixels > LARGE_FRAME_PIXELS {
                if settled {
                    base.min(86)
                } else {
                    base.min(76)
                }
            } else if pixels > MEDIUM_FRAME_PIXELS {
                if settled {
                    base.min(86)
                } else {
                    base.min(78)
                }
            } else {
                base
            };
            (q, SamplingFactor::F_2_2)
        }
    }
}

fn needs_settle_after(preset: ScreenQualityPreset, size: (u16, u16), motion: FrameMotion) -> bool {
    windows_jpeg_params(preset, size, FrameMotion::Settled)
        != windows_jpeg_params(preset, size, motion)
}

fn encode_bgra_jpeg(
    pixels: &[u8],
    w: u16,
    h: u16,
    quality: u8,
    sampling: SamplingFactor,
    jpeg: &mut Vec<u8>,
) -> Option<()> {
    jpeg::encode(pixels, (w, h), (quality, sampling), Encoding::Jpeg, jpeg)
}

// Full-screen lossless refreshes are opt-in and wait for movement to stop.
// Keep photos or noisy desktops from blocking the next motion frame on Wi-Fi.
const MAX_STILL_BYTES: usize = 3 * 1024 * 1024;

fn encode_still_png(pixels: &[u8], size: (u16, u16), out: &mut Vec<u8>) -> Option<()> {
    encode_png(pixels, size, out, false)
}

fn encode_png(pixels: &[u8], size: (u16, u16), out: &mut Vec<u8>, text_crop: bool) -> Option<()> {
    let (w, h) = size;
    if !(1..=4096).contains(&w)
        || !(1..=4096).contains(&h)
        || pixels.len() != usize::from(w) * usize::from(h) * 4
    {
        return None;
    }
    let mut rgb = Vec::with_capacity(pixels.len() / 4 * 3);
    for bgra in pixels.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[bgra[2], bgra[1], bgra[0]]);
    }
    out.clear();
    let mut encoder = png::Encoder::new(&mut *out, w.into(), h.into());
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    if text_crop
        || (pixels.len() > 2_000_000 * 4
            && motion_png::looks_like_text::<0>(pixels.as_chunks::<4>().0, w.into()))
    {
        // Repeated glyphs and solid fills compress well across rows. Sub
        // filtering breaks those matches and makes text scrolls much larger.
        encoder.set_deflate_compression(png::DeflateCompression::Level(1));
        encoder.set_filter(png::Filter::NoFilter);
    } else {
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
    }
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgb).ok()?;
    writer.finish().ok()?;
    (out.len() <= MAX_STILL_BYTES).then_some(())
}

fn motion_size(desktop: DesktopStream, size: (u16, u16)) -> (u16, u16) {
    // Safari's 1929x1085 window is only 0.47% wider than 1080p. Keep
    // device pixels aligned instead of reallocating two nearly equal targets.
    if desktop != DesktopStream::Adaptive || (size.0 <= 1939 && size.1 <= 1090) {
        return size;
    }
    let scale = 1.0_f64
        .min(1920.0 / f64::from(size.0))
        .min(1080.0 / f64::from(size.1));
    (
        (f64::from(size.0) * scale).round().max(1.0) as u16,
        (f64::from(size.1) * scale).round().max(1.0) as u16,
    )
}

fn build_screen_frame(
    seq: u32,
    display: (u8, u8),
    logical_rect: LogicalDisplayRect,
    size: (u16, u16),
    params: (u8, SamplingFactor),
    pixels: &[u8],
    jpeg_buf: &mut Vec<u8>,
) -> Option<ScreenFrame> {
    encode_bgra_jpeg(pixels, size.0, size.1, params.0, params.1, jpeg_buf)?;
    Some(ScreenFrame::encode_new(
        seq,
        display.0,
        display.1,
        size.0,
        size.1,
        logical_rect,
        jpeg_buf,
    ))
}

impl ScreenFrame {
    pub fn from_windows_bgra(
        seq: u32,
        display: (u8, u8),
        logical_rect: LogicalDisplayRect,
        size: (u16, u16),
        preset: ScreenQualityPreset,
        pixels: &[u8],
    ) -> Option<Self> {
        let mut jpeg = Vec::new();
        let params = windows_jpeg_params(preset, size, FrameMotion::Settled);
        build_screen_frame(seq, display, logical_rect, size, params, pixels, &mut jpeg)
    }
}

unsafe extern "system" fn enumerate(
    handle: HMONITOR,
    _: HDC,
    _: *mut SysRect,
    data: LPARAM,
) -> i32 {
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

fn rect_eq(a: SysRect, b: SysRect) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn logical_rect_from(r: SysRect) -> LogicalDisplayRect {
    LogicalDisplayRect {
        x: f64::from(r.left),
        y: f64::from(r.top),
        width: f64::from(r.right - r.left),
        height: f64::from(r.bottom - r.top),
    }
}

/// Fast hash of a BGRA frame for skipping identical static frames on the GDI
/// fallback path. Processes 8-byte words to stay sub-millisecond even at 4K.
fn hash_bgra_frame(pixels: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let (chunks, rem) = pixels.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_ne_bytes(*chunk);
        h ^= word;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for &b in rem {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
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

    fn capture(&mut self, r: SysRect, draw_cursor: bool) -> Option<&[u8]> {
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
            if draw_cursor {
                self.cursor(r);
            }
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

    unsafe fn cursor(&self, r: SysRect) {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Jpeg,
    TextMotion,
    Still,
    Reference,
    Local,
    Detail(DetailWindow, bool),
}

impl Encoding {
    fn still(desktop: DesktopStream) -> Self {
        match desktop {
            DesktopStream::Regions => Self::Reference,
            DesktopStream::Detail(window) => Self::Detail(window, true),
            DesktopStream::Text | DesktopStream::Adaptive => Self::Still,
            _ => Self::Jpeg,
        }
    }

    fn motion(desktop: DesktopStream, local: bool) -> Self {
        match desktop {
            DesktopStream::Detail(window) => Self::Detail(window, false),
            DesktopStream::Regions if local => Self::Local,
            DesktopStream::Regions => Self::TextMotion,
            _ => Self::Jpeg,
        }
    }

    fn lossless(self) -> bool {
        matches!(self, Self::Still | Self::Reference | Self::Detail(_, true))
    }
}

struct EncodeJob {
    order: u64,
    generation: u64,
    display: (u8, u8),
    logical_rect: LogicalDisplayRect,
    size: (u16, u16),
    quality: u8,
    sampling: SamplingFactor,
    encoding: Encoding,
    pixels: Vec<u8>,
}

struct PoolState {
    stopped: bool,
    generation: u64,
    next_order: u64,
    last_published_order: u64,
    detail_png: bool,
    pending: Option<EncodeJob>,
    reference: Option<region::Reference>,
    free_buffers: Vec<Vec<u8>>,
}

impl PoolState {
    fn recycle(&mut self, buf: Vec<u8>) {
        if self.free_buffers.len() < MAX_RECYCLED_BUFFERS {
            self.free_buffers.push(buf);
        }
    }
}

/// Pipelined 2-thread JPEG encoder pool with single-slot latest-wins backpressure
/// and BGRA buffer recycling so capture never blocks on JPEG compression.
struct EncodePool {
    shared: Arc<(Mutex<PoolState>, Condvar)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl EncodePool {
    fn start(ctx: Arc<SharedCaptureContext>) -> Self {
        let shared = Arc::new((
            Mutex::new(PoolState {
                stopped: false,
                generation: 1,
                next_order: 0,
                last_published_order: 0,
                detail_png: false,
                pending: None,
                reference: None,
                free_buffers: Vec::new(),
            }),
            Condvar::new(),
        ));
        let mut workers = Vec::with_capacity(ENCODE_WORKERS);
        for idx in 0..ENCODE_WORKERS {
            let shared = shared.clone();
            let ctx = ctx.clone();
            if let Ok(handle) = thread::Builder::new()
                .name(format!("windows-jpeg-{idx}"))
                .spawn(move || encode_worker_loop(shared, ctx))
            {
                workers.push(handle);
            }
        }
        Self { shared, workers }
    }

    // The idle timer may fire after a lossless text crop was already
    // published. A pending newer job still needs its own idle refresh.
    fn detail_is_current(&self) -> bool {
        let state = self.shared.0.lock().expect("encode pool lock");
        state.detail_png && state.last_published_order == state.next_order
    }

    fn invalidate(&self) {
        self.retarget(false);
    }

    fn retarget(&self, reuse_buffers: bool) {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().expect("encode pool lock");
        state.generation = state.generation.wrapping_add(1);
        state.last_published_order = 0;
        state.detail_png = false;
        state.reference = None;
        if let Some(old) = state.pending.take() {
            state.recycle(old.pixels);
        }
        if !reuse_buffers {
            state.free_buffers.clear();
        }
    }

    fn submit(
        &self,
        display: (u8, u8),
        logical_rect: LogicalDisplayRect,
        size: (u16, u16),
        params: (u8, SamplingFactor),
        encoding: Encoding,
        src_pixels: &[u8],
    ) {
        let (quality, sampling) = params;
        let (lock, cv) = &*self.shared;
        let (mut buf, generation) = {
            let mut state = lock.lock().expect("encode pool lock");
            let buf = state
                .free_buffers
                .pop()
                .map(|mut b| {
                    b.resize(src_pixels.len(), 0);
                    b
                })
                .unwrap_or_else(|| vec![0u8; src_pixels.len()]);
            (buf, state.generation)
        };
        buf.copy_from_slice(src_pixels);

        let mut state = lock.lock().expect("encode pool lock");
        if state.stopped || state.generation != generation {
            state.recycle(buf);
            return;
        }
        state.next_order = state.next_order.wrapping_add(1);
        let order = state.next_order;
        if let Some(superseded) = state.pending.replace(EncodeJob {
            order,
            generation,
            display,
            logical_rect,
            size,
            quality,
            sampling,
            encoding,
            pixels: buf,
        }) {
            state.recycle(superseded.pixels);
        }
        cv.notify_one();
    }
}

impl Drop for EncodePool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        {
            let mut state = lock.lock().expect("encode pool lock");
            state.stopped = true;
            state.generation = state.generation.wrapping_add(1);
            state.pending = None;
            state.free_buffers.clear();
        }
        cv.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn encode_worker_loop(shared: Arc<(Mutex<PoolState>, Condvar)>, ctx: Arc<SharedCaptureContext>) {
    let (lock, cv) = &*shared;
    let mut encoded_buf = Vec::<u8>::with_capacity(512 * 1024);
    let mut region_buf = Vec::new();
    let mut detail_buf = Vec::new();
    let mut motion = motion_png::MotionPng::default();
    loop {
        let (job, reference) = {
            let mut state = lock.lock().expect("encode pool lock");
            loop {
                if state.stopped {
                    return;
                }
                if let Some(job) = state.pending.take() {
                    let reference =
                        if matches!(job.encoding, Encoding::TextMotion | Encoding::Local) {
                            state.reference.clone()
                        } else {
                            None
                        };
                    break (job, reference);
                }
                state = cv.wait(state).expect("encode pool condvar");
            }
        };

        let plan = region::Plan::choose(
            job.encoding,
            reference.as_ref(),
            &job.pixels,
            job.size,
            Instant::now(),
        );
        drop(reference);
        let layout = if let Encoding::Detail(window, still) = job.encoding {
            detail::encode(
                &job.pixels,
                job.size,
                window,
                still,
                &mut detail_buf,
                &mut encoded_buf,
            )
        } else {
            None
        };
        let mut jpeg = if matches!(plan.encoding, Encoding::Reference | Encoding::Local) {
            windows_jpeg_params(ScreenQualityPreset::Native, job.size, FrameMotion::Settled)
        } else {
            (job.quality, job.sampling)
        };
        let encoded = if layout.is_some() {
            Some(())
        } else if plan.encoding == Encoding::TextMotion {
            let result = motion.encode(&job.pixels, job.size, &mut encoded_buf);
            // Even a small change during a scroll can force a whole-frame
            // retry. Keep the motion settings until the oversized palette
            // is rechecked. Still and localized refreshes retain full chroma.
            if matches!(
                result,
                Err(motion_png::Skip::Oversize | motion_png::Skip::Backoff { oversize: true })
            ) {
                jpeg =
                    windows_jpeg_params(ScreenQualityPreset::Native, job.size, FrameMotion::Major);
            }
            ctx.motion_stats
                .lock()
                .expect("motion stats lock")
                .record(result, encoded_buf.len());
            result.ok()
        } else if plan.encoding.lossless() {
            encode_still_png(&job.pixels, job.size, &mut encoded_buf)
        } else {
            None
        }
        .or_else(|| jpeg::encode(&job.pixels, job.size, jpeg, plan.encoding, &mut encoded_buf));

        let update = if plan.encoding == Encoding::Local {
            let latest = lock.lock().expect("encode pool lock").reference.clone();
            plan.update(latest, &job.pixels, job.size, &mut region_buf)
        } else {
            None
        };
        let mut state = lock.lock().expect("encode pool lock");
        // An idle refresh can be superseded by new motion. A reference
        // promoted during continuous tiny changes must still be published.
        let valid = !state.stopped
            && state.generation == job.generation
            && (!job.encoding.lossless() || job.order == state.next_order)
            && job.order > state.last_published_order
            && encoded.is_some()
            && interactive();
        if valid {
            state.last_published_order = job.order;
            state.detail_png = layout.is_some() && encoded_buf.starts_with(b"\x89PNG\r\n\x1a\n");
            let seq = ctx.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            let mut frame = ScreenFrame::encode_image(
                seq,
                job.display,
                job.size,
                job.logical_rect,
                &encoded_buf,
                layout,
            );
            if let Some((base, rect)) = update {
                if state.reference.as_ref().is_some_and(|r| r.seq == base) {
                    frame.with_region(base, rect, &region_buf, ctx.watch_tx.borrow().as_deref());
                }
            }
            if let Some(previous) = state.reference.take() {
                if let Ok(buf) = Arc::try_unwrap(previous.pixels) {
                    state.recycle(buf);
                }
            }
            let last_patch = frame.region.as_ref().map(|r| r.rect);
            publish_frame(&ctx, frame);
            if matches!(
                plan.encoding,
                Encoding::Reference | Encoding::Local | Encoding::TextMotion
            ) {
                state.reference = Some(plan.reference(seq, job.pixels, last_patch));
                continue;
            }
        }
        if !state.stopped && state.generation == job.generation {
            state.recycle(job.pixels);
        }
    }
}

fn wait_or_cancelled(cancelled: &mpsc::Receiver<()>, timeout: Duration) -> bool {
    if timeout.is_zero() {
        return cancelled.try_recv().is_ok();
    }
    !matches!(
        cancelled.recv_timeout(timeout),
        Err(mpsc::RecvTimeoutError::Timeout)
    )
}

fn publish_frame(ctx: &SharedCaptureContext, frame: ScreenFrame) {
    if let Ok(mut rect) = ctx.active_rect.lock() {
        *rect = Some(frame.logical_rect);
    }
    ctx.watch_tx.send_replace(Some(Arc::new(frame)));
}

pub(super) struct Worker {
    plan: Arc<Mutex<CapturePlan>>,
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn update_plan(&self, next: CapturePlan) {
        if let Ok(mut guard) = self.plan.lock() {
            *guard = next;
        }
    }

    pub(super) fn start(initial_plan: CapturePlan, ctx: SharedCaptureContext) -> Option<Self> {
        let (stop, cancelled) = mpsc::channel();
        let plan = Arc::new(Mutex::new(initial_plan));
        let worker_plan = plan.clone();
        let ctx = Arc::new(ctx);
        let thread = thread::Builder::new()
            .name("windows-screen".into())
            .spawn(move || {
                let pool = EncodePool::start(ctx.clone());
                let mut dxgi: Option<DxgiCapture> = None;
                let mut dxgi_retry_after = Instant::now();
                let mut gdi: Option<Surface> = None;
                let mut last_gdi_hash: Option<u64> = None;

                let mut active_rect: Option<SysRect> = None;
                let mut active_size: Option<(u16, u16)> = None;
                let mut active_preset: Option<ScreenQualityPreset> = None;
                let mut active_desktop = DesktopStream::Shared;
                let mut active_draw_cursor = true;
                let mut settled = false;
                let mut sent_initial_fallback = false;
                let mut next_capture_at: Option<Instant> = None;
                let mut pending_settle_at: Option<Instant> = None;
                let mut unavailable = false;

                loop {
                    if cancelled.try_recv().is_ok() {
                        break;
                    }
                    let current_plan = *worker_plan.lock().expect("capture plan lock");
                    let config = current_plan.config;
                    let pace_interval = pace_interval_for(windows_target_fps(config.preset));

                    let target = if interactive() {
                        let all = monitors();
                        if all.is_empty() {
                            None
                        } else {
                            let idx = (config.display_index as usize).min(all.len() - 1);
                            let r = all[idx].rcMonitor;
                            config
                                .preset
                                .output_size_for_viewport(
                                    r.right - r.left,
                                    r.bottom - r.top,
                                    current_plan.viewport,
                                    current_plan.subscribers,
                                )
                                .map(|size| (idx as u8, all.len() as u8, r, size))
                        }
                    } else {
                        None
                    };

                    let Some((disp_idx, disp_count, r, still_size)) = target else {
                        // Release stale screen data while locked. Retry after unlock
                        // or monitor hot-plug without requiring another pairing.
                        pool.invalidate();
                        dxgi = None;
                        gdi = None;
                        last_gdi_hash = None;
                        active_rect = None;
                        active_size = None;
                        active_preset = None;
                        sent_initial_fallback = false;
                        next_capture_at = None;
                        pending_settle_at = None;
                        if let Ok(mut rect) = ctx.active_rect.lock() {
                            *rect = None;
                        }
                        if !unavailable {
                            ctx.watch_tx.send_replace(None);
                            unavailable = true;
                        }
                        if wait_or_cancelled(&cancelled, Duration::from_millis(500)) {
                            break;
                        }
                        continue;
                    };

                    let draw_cursor = config.draw_cursor;
                    let still_encoding = Encoding::still(config.desktop);
                    let lossless = still_encoding.lossless();
                    let regions = config.desktop == DesktopStream::Regions;
                    let settle_after = settle_delay(config.desktop, still_size);
                    let size = motion_size(config.desktop, still_size);
                    let motion_preset = if config.desktop == DesktopStream::Adaptive {
                        ScreenQualityPreset::Balanced
                    } else {
                        config.preset
                    };
                    let mode_changed = active_desktop != config.desktop;
                    // Reuse the native desktop texture while the cursor policy is unchanged.
                    // Moving the crop only changes encoding, not duplication.
                    let native = |mode| {
                        matches!(
                            mode,
                            DesktopStream::Detail(_) | DesktopStream::Text | DesktopStream::Regions
                        )
                    };
                    let reuse = native(active_desktop) && native(config.desktop);
                    let rect_changed = active_rect.is_none_or(|prev| !rect_eq(prev, r))
                        || active_draw_cursor != draw_cursor
                        || (mode_changed && !reuse);
                    let size_changed = active_size != Some(still_size);
                    let preset_changed = active_preset != Some(config.preset) || mode_changed;
                    active_desktop = config.desktop;
                    active_draw_cursor = draw_cursor;
                    if rect_changed || size_changed || preset_changed {
                        settled = false;
                    }
                    let logical_rect = logical_rect_from(r);

                    if rect_changed {
                        pool.invalidate();
                        dxgi = None;
                        gdi = None;
                        last_gdi_hash = None;
                        sent_initial_fallback = false;
                        next_capture_at = None;
                        pending_settle_at = None;
                        active_rect = Some(r);
                        active_size = Some(still_size);
                        active_preset = Some(config.preset);
                    } else if size_changed || preset_changed {
                        pool.retarget(reuse && !size_changed);
                        gdi = None;
                        last_gdi_hash = None;
                        next_capture_at = None;
                        pending_settle_at = None;
                        active_size = Some(still_size);
                        active_preset = Some(config.preset);

                        if let Some(cap) = dxgi.as_mut() {
                            let rescaled = if size_changed {
                                cap.retarget_size(size)
                            } else {
                                Ok(cap.has_desktop())
                            };
                            match rescaled {
                                Ok(true) => {
                                    let params = windows_jpeg_params(
                                        motion_preset,
                                        size,
                                        FrameMotion::Settled,
                                    );
                                    pool.submit(
                                        (disp_idx, disp_count),
                                        logical_rect,
                                        size,
                                        params,
                                        Encoding::motion(config.desktop, false),
                                        cap.pixels(),
                                    );
                                    pending_settle_at =
                                        lossless.then(|| Instant::now() + settle_after);
                                }
                                Ok(false) => {
                                    sent_initial_fallback = false;
                                }
                                Err(_) => {
                                    dxgi = None;
                                    sent_initial_fallback = false;
                                }
                            }
                        } else {
                            sent_initial_fallback = false;
                        }
                    }

                    if dxgi.is_none() && Instant::now() >= dxgi_retry_after {
                        match DxgiCapture::new(r, size, draw_cursor) {
                            Ok(cap) => {
                                dxgi = Some(cap);
                                gdi = None;
                                last_gdi_hash = None;
                            }
                            Err(DxgiError::AccessLost) => {
                                if wait_or_cancelled(&cancelled, Duration::from_millis(40)) {
                                    break;
                                }
                                continue;
                            }
                            Err(DxgiError::Unsupported) => {
                                dxgi_retry_after = Instant::now() + DXGI_RETRY_BACKOFF;
                            }
                        }
                    }

                    if let Some(cap) = dxgi.as_mut() {
                        if let Some(at) = next_capture_at {
                            let pace_wait = at.saturating_duration_since(Instant::now());
                            if wait_or_cancelled(&cancelled, pace_wait) {
                                break;
                            }
                        }
                        let wait_ms = if !cap.has_desktop() && !sent_initial_fallback {
                            35
                        } else if let Some(settle_at) = pending_settle_at {
                            settle_at
                                .saturating_duration_since(Instant::now())
                                .as_millis()
                                .clamp(1, 40) as u32
                        } else {
                            40
                        };

                        match cap.acquire_next(wait_ms) {
                            Ok(DxgiStep::Updated {
                                acquired_at,
                                major_motion,
                            }) => {
                                sent_initial_fallback = true;
                                unavailable = false;
                                gdi = None;
                                let motion = if major_motion {
                                    FrameMotion::Major
                                } else {
                                    FrameMotion::Minor
                                };
                                // Don't alternate between two resolutions on every caret blink.
                                // Keep isolated small changes at full size once motion has settled.
                                let detailed = lossless && settled && !major_motion;
                                let high = detailed
                                    .then(|| cap.still_pixels(still_size).ok())
                                    .flatten();
                                let (pixels, frame_size, preset) = if let Some(pixels) = high {
                                    (pixels, still_size, config.preset)
                                } else {
                                    (cap.pixels(), size, motion_preset)
                                };
                                let params = windows_jpeg_params(preset, frame_size, motion);
                                pool.submit(
                                    (disp_idx, disp_count),
                                    logical_rect,
                                    frame_size,
                                    params,
                                    Encoding::motion(config.desktop, detailed),
                                    pixels,
                                );
                                // Hover/caret updates must stay at the settled resolution.
                                // Avoid a second full PNG for each local, lossless update.
                                settled = detailed
                                    && (regions || config.desktop == DesktopStream::Adaptive);
                                next_capture_at = Some(acquired_at + pace_interval);
                                pending_settle_at = (!(detailed && regions)
                                    && (lossless
                                        || needs_settle_after(config.preset, size, motion)))
                                .then(|| Instant::now() + settle_after);
                            }
                            Ok(
                                DxgiStep::Timeout
                                | DxgiStep::NeedsInitialSnapshot
                                | DxgiStep::NoChange,
                            ) => {
                                next_capture_at = None;
                                if !cap.has_desktop() && !sent_initial_fallback {
                                    // DWM may not present a frame until something changes.
                                    if let Some(mut surface) = Surface::new(still_size) {
                                        if let Some(pixels) = surface.capture(r, draw_cursor) {
                                            let params = windows_jpeg_params(
                                                config.preset,
                                                still_size,
                                                FrameMotion::Settled,
                                            );
                                            unavailable = false;
                                            sent_initial_fallback = true;
                                            settled = lossless;
                                            pool.submit(
                                                (disp_idx, disp_count),
                                                logical_rect,
                                                still_size,
                                                params,
                                                still_encoding,
                                                pixels,
                                            );
                                        }
                                    }
                                } else if pending_settle_at.is_some_and(|at| Instant::now() >= at)
                                    && cap.has_desktop()
                                {
                                    pending_settle_at = None;
                                    if pool.detail_is_current() {
                                        settled = true;
                                        continue;
                                    }
                                    if let Ok(pixels) = cap.still_pixels(still_size) {
                                        let params = windows_jpeg_params(
                                            config.preset,
                                            still_size,
                                            FrameMotion::Settled,
                                        );
                                        unavailable = false;
                                        settled = true;
                                        pool.submit(
                                            (disp_idx, disp_count),
                                            logical_rect,
                                            still_size,
                                            params,
                                            still_encoding,
                                            pixels,
                                        );
                                    }
                                }
                            }
                            Err(DxgiError::AccessLost) => {
                                dxgi = None;
                                next_capture_at = None;
                                pending_settle_at = None;
                                if wait_or_cancelled(&cancelled, Duration::from_millis(30)) {
                                    break;
                                }
                            }
                            Err(DxgiError::Unsupported) => {
                                dxgi = None;
                                next_capture_at = None;
                                pending_settle_at = None;
                                dxgi_retry_after = Instant::now() + DXGI_RETRY_BACKOFF;
                            }
                        }
                        continue;
                    }

                    // GDI fallback path (e.g. RDP or rotated display) with static-frame skip.
                    let started = Instant::now();
                    if gdi.as_ref().map(|b| b.size) != Some(size) {
                        gdi = Surface::new(size);
                        last_gdi_hash = None;
                    }
                    let captured = gdi.as_mut().and_then(|surface| {
                        let pixels = surface.capture(r, draw_cursor)?;
                        let digest = hash_bgra_frame(pixels);
                        if last_gdi_hash == Some(digest) {
                            if pending_settle_at.is_some_and(|at| Instant::now() >= at) {
                                pending_settle_at = None;
                                if pool.detail_is_current() {
                                    settled = true;
                                    return Some(false);
                                }
                                let mut full = (still_size != size)
                                    .then(|| Surface::new(still_size))
                                    .flatten();
                                let still = if still_size == size {
                                    Some(pixels)
                                } else {
                                    full.as_mut().and_then(|s| s.capture(r, draw_cursor))
                                };
                                if let Some(still) = still {
                                    settled = lossless;
                                    let params = windows_jpeg_params(
                                        config.preset,
                                        still_size,
                                        FrameMotion::Settled,
                                    );
                                    pool.submit(
                                        (disp_idx, disp_count),
                                        logical_rect,
                                        still_size,
                                        params,
                                        still_encoding,
                                        still,
                                    );
                                }
                            }
                            return Some(false);
                        }
                        last_gdi_hash = Some(digest);
                        let params = windows_jpeg_params(motion_preset, size, FrameMotion::Minor);
                        pool.submit(
                            (disp_idx, disp_count),
                            logical_rect,
                            size,
                            params,
                            Encoding::motion(config.desktop, settled),
                            pixels,
                        );
                        pending_settle_at = lossless.then(|| Instant::now() + settle_after);
                        Some(true)
                    });

                    if cancelled.try_recv().is_ok() {
                        break;
                    }

                    let timeout = match captured {
                        Some(_) if interactive() => {
                            unavailable = false;
                            pace_interval.saturating_sub(started.elapsed())
                        }
                        _ => {
                            pool.invalidate();
                            gdi = None;
                            last_gdi_hash = None;
                            if let Ok(mut rect) = ctx.active_rect.lock() {
                                *rect = None;
                            }
                            if !unavailable {
                                ctx.watch_tx.send_replace(None);
                                unavailable = true;
                            }
                            Duration::from_millis(500)
                        }
                    };
                    if wait_or_cancelled(&cancelled, timeout) {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            plan,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_still_keeps_text_colours_and_ignores_undefined_alpha() {
        let pixels = [
            3, 2, 1, 0, 64, 127, 231, 255, 0, 255, 60, 23, 203, 222, 255, 12,
        ];
        let mut png_data = Vec::new();
        encode_still_png(&pixels, (2, 2), &mut png_data).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png_data))
            .read_info()
            .unwrap();
        let mut decoded = [0; 12];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(decoded, [1, 2, 3, 231, 127, 64, 60, 255, 0, 255, 222, 203]);
        assert!(encode_still_png(&pixels[..15], (2, 2), &mut Vec::new()).is_none());
        assert!(encode_still_png(&[], (0, 0), &mut Vec::new()).is_none());
    }

    #[test]
    fn large_still_restores_colours_merged_during_motion() {
        let (w, h) = (1929, 1085);
        let mut pixels = [255; 4].repeat(w * h);
        for y in 0..h {
            let at = (y * w + 9) * 4;
            pixels[at..at + 4].copy_from_slice(&[250, 253, 252, 255]);
        }
        let mut buf = Vec::new();
        let size = (w as u16, h as u16);
        motion_png::MotionPng::default()
            .encode(&pixels, size, &mut buf)
            .unwrap();
        assert_eq!(buf[25], png::ColorType::Indexed as u8);
        encode_still_png(&pixels, size, &mut buf).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(&buf))
            .read_info()
            .unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut rgb).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        for row in rgb.chunks_exact(w * 3) {
            assert_eq!(row[24..33], [255, 255, 255, 252, 253, 250, 255, 255, 255]);
        }
    }

    #[test]
    fn only_adaptive_desktops_limit_motion_size_and_never_upscale() {
        let size = (2880, 1620);
        assert_eq!(motion_size(DesktopStream::Shared, size), size);
        assert_eq!(motion_size(DesktopStream::Text, size), size);
        assert_eq!(motion_size(DesktopStream::Adaptive, size), (1920, 1080));
        assert_eq!(
            motion_size(DesktopStream::Adaptive, (2560, 1600)),
            (1728, 1080)
        );
        assert_eq!(motion_size(DesktopStream::Adaptive, (960, 540)), (960, 540));
        assert_eq!(
            motion_size(DesktopStream::Adaptive, (1929, 1085)),
            (1929, 1085)
        );
        assert_eq!(
            motion_size(DesktopStream::Adaptive, (2048, 1152)),
            (1920, 1080)
        );
    }

    #[test]
    fn brief_scroll_gaps_do_not_trigger_full_retina_pngs() {
        let slow = Duration::from_millis(450);
        let fast = Duration::from_millis(150);
        for desktop in [
            DesktopStream::Adaptive,
            DesktopStream::Text,
            DesktopStream::Regions,
        ] {
            for size in [(1929, 1085), (2880, 1620), (3840, 2160)] {
                assert_eq!(settle_delay(desktop, size), slow);
            }
        }
        assert_eq!(settle_delay(DesktopStream::Shared, (3840, 2160)), fast);
        assert_eq!(settle_delay(DesktopStream::Text, (1280, 720)), fast);
        assert_eq!(settle_delay(DesktopStream::Adaptive, (1280, 720)), slow);
        assert_eq!(
            settle_delay(
                DesktopStream::Detail(DetailWindow([0, 0, 2500, 2800])),
                (3840, 2160)
            ),
            fast
        );
    }

    #[test]
    fn large_frames_use_adaptive_motion_and_settle_quality() {
        assert_eq!(
            windows_jpeg_params(
                ScreenQualityPreset::Native,
                (3840, 2160),
                FrameMotion::Major
            ),
            (84, SamplingFactor::F_2_1)
        );
        assert_eq!(
            windows_jpeg_params(
                ScreenQualityPreset::Native,
                (3840, 2160),
                FrameMotion::Minor
            ),
            (97, SamplingFactor::R_4_4_4)
        );
        assert_eq!(
            windows_jpeg_params(
                ScreenQualityPreset::Native,
                (3840, 2160),
                FrameMotion::Settled
            ),
            (97, SamplingFactor::R_4_4_4)
        );
        assert_eq!(
            windows_jpeg_params(
                ScreenQualityPreset::Native,
                (2800, 1575),
                FrameMotion::Major
            ),
            (88, SamplingFactor::F_2_1)
        );
        assert!(needs_settle_after(
            ScreenQualityPreset::Native,
            (3840, 2160),
            FrameMotion::Major
        ));
        assert!(!needs_settle_after(
            ScreenQualityPreset::Native,
            (3840, 2160),
            FrameMotion::Minor
        ));
        assert_eq!(
            windows_jpeg_params(ScreenQualityPreset::Hd, (2560, 1440), FrameMotion::Major),
            (78, SamplingFactor::F_2_2)
        );
        assert_eq!(
            windows_jpeg_params(ScreenQualityPreset::Hd, (2560, 1440), FrameMotion::Settled),
            (86, SamplingFactor::F_2_2)
        );
        assert_eq!(
            windows_jpeg_params(
                ScreenQualityPreset::Balanced,
                (1920, 1080),
                FrameMotion::Major
            ),
            (76, SamplingFactor::F_2_2)
        );
        assert!(!needs_settle_after(
            ScreenQualityPreset::Balanced,
            (1920, 1080),
            FrameMotion::Major
        ));
        assert_eq!(windows_target_fps(ScreenQualityPreset::Balanced), 60);
        assert_eq!(windows_target_fps(ScreenQualityPreset::Eco), 60);
    }

    #[test]
    fn native_settled_uses_444_full_chroma_while_fast_presets_keep_420() {
        let pixels = [40u8, 120, 220, 255].repeat(64 * 64);
        let sof0_hv = |quality: u8, sampling: SamplingFactor| {
            let mut jpeg = Vec::new();
            encode_bgra_jpeg(&pixels, 64, 64, quality, sampling, &mut jpeg).expect("jpeg encode");
            let sof0 = jpeg
                .windows(2)
                .position(|w| w == [0xff, 0xc0])
                .expect("SOF0 marker");
            jpeg[sof0 + 11]
        };
        assert_eq!(
            sof0_hv(92, SamplingFactor::R_4_4_4),
            0x11,
            "Native settled/minor must preserve 1x1 (4:4:4) chroma for ClearType text"
        );
        assert_eq!(
            sof0_hv(84, SamplingFactor::F_2_1),
            0x21,
            "Native major motion must use 2x1 (4:2:2) horizontal subsampling"
        );
        assert_eq!(
            sof0_hv(78, SamplingFactor::F_2_2),
            0x22,
            "Scaled 60fps presets must keep 2x2 (4:2:0) subsampling"
        );
    }
}

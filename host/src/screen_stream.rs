#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::motion_png::MotionStats;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

pub const SCREEN_FRAME_OPCODE: u8 = 0x10;
pub const SCREEN_FRAME_HEADER_LEN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalDisplayRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Default for LogicalDisplayRect {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenQualityPreset {
    Eco,
    Balanced,
    Hd,
    Native,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetViewport {
    pub width: u16,
    pub height: u16,
    pub stretch: bool,
}

impl ScreenQualityPreset {
    pub fn from_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "eco" | "low" => Self::Eco,
            "balanced" | "medium" => Self::Balanced,
            "hd" | "high" => Self::Hd,
            _ => Self::Native,
        }
    }

    /// Bound the Windows capture buffer while preserving portrait and landscape aspect ratios.
    pub fn output_size(self, width: i32, height: i32) -> Option<(u16, u16)> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let (w, h) = (f64::from(width), f64::from(height));
        let max_w = match self.params().0 {
            0 => 4096,
            n => n,
        };
        let scale = 1f64.min(f64::from(max_w) / w).min(4096. / h);
        Some((
            (w * scale).round().max(1.) as u16,
            (h * scale).round().max(1.) as u16,
        ))
    }

    /// Computes exact target pixel dimensions for the negotiated device-pixel viewport
    /// so the Host GPU Catmull-Rom + CAS shader outputs 1:1 device pixels without browser blur,
    /// while never upscaling beyond the native monitor resolution.
    pub fn output_size_for_viewport(
        self,
        width: i32,
        height: i32,
        viewport: Option<TargetViewport>,
        subscribers: usize,
    ) -> Option<(u16, u16)> {
        let base = self.output_size(width, height)?;
        if self != Self::Native {
            return Some(base);
        }
        let Some(vp) = viewport else {
            return Some(base);
        };
        if vp.width < 320 || vp.height < 240 {
            return Some(base);
        }
        if vp.stretch {
            if subscribers > 1 {
                return Some(base);
            }
            if vp.width <= base.0 && vp.height <= base.1 {
                return Some((vp.width, vp.height));
            }
            return Some(base);
        }
        let scale = 1.0_f64
            .min(f64::from(vp.width) / f64::from(base.0))
            .min(f64::from(vp.height) / f64::from(base.1));
        Some((
            (f64::from(base.0) * scale).round().max(1.0) as u16,
            (f64::from(base.1) * scale).round().max(1.0) as u16,
        ))
    }

    /// Returns `(max_width, target_fps, jpeg_quality)`. `max_width == 0` captures 1:1 native Retina pixels.
    pub fn params(self) -> (u32, u32, f32) {
        match self {
            Self::Eco => (1280, 12, 0.58),
            Self::Balanced => (1920, 24, 0.76),
            Self::Hd => (2560, 30, 0.86),
            Self::Native => (0, 30, 0.92),
        }
    }
}

/// Bounds of the visible image, in ten-thousandths of the full desktop.
/// A detail request is optional, bounded, and never changes input coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailWindow([u16; 4]);

impl DetailWindow {
    fn parse(value: &str) -> Option<Self> {
        if value.len() > 23 {
            return None;
        }
        let mut parts = value.split(',');
        let mut bounds = [0; 4];
        for edge in &mut bounds {
            let part = parts.next()?;
            if !part.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            *edge = part.parse().ok()?;
        }
        let [x0, y0, x1, y1] = bounds;
        if parts.next().is_some()
            || x1 > 10000
            || y1 > 10000
            || x1 <= x0
            || y1 <= y0
            || u32::from(x1 - x0) * u32::from(y1 - y0) > 68_000_000
        {
            return None;
        }
        Some(Self(bounds))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DesktopStream {
    #[default]
    Shared,
    Text,
    Regions,
    Detail(DetailWindow),
    Adaptive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenStreamConfig {
    pub display_index: u32,
    pub preset: ScreenQualityPreset,
    pub desktop: DesktopStream,
    /// Some viewers need the pointer composited even when using lossless or cropped frames.
    pub draw_cursor: bool,
}

impl Default for ScreenStreamConfig {
    fn default() -> Self {
        Self {
            display_index: 0,
            preset: ScreenQualityPreset::Native,
            desktop: DesktopStream::Shared,
            draw_cursor: true,
        }
    }
}

impl ScreenStreamConfig {
    pub fn from_subscribe_args(
        args: &BTreeMap<String, String>,
    ) -> (Self, Option<TargetViewport>, bool) {
        let display_index = args
            .get("display")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let preset = args
            .get("preset")
            .map(|s| ScreenQualityPreset::from_name(s))
            .unwrap_or(ScreenQualityPreset::Native);
        let flow_ack = args.get("flow").is_some_and(|v| v == "ack");
        let detail = args
            .get("detail")
            .and_then(|v| DetailWindow::parse(v))
            .filter(|_| flow_ack);
        let draw_cursor = !args.get("cursor").is_some_and(|v| v == "local");
        let desktop = if preset != ScreenQualityPreset::Native
            || !args.get("still").is_some_and(|v| v == "png")
        {
            DesktopStream::Shared
        } else if args.get("motion").is_some_and(|v| v == "1080") {
            DesktopStream::Adaptive
        } else if let Some(window) = detail {
            DesktopStream::Detail(window)
        } else if flow_ack && args.get("regions").is_some_and(|v| v == "png") {
            DesktopStream::Regions
        } else {
            DesktopStream::Text
        };
        let vw = args
            .get("vw")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&v| (320..=4096).contains(&v));
        let vh = args
            .get("vh")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&v| (240..=4096).contains(&v));
        let stretch = args.get("fit").is_some_and(|v| v == "stretch");
        let viewport = match (vw, vh) {
            (Some(width), Some(height)) if !matches!(desktop, DesktopStream::Detail(_)) => {
                Some(TargetViewport {
                    width,
                    height,
                    stretch,
                })
            }
            _ => None,
        };
        (
            Self {
                display_index,
                preset,
                desktop,
                draw_cursor,
            },
            viewport,
            flow_ack,
        )
    }
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CapturePlan {
    pub config: ScreenStreamConfig,
    pub viewport: Option<TargetViewport>,
    pub subscribers: usize,
}

#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub seq: u32,
    pub display_index: u8,
    pub display_count: u8,
    pub pixel_width: u16,
    pub pixel_height: u16,
    pub logical_rect: LogicalDisplayRect,
    pub wire_bytes: Vec<u8>,
    // A complete independent frame is always available to new/slower viewers.
    pub(crate) region: Option<ScreenRegion>,
}

#[derive(Debug, Clone)]
pub(crate) struct ScreenRegion {
    pub base: u32,
    pub bytes: Vec<u8>,
    rect: [u16; 4],
    prior_bases: u8,
}

impl ScreenRegion {
    pub(crate) fn covers(&self, seq: u32) -> bool {
        self.base.wrapping_sub(seq) <= u32::from(self.prior_bases)
    }

    fn inside(&self, rect: [u16; 4]) -> bool {
        let [x, y, w, h] = self.rect.map(u32::from);
        let [left, top, width, height] = rect.map(u32::from);
        left <= x && top <= y && x + w <= left + width && y + h <= top + height
    }
}

impl ScreenFrame {
    pub fn encode_new(
        seq: u32,
        display_index: u8,
        display_count: u8,
        pixel_width: u16,
        pixel_height: u16,
        logical_rect: LogicalDisplayRect,
        jpeg_bytes: &[u8],
    ) -> Self {
        Self::encode_image(
            seq,
            (display_index, display_count),
            (pixel_width, pixel_height),
            logical_rect,
            jpeg_bytes,
            None,
        )
    }

    fn encode_image(
        seq: u32,
        (display_index, display_count): (u8, u8),
        (pixel_width, pixel_height): (u16, u16),
        logical_rect: LogicalDisplayRect,
        image: &[u8],
        detail: Option<[u16; 6]>,
    ) -> Self {
        let extra = if detail.is_some() { 12 } else { 0 };
        let mut wire_bytes = Vec::with_capacity(SCREEN_FRAME_HEADER_LEN + extra + image.len());
        wire_bytes.push(SCREEN_FRAME_OPCODE);
        wire_bytes.push(display_index);
        wire_bytes.push(display_count.max(1));
        let format = u8::from(image.starts_with(b"\x89PNG\r\n\x1a\n"));
        wire_bytes.push(format | if detail.is_some() { 4 } else { 0 });
        wire_bytes.extend_from_slice(&pixel_width.to_be_bytes());
        wire_bytes.extend_from_slice(&pixel_height.to_be_bytes());
        wire_bytes.extend_from_slice(&seq.to_be_bytes());
        // Cropped frames keep the original dimensions for input coordinates.
        // The independently decodable image holds both the crop and the overview.
        if let Some(layout) = detail {
            for value in layout {
                wire_bytes.extend_from_slice(&value.to_be_bytes());
            }
        }
        wire_bytes.extend_from_slice(image);

        Self {
            seq,
            display_index,
            display_count: display_count.max(1),
            pixel_width,
            pixel_height,
            logical_rect,
            wire_bytes,
            region: None,
        }
    }

    pub(crate) fn is_detail(&self) -> bool {
        self.wire_bytes[3] & 4 != 0
    }

    pub(crate) fn with_region(
        &mut self,
        base: u32,
        rect: [u16; 4],
        png: &[u8],
        previous: Option<&Self>,
    ) {
        let mut bytes = Vec::with_capacity(SCREEN_FRAME_HEADER_LEN + 12 + png.len());
        bytes.extend_from_slice(&self.wire_bytes[..SCREEN_FRAME_HEADER_LEN]);
        bytes[3] = 3; // PNG with a base sequence and x, y, width, height in source pixels.
        bytes.extend_from_slice(&base.to_be_bytes());
        for value in rect {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes.extend_from_slice(png);
        if bytes.len() < self.wire_bytes.len() {
            // A replacement PNG contains every pixel of its rectangle. It
            // can also replace a run of missed updates only when it completely
            // covers each one. A full frame or disjoint change breaks the run.
            let prior_bases = previous
                .filter(|p| {
                    p.seq == base
                        && p.display_index == self.display_index
                        && p.pixel_width == self.pixel_width
                        && p.pixel_height == self.pixel_height
                })
                .and_then(|p| p.region.as_ref())
                .filter(|p| p.base.wrapping_add(1) == base && p.inside(rect))
                .map_or(0, |p| p.prior_bases.saturating_add(1));
            self.region = Some(ScreenRegion {
                base,
                bytes,
                rect,
                prior_bases,
            });
        }
    }
}

pub fn check_screen_capture_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { macos_ffi::lan_sc_preflight_permission() != 0 }
    }
    #[cfg(windows)]
    {
        windows::available()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        false
    }
}

pub fn request_screen_capture_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { macos_ffi::lan_sc_request_permission() != 0 }
    }
    #[cfg(windows)]
    {
        windows::available()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct LanScreenFrameMeta {
        pub display_index: u8,
        pub display_count: u8,
        pub is_clean_base: u8,
        pub _pad1: u8,
        pub pixel_width: u16,
        pub pixel_height: u16,
        pub region_x: u16,
        pub region_y: u16,
        pub region_w: u16,
        pub region_h: u16,
        pub region_base_seq: u32,
        pub _pad2: u32,
        pub logical_x: f64,
        pub logical_y: f64,
        pub logical_width: f64,
        pub logical_height: f64,
    }

    pub type LanScreenSettingsCallback = extern "C" fn(
        user_data: *const c_void,
        source_width: u32,
        source_height: u32,
    ) -> super::macos::Settings;

    pub type LanScreenPlanCallback = extern "C" fn(
        user_data: *const c_void,
        bgra_ptr: *const u8,
        bytes_per_row: usize,
        pixel_width: u16,
        pixel_height: u16,
        settings: super::macos::Settings,
        settle_pass: u8,
    ) -> super::macos::FramePlan;

    pub type LanScreenFrameCallback = extern "C" fn(
        user_data: *const c_void,
        jpeg_ptr: *const u8,
        jpeg_len: usize,
        region_png_ptr: *const u8,
        region_png_len: usize,
        meta: LanScreenFrameMeta,
    );

    extern "C" {
        pub fn lan_sc_preflight_permission() -> u8;
        pub fn lan_sc_request_permission() -> u8;
        pub fn lan_sc_stream_start(
            display_index: u32,
            user_data: *const c_void,
            settings: LanScreenSettingsCallback,
            plan_frame: LanScreenPlanCallback,
            callback: LanScreenFrameCallback,
        ) -> *mut c_void;
        pub fn lan_sc_stream_update(handle: *mut c_void) -> u8;
        pub fn lan_sc_stream_stop(handle: *mut c_void);
    }
}

#[cfg(any(target_os = "macos", windows))]
struct SharedCaptureContext {
    #[cfg(target_os = "macos")]
    plan: Mutex<macos::CapturePlan>,
    #[cfg(target_os = "macos")]
    tracker: Mutex<macos::FrameTracker>,
    #[cfg(windows)]
    motion_stats: Arc<Mutex<MotionStats>>,
    watch_tx: watch::Sender<Option<Arc<ScreenFrame>>>,
    active_rect: Arc<Mutex<Option<LogicalDisplayRect>>>,
    seq: AtomicU32,
}

struct NativeCaptureSession {
    #[cfg(windows)]
    worker: windows::Worker,
    #[cfg(target_os = "macos")]
    raw_handle: *mut std::ffi::c_void,
    #[cfg(target_os = "macos")]
    context: Arc<SharedCaptureContext>,
}

// Raw Objective-C SCStream handle is thread-safe and managed strictly under Mutex
#[cfg(target_os = "macos")]
unsafe impl Send for NativeCaptureSession {}

impl Drop for NativeCaptureSession {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        unsafe {
            if !self.raw_handle.is_null() {
                macos_ffi::lan_sc_stream_stop(self.raw_handle);
                self.raw_handle = std::ptr::null_mut();
            }
        }
    }
}

// Both callbacks run on the native sample queue. Stop drains that queue
// before dropping the session's Arc, including when startup is still pending.
#[cfg(target_os = "macos")]
extern "C" fn macos_settings(
    user_data: *const std::ffi::c_void,
    width: u32,
    height: u32,
) -> macos::Settings {
    let ctx = unsafe { &*user_data.cast::<SharedCaptureContext>() };
    let plan = *ctx.plan.lock().unwrap_or_else(|err| err.into_inner());
    plan.resolve(width, height)
}

#[cfg(target_os = "macos")]
extern "C" fn macos_plan_frame(
    user_data: *const std::ffi::c_void,
    bgra_ptr: *const u8,
    bytes_per_row: usize,
    pixel_width: u16,
    pixel_height: u16,
    settings: macos::Settings,
    settle_pass: u8,
) -> macos::FramePlan {
    if user_data.is_null() || bgra_ptr.is_null() || pixel_width == 0 || pixel_height == 0 {
        return macos::FramePlan::skip();
    }
    let Some(total_len) = (usize::from(pixel_height) - 1)
        .checked_mul(bytes_per_row)
        .and_then(|n| n.checked_add(usize::from(pixel_width) * 4))
    else {
        return macos::FramePlan::skip();
    };
    unsafe {
        let ctx = &*user_data.cast::<SharedCaptureContext>();
        let bgra = std::slice::from_raw_parts(bgra_ptr, total_len);
        let mut tracker = ctx.tracker.lock().unwrap_or_else(|err| err.into_inner());
        tracker.plan(
            bgra,
            bytes_per_row,
            (pixel_width, pixel_height),
            settings,
            settle_pass != 0,
            std::time::Instant::now(),
        )
    }
}

#[cfg(target_os = "macos")]
extern "C" fn on_macos_frame(
    user_data: *const std::ffi::c_void,
    jpeg_ptr: *const u8,
    jpeg_len: usize,
    region_png_ptr: *const u8,
    region_png_len: usize,
    meta: macos_ffi::LanScreenFrameMeta,
) {
    if user_data.is_null() || jpeg_ptr.is_null() || jpeg_len == 0 {
        return;
    }
    unsafe {
        let ctx = &*(user_data as *const SharedCaptureContext);
        let jpeg_slice = std::slice::from_raw_parts(jpeg_ptr, jpeg_len);
        let rect = LogicalDisplayRect {
            x: meta.logical_x,
            y: meta.logical_y,
            width: meta.logical_width,
            height: meta.logical_height,
        };
        if let Ok(mut guard) = ctx.active_rect.lock() {
            *guard = Some(rect);
        }
        let seq = ctx.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut frame = ScreenFrame::encode_new(
            seq,
            meta.display_index,
            meta.display_count,
            meta.pixel_width,
            meta.pixel_height,
            rect,
            jpeg_slice,
        );
        if !region_png_ptr.is_null()
            && region_png_len > 0
            && meta.region_w > 0
            && meta.region_h > 0
        {
            let png_slice = std::slice::from_raw_parts(region_png_ptr, region_png_len);
            frame.with_region(
                meta.region_base_seq,
                [meta.region_x, meta.region_y, meta.region_w, meta.region_h],
                png_slice,
                ctx.watch_tx.borrow().as_deref(),
            );
        }
        ctx.tracker
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .record_published(seq, meta.is_clean_base != 0);
        let _ = ctx.watch_tx.send_replace(Some(Arc::new(frame)));
    }
}

struct Viewer {
    id: u64,
    // From the authenticated socket, never from the subscription payload.
    device_id: Option<String>,
    config: ScreenStreamConfig,
    viewport: Option<TargetViewport>,
}

impl Viewer {
    // Select the largest requested pixel bounds. A 1:1 viewer, incompatible
    // stretch or a legacy client still gets the original aspect and resolution.
    fn shared_plan(&self, viewers: &[Viewer]) -> (ScreenStreamConfig, Option<TargetViewport>) {
        let mut config = self.config;
        if viewers.len() == 1 {
            return (config, self.viewport);
        }
        use DesktopStream::*;
        config.draw_cursor = viewers.iter().any(|v| v.config.draw_cursor);
        config.desktop = if viewers.iter().any(|v| v.config.desktop == Shared) {
            Shared
        } else if viewers.iter().all(|v| v.config.desktop == Adaptive) {
            Adaptive
        } else if viewers.iter().any(|v| v.config.desktop == Regions) {
            // Region delivery is negotiated separately on each socket.
            Regions
        } else {
            Text
        };
        let viewport = viewers.iter().try_fold(
            TargetViewport {
                width: 0,
                height: 0,
                stretch: false,
            },
            |mut bounds, viewer| {
                let vp = viewer.viewport?;
                if vp.stretch || viewer.config.preset != ScreenQualityPreset::Native {
                    return None;
                }
                bounds.width = bounds.width.max(vp.width);
                bounds.height = bounds.height.max(vp.height);
                Some(bounds)
            },
        );
        (config, viewport)
    }
}

struct ManagerState {
    viewers: Vec<Viewer>,
    next_id: u64,
    config: ScreenStreamConfig,
    viewport: Option<TargetViewport>,
    session: Option<NativeCaptureSession>,
}

pub struct ScreenStreamManager {
    #[cfg(windows)]
    motion_stats: Arc<Mutex<MotionStats>>,
    watch_tx: watch::Sender<Option<Arc<ScreenFrame>>>,
    watch_rx: watch::Receiver<Option<Arc<ScreenFrame>>>,
    active_rect: Arc<Mutex<Option<LogicalDisplayRect>>>,
    state: Mutex<ManagerState>,
    test_mode: bool,
    test_seq: AtomicU32,
}

impl ScreenStreamManager {
    pub fn new(active_rect: Arc<Mutex<Option<LogicalDisplayRect>>>) -> Self {
        let (watch_tx, watch_rx) = watch::channel(None);
        Self {
            #[cfg(windows)]
            motion_stats: Arc::default(),
            watch_tx,
            watch_rx,
            active_rect,
            state: Mutex::new(ManagerState {
                viewers: Vec::new(),
                next_id: 0,
                config: ScreenStreamConfig::default(),
                viewport: None,
                session: None,
            }),
            test_mode: false,
            test_seq: AtomicU32::new(0),
        }
    }

    pub fn new_headless_for_test(active_rect: Arc<Mutex<Option<LogicalDisplayRect>>>) -> Self {
        let mut mgr = Self::new(active_rect);
        mgr.test_mode = true;
        mgr
    }

    pub fn subscribe(
        &self,
        config: ScreenStreamConfig,
    ) -> watch::Receiver<Option<Arc<ScreenFrame>>> {
        self.subscribe_with_viewport(config, None)
    }

    pub fn subscribe_with_viewport(
        &self,
        config: ScreenStreamConfig,
        viewport: Option<TargetViewport>,
    ) -> watch::Receiver<Option<Arc<ScreenFrame>>> {
        self.subscribe_viewer(config, viewport, None).1
    }

    pub(crate) fn subscribe_viewer(
        &self,
        config: ScreenStreamConfig,
        viewport: Option<TargetViewport>,
        device_id: Option<&str>,
    ) -> (u64, watch::Receiver<Option<Arc<ScreenFrame>>>) {
        let mut state = self.state.lock().expect("screen manager lock");
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        state.viewers.push(Viewer {
            id,
            device_id: device_id.map(str::to_owned),
            config,
            viewport,
        });
        self.refresh_plan(&mut state);
        (id, self.watch_rx.clone())
    }

    pub fn reconfigure(&self, config: ScreenStreamConfig) {
        self.reconfigure_with_viewport(config, None);
    }

    pub fn reconfigure_with_viewport(
        &self,
        config: ScreenStreamConfig,
        viewport: Option<TargetViewport>,
    ) {
        self.update_viewer(None, config, viewport);
    }

    pub(crate) fn update_viewer(
        &self,
        id: Option<u64>,
        config: ScreenStreamConfig,
        viewport: Option<TargetViewport>,
    ) {
        let mut state = self.state.lock().expect("screen manager lock");
        let Some(idx) = state
            .viewers
            .iter()
            .rposition(|v| id.is_none_or(|id| v.id == id))
        else {
            return;
        };
        let mut viewer = state.viewers.remove(idx);
        viewer.config = config;
        viewer.viewport = viewport;
        state.viewers.push(viewer);
        self.refresh_plan(&mut state);
    }

    // The latest request selects the shared screen. Remember the other
    // viewers' sizes and preferences to restore on close or disconnect.
    fn refresh_plan(&self, state: &mut ManagerState) {
        let Some(viewer) = state.viewers.last() else {
            state.viewport = None;
            state.session = None;
            self.clear_frame();
            return;
        };
        let (config, viewport) = viewer.shared_plan(&state.viewers);
        let display_changed = state.config.display_index != config.display_index;
        state.config = config;
        state.viewport = viewport;
        // Same-display changes keep the last valid frame and input bounds.
        // Retry a stopped capture even if the requested size hasn't changed.
        if display_changed || (!self.test_mode && !self.sync_live_worker_plan(state)) {
            self.restart(state);
        }
    }

    fn sync_live_worker_plan(&self, state: &ManagerState) -> bool {
        #[cfg(windows)]
        if let Some(session) = &state.session {
            session.worker.update_plan(CapturePlan {
                config: state.config,
                viewport: state.viewport,
                subscribers: state.viewers.len(),
            });
            return true;
        }
        #[cfg(target_os = "macos")]
        if let Some(session) = &state.session {
            *session.context.plan.lock().expect("capture plan lock") =
                macos::CapturePlan::new(state.config, state.viewport);
            // No plan lock is held while passing control to ScreenCaptureKit.
            return unsafe { macos_ffi::lan_sc_stream_update(session.raw_handle) != 0 };
        }
        let _ = state;
        false
    }

    fn clear_frame(&self) {
        self.watch_tx
            .send_if_modified(|value| value.take().is_some());
        if let Ok(mut rect) = self.active_rect.lock() {
            *rect = None;
        }
    }

    fn restart(&self, state: &mut ManagerState) {
        state.session = None;
        self.clear_frame();
        if !self.test_mode {
            state.session =
                self.start_native_session(state.config, state.viewport, state.viewers.len());
        }
    }

    pub fn unsubscribe(&self) {
        self.remove_viewer(None);
    }

    pub(crate) fn remove_viewer(&self, id: Option<u64>) {
        let mut state = self.state.lock().expect("screen manager lock");
        if let Some(idx) = state
            .viewers
            .iter()
            .rposition(|v| id.is_none_or(|id| v.id == id))
        {
            state.viewers.remove(idx);
            self.refresh_plan(&mut state);
        }
    }

    #[cfg(windows)]
    pub(crate) fn motion_stats(&self) -> MotionStats {
        *self.motion_stats.lock().expect("motion stats lock")
    }

    // A device can have multiple tabs or be online without viewing.
    // Keep the total and the per-pairing counts in one consistent snapshot.
    pub(crate) fn viewer_counts(&self) -> (usize, BTreeMap<String, usize>) {
        let state = self.state.lock().expect("screen manager lock");
        let mut counts = BTreeMap::new();
        for device in state.viewers.iter().filter_map(|v| v.device_id.as_ref()) {
            *counts.entry(device.clone()).or_default() += 1;
        }
        (state.viewers.len(), counts)
    }

    pub fn subscriber_count(&self) -> usize {
        self.state
            .lock()
            .expect("screen manager lock")
            .viewers
            .len()
    }

    pub fn inject_test_frame(&self, jpeg_bytes: &[u8], width: u16, height: u16) {
        self.inject_test_update(jpeg_bytes, width, height, None);
    }

    #[cfg(windows)]
    #[doc(hidden)]
    pub fn inject_test_desktop(&self, full: &[u8], bgra: &[u8], width: u16, height: u16) {
        assert!(self.test_mode);
        let desktop = self
            .state
            .lock()
            .expect("screen manager lock")
            .config
            .desktop;
        if let DesktopStream::Detail(window) = desktop {
            let mut encoded = Vec::new();
            let layout = windows::detail::encode(
                bgra,
                (width, height),
                window,
                false,
                &mut Vec::new(),
                &mut encoded,
            )
            .expect("valid synthetic desktop");
            self.inject_test_image(&encoded, width, height, None, Some(layout));
        } else {
            self.inject_test_frame(full, width, height);
        }
    }

    #[doc(hidden)]
    pub fn inject_test_update(
        &self,
        image: &[u8],
        width: u16,
        height: u16,
        region: Option<([u16; 4], &[u8])>,
    ) {
        self.inject_test_image(image, width, height, region, None);
    }

    fn inject_test_image(
        &self,
        image: &[u8],
        width: u16,
        height: u16,
        region: Option<([u16; 4], &[u8])>,
        detail: Option<[u16; 6]>,
    ) {
        assert!(self.test_mode);
        let seq = self
            .test_seq
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let rect = LogicalDisplayRect {
            x: 0.0,
            y: 0.0,
            width: f64::from(width),
            height: f64::from(height),
        };
        if let Ok(mut guard) = self.active_rect.lock() {
            *guard = Some(rect);
        }
        let mut frame =
            ScreenFrame::encode_image(seq, (0, 1), (width, height), rect, image, detail);
        if let Some((rect, png)) = region {
            frame.with_region(
                seq.wrapping_sub(1),
                rect,
                png,
                self.watch_tx.borrow().as_deref(),
            );
        }
        let _ = self.watch_tx.send_replace(Some(Arc::new(frame)));
    }

    fn start_native_session(
        &self,
        config: ScreenStreamConfig,
        viewport: Option<TargetViewport>,
        subscribers: usize,
    ) -> Option<NativeCaptureSession> {
        #[cfg(target_os = "macos")]
        {
            let _ = subscribers;
            let context = Arc::new(SharedCaptureContext {
                plan: Mutex::new(macos::CapturePlan::new(config, viewport)),
                tracker: Mutex::new(macos::FrameTracker::default()),
                watch_tx: self.watch_tx.clone(),
                active_rect: self.active_rect.clone(),
                seq: AtomicU32::new(0),
            });
            let raw_handle = unsafe {
                macos_ffi::lan_sc_stream_start(
                    config.display_index,
                    Arc::as_ptr(&context).cast(),
                    macos_settings,
                    macos_plan_frame,
                    on_macos_frame,
                )
            };
            if raw_handle.is_null() {
                return None;
            }
            Some(NativeCaptureSession {
                raw_handle,
                context,
            })
        }
        #[cfg(windows)]
        {
            let context = SharedCaptureContext {
                motion_stats: self.motion_stats.clone(),
                watch_tx: self.watch_tx.clone(),
                active_rect: self.active_rect.clone(),
                seq: AtomicU32::new(0),
            };
            let plan = CapturePlan {
                config,
                viewport,
                subscribers,
            };
            Some(NativeCaptureSession {
                worker: windows::Worker::start(plan, context)?,
            })
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = (config, viewport, subscribers);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_counts_only_screen_subscriptions_and_groups_tabs_by_pairing() {
        let manager = ScreenStreamManager::new_headless_for_test(Arc::new(Mutex::new(None)));
        let cfg = ScreenStreamConfig::default();
        let (first, _) = manager.subscribe_viewer(cfg, None, Some("mac"));
        let (second, _) = manager.subscribe_viewer(cfg, None, Some("mac"));
        let (tablet, _) = manager.subscribe_viewer(cfg, None, Some("tablet"));
        manager.update_viewer(Some(first), cfg, None);
        let (total, counts) = manager.viewer_counts();
        assert_eq!(total, 3);
        assert_eq!(counts.len(), 2);
        assert_eq!(counts["mac"], 2);
        assert_eq!(counts["tablet"], 1);
        manager.remove_viewer(Some(second));
        manager.remove_viewer(Some(tablet));
        assert_eq!(
            manager.viewer_counts(),
            (1, BTreeMap::from([("mac".into(), 1)]))
        );
        manager.remove_viewer(Some(first));
        assert_eq!(manager.viewer_counts(), (0, BTreeMap::new()));
    }

    fn detail_args() -> BTreeMap<String, String> {
        [
            ("preset", "native"),
            ("cursor", "local"),
            ("flow", "ack"),
            ("still", "png"),
            ("regions", "png"),
            ("detail", "3750,3606,6250,6394"),
            ("vw", "2880"),
            ("vh", "1806"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    #[test]
    fn detail_requires_a_valid_small_native_desktop_view_and_acknowledgements() {
        let (config, viewport, ack) = ScreenStreamConfig::from_subscribe_args(&detail_args());
        assert_eq!(
            config.desktop,
            DesktopStream::Detail(DetailWindow([3750, 3606, 6250, 6394]))
        );
        assert!(ack && viewport.is_none() && !config.draw_cursor);
        let mut touch = detail_args();
        touch.remove("cursor");
        let (tablet, viewport, ack) = ScreenStreamConfig::from_subscribe_args(&touch);
        assert!(ack && viewport.is_none() && tablet.draw_cursor);
        assert_eq!(tablet.desktop, config.desktop);
        for bad in [
            "",
            "0,0,10000,10000",
            "1,1,1,1",
            "5,1,3,2",
            "0,20,40,2",
            "0,0,10001,1",
            "-1,0,10,20",
            "0,0,1,1,2",
            "0,0,1",
            "0,1,,3",
            "0,0,100,99999999999999999999",
        ] {
            let mut args = detail_args();
            args.insert("detail".to_owned(), bad.to_owned());
            let (cfg, vp, _) = ScreenStreamConfig::from_subscribe_args(&args);
            assert_eq!(cfg.desktop, DesktopStream::Regions, "{bad}");
            assert_eq!(vp.unwrap().width, 2880);
        }
        for (name, value) in [
            ("flow", ""),
            ("still", ""),
            ("preset", "hd"),
            ("motion", "1080"),
        ] {
            let mut args = detail_args();
            args.insert(name.to_owned(), value.to_owned());
            let (cfg, _, _) = ScreenStreamConfig::from_subscribe_args(&args);
            assert!(!matches!(cfg.desktop, DesktopStream::Detail(_)));
        }
    }

    #[test]
    fn sharing_never_crops_another_viewer_and_restores_the_latest_window() {
        let (zoom, _, _) = ScreenStreamConfig::from_subscribe_args(&detail_args());
        for desktop in [
            DesktopStream::Shared,
            DesktopStream::Text,
            DesktopStream::Regions,
            zoom.desktop,
        ] {
            let mgr = ScreenStreamManager::new_headless_for_test(Arc::new(Mutex::new(None)));
            let (first, _) = mgr.subscribe_viewer(zoom, None, None);
            let (other, _) = mgr.subscribe_viewer(
                ScreenStreamConfig {
                    desktop,
                    ..Default::default()
                },
                None,
                None,
            );
            let moved = ScreenStreamConfig {
                desktop: DesktopStream::Detail(DetailWindow([0, 0, 2000, 3000])),
                ..zoom
            };
            mgr.update_viewer(Some(first), moved, None);
            assert!(!matches!(
                mgr.state.lock().unwrap().config.desktop,
                DesktopStream::Detail(_)
            ));
            mgr.remove_viewer(Some(other));
            assert_eq!(mgr.state.lock().unwrap().config, moved);
            mgr.remove_viewer(Some(first));
        }
    }

    #[test]
    fn compatible_desktops_share_retina_bounds_and_keep_local_cursors() {
        let manager = ScreenStreamManager::new_headless_for_test(Arc::new(Mutex::new(None)));
        let safari = ScreenStreamConfig {
            desktop: DesktopStream::Regions,
            draw_cursor: false,
            ..Default::default()
        };
        let edge = ScreenStreamConfig {
            desktop: DesktopStream::Text,
            draw_cursor: false,
            ..Default::default()
        };
        let full = Some(TargetViewport {
            width: 2880,
            height: 1806,
            stretch: false,
        });
        let window = Some(TargetViewport {
            width: 2828,
            height: 1086,
            stretch: false,
        });
        let (mac, _) = manager.subscribe_viewer(safari, window, Some("mac"));
        let (other, _) = manager.subscribe_viewer(edge, full, Some("desktop"));
        let check = |expected, pixels| {
            let state = manager.state.lock().unwrap();
            assert_eq!(state.config.desktop, expected);
            assert!(!state.config.draw_cursor);
            assert_eq!(
                state.config.preset.output_size_for_viewport(
                    3840,
                    2160,
                    state.viewport,
                    state.viewers.len()
                ),
                Some(pixels)
            );
        };
        check(DesktopStream::Regions, (2880, 1620));
        manager.update_viewer(Some(other), edge, window);
        check(DesktopStream::Regions, (1931, 1086));
        manager.update_viewer(Some(other), edge, None);
        check(DesktopStream::Regions, (3840, 2160));
        manager.remove_viewer(Some(other));
        check(DesktopStream::Regions, (1931, 1086));
        manager.remove_viewer(Some(mac));
    }

    #[test]
    fn restore_the_remaining_viewers_size_and_cursor_in_both_disconnect_orders() {
        for desktop_first in [false, true] {
            let manager = ScreenStreamManager::new_headless_for_test(Arc::new(Mutex::new(None)));
            let desktop = ScreenStreamConfig {
                desktop: DesktopStream::Adaptive,
                draw_cursor: false,
                ..Default::default()
            };
            let tablet = ScreenStreamConfig {
                desktop: DesktopStream::Regions,
                ..Default::default()
            };
            let retina = Some(TargetViewport {
                width: 2880,
                height: 1806,
                stretch: false,
            });
            let mobile = Some(TargetViewport {
                width: 2800,
                height: 1840,
                stretch: false,
            });
            let (mac, _) = manager.subscribe_viewer(desktop, retina, Some("mac"));
            let (pad, _) = manager.subscribe_viewer(tablet, mobile, Some("tablet"));
            for (id, cfg, vp) in [(pad, tablet, mobile), (mac, desktop, retina)] {
                manager.update_viewer(Some(id), cfg, vp);
                let plan = manager.state.lock().unwrap().config;
                assert_eq!(plan.desktop, DesktopStream::Regions);
                assert!(plan.draw_cursor);
            }
            let (first, last, config, viewport) = if desktop_first {
                (mac, pad, tablet, mobile)
            } else {
                (pad, mac, desktop, retina)
            };
            manager.remove_viewer(Some(first));
            manager.remove_viewer(Some(first));
            assert_eq!(manager.subscriber_count(), 1);
            {
                let state = manager.state.lock().unwrap();
                assert_eq!(state.config, config);
                assert_eq!(state.viewport, viewport);
            }
            manager.remove_viewer(Some(last));
            assert_eq!(manager.subscriber_count(), 0);
        }
    }
}

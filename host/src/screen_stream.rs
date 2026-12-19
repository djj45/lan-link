#[cfg(windows)]
mod windows;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenStreamConfig {
    pub display_index: u32,
    pub preset: ScreenQualityPreset,
}

impl Default for ScreenStreamConfig {
    fn default() -> Self {
        Self {
            display_index: 0,
            preset: ScreenQualityPreset::Native,
        }
    }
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
        let mut wire_bytes = Vec::with_capacity(SCREEN_FRAME_HEADER_LEN + jpeg_bytes.len());
        wire_bytes.push(SCREEN_FRAME_OPCODE);
        wire_bytes.push(display_index);
        wire_bytes.push(display_count.max(1));
        wire_bytes.push(0); // reserved flags
        wire_bytes.extend_from_slice(&pixel_width.to_be_bytes());
        wire_bytes.extend_from_slice(&pixel_height.to_be_bytes());
        wire_bytes.extend_from_slice(&seq.to_be_bytes());
        wire_bytes.extend_from_slice(jpeg_bytes);

        Self {
            seq,
            display_index,
            display_count: display_count.max(1),
            pixel_width,
            pixel_height,
            logical_rect,
            wire_bytes,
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
        pub pixel_width: u16,
        pub pixel_height: u16,
        pub logical_x: f64,
        pub logical_y: f64,
        pub logical_width: f64,
        pub logical_height: f64,
    }

    pub type LanScreenFrameCallback = extern "C" fn(
        user_data: *mut c_void,
        jpeg_ptr: *const u8,
        jpeg_len: usize,
        meta: LanScreenFrameMeta,
    );

    extern "C" {
        pub fn lan_sc_preflight_permission() -> u8;
        pub fn lan_sc_request_permission() -> u8;
        pub fn lan_sc_stream_start(
            display_index: u32,
            max_width: u32,
            target_fps: u32,
            jpeg_quality: f32,
            user_data: *mut c_void,
            callback: LanScreenFrameCallback,
        ) -> *mut c_void;
        pub fn lan_sc_stream_stop(handle: *mut c_void);
    }
}

#[cfg(any(target_os = "macos", windows))]
struct SharedCaptureContext {
    watch_tx: watch::Sender<Option<Arc<ScreenFrame>>>,
    active_rect: Arc<Mutex<Option<LogicalDisplayRect>>>,
    seq: AtomicU32,
}

struct NativeCaptureSession {
    #[cfg(windows)]
    _worker: windows::Worker,
    #[cfg(target_os = "macos")]
    raw_handle: *mut std::ffi::c_void,
    #[cfg(target_os = "macos")]
    ctx_ptr: *mut SharedCaptureContext,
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
            if !self.ctx_ptr.is_null() {
                drop(Box::from_raw(self.ctx_ptr));
                self.ctx_ptr = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(target_os = "macos")]
extern "C" fn on_macos_frame(
    user_data: *mut std::ffi::c_void,
    jpeg_ptr: *const u8,
    jpeg_len: usize,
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
        let seq = ctx.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = ScreenFrame::encode_new(
            seq,
            meta.display_index,
            meta.display_count,
            meta.pixel_width,
            meta.pixel_height,
            rect,
            jpeg_slice,
        );
        let _ = ctx.watch_tx.send_replace(Some(Arc::new(frame)));
    }
}

struct ManagerState {
    subscribers: usize,
    config: ScreenStreamConfig,
    session: Option<NativeCaptureSession>,
}

pub struct ScreenStreamManager {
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
            watch_tx,
            watch_rx,
            active_rect,
            state: Mutex::new(ManagerState {
                subscribers: 0,
                config: ScreenStreamConfig::default(),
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
        let mut guard = self.state.lock().expect("screen manager lock");
        guard.subscribers += 1;
        let need_restart = (!self.test_mode && guard.session.is_none()) || guard.config != config;
        guard.config = config;
        if need_restart {
            self.restart(&mut guard, config);
        }
        self.watch_rx.clone()
    }

    pub fn reconfigure(&self, config: ScreenStreamConfig) {
        let mut guard = self.state.lock().expect("screen manager lock");
        if guard.subscribers == 0
            || (guard.config == config && (self.test_mode || guard.session.is_some()))
        {
            guard.config = config;
            return;
        }
        guard.config = config;
        self.restart(&mut guard, config);
    }

    fn clear_frame(&self) {
        self.watch_tx
            .send_if_modified(|value| value.take().is_some());
        if let Ok(mut rect) = self.active_rect.lock() {
            *rect = None;
        }
    }

    fn restart(&self, state: &mut ManagerState, config: ScreenStreamConfig) {
        state.session = None;
        self.clear_frame();
        if !self.test_mode {
            state.session = self.start_native_session(config);
        }
    }

    pub fn unsubscribe(&self) {
        let mut guard = self.state.lock().expect("screen manager lock");
        guard.subscribers = guard.subscribers.saturating_sub(1);
        if guard.subscribers == 0 {
            guard.session = None;
            self.clear_frame();
        }
    }

    pub fn subscriber_count(&self) -> usize {
        self.state.lock().expect("screen manager lock").subscribers
    }

    pub fn inject_test_frame(&self, jpeg_bytes: &[u8], width: u16, height: u16) {
        let seq = self.test_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let rect = LogicalDisplayRect {
            x: 0.0,
            y: 0.0,
            width: f64::from(width),
            height: f64::from(height),
        };
        if let Ok(mut guard) = self.active_rect.lock() {
            *guard = Some(rect);
        }
        let frame = ScreenFrame::encode_new(seq, 0, 1, width, height, rect, jpeg_bytes);
        let _ = self.watch_tx.send_replace(Some(Arc::new(frame)));
    }

    fn start_native_session(&self, config: ScreenStreamConfig) -> Option<NativeCaptureSession> {
        #[cfg(target_os = "macos")]
        {
            let (max_width, fps, quality) = config.preset.params();
            let ctx = Box::new(SharedCaptureContext {
                watch_tx: self.watch_tx.clone(),
                active_rect: self.active_rect.clone(),
                seq: AtomicU32::new(0),
            });
            let ctx_ptr = Box::into_raw(ctx);
            let raw_handle = unsafe {
                macos_ffi::lan_sc_stream_start(
                    config.display_index,
                    max_width,
                    fps,
                    quality,
                    ctx_ptr as *mut std::ffi::c_void,
                    on_macos_frame,
                )
            };
            if raw_handle.is_null() {
                unsafe {
                    drop(Box::from_raw(ctx_ptr));
                }
                return None;
            }
            Some(NativeCaptureSession {
                raw_handle,
                ctx_ptr,
            })
        }
        #[cfg(windows)]
        {
            let context = SharedCaptureContext {
                watch_tx: self.watch_tx.clone(),
                active_rect: self.active_rect.clone(),
                seq: AtomicU32::new(0),
            };
            Some(NativeCaptureSession {
                _worker: windows::Worker::start(config, context)?,
            })
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = config;
            None
        }
    }
}

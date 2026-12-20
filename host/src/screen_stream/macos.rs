//! ScreenCaptureKit reports the Retina source size after choosing a display.
//! Resolve the viewer's request at that point, in physical pixels only, and
//! plan dirty-pixel JPEG / lossless PNG region updates on captured BGRA buffers.
use super::{DesktopStream, ScreenQualityPreset, ScreenStreamConfig, TargetViewport};
use std::time::{Duration, Instant};

pub(super) const FRAME_SKIP: u8 = 0;
pub(super) const FRAME_FULL_JPEG: u8 = 1;
pub(super) const FRAME_JPEG_WITH_REGION_PNG: u8 = 2;
pub(super) const FRAME_DEFER_SETTLE: u8 = 3;

pub(super) const SETTLE_DELAY: Duration = Duration::from_millis(180);
const MAX_REGION_PIXELS: usize = 384 * 1024;
const MAX_DISJOINT_MINOR_PIXELS: usize = 4608;
const MINOR_DURING_SETTLE_PIXELS: usize = 4608;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CapturePlan {
    preset: ScreenQualityPreset,
    viewport: Option<TargetViewport>,
    draw_cursor: bool,
    regions: bool,
}

// Keep in sync with LanScreenSettings in native/macos_screen_capture.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: f32,
    pub motion_quality: f32,
    pub shows_cursor: u32,
    pub regions: u32,
}

// Keep in sync with LanScreenFramePlan in native/macos_screen_capture.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FramePlan {
    pub jpeg_quality: f32,
    pub region_base_seq: u32,
    pub region_x: u16,
    pub region_y: u16,
    pub region_w: u16,
    pub region_h: u16,
    pub kind: u8,
    pub arm_settle: u8,
    pub is_clean_base: u8,
    pub _pad: u8,
}

impl FramePlan {
    pub const fn skip() -> Self {
        Self {
            jpeg_quality: 0.0,
            region_base_seq: 0,
            region_x: 0,
            region_y: 0,
            region_w: 0,
            region_h: 0,
            kind: FRAME_SKIP,
            arm_settle: 0,
            is_clean_base: 0,
            _pad: 0,
        }
    }

    const fn full_jpeg(jpeg_quality: f32, arm_settle: bool, is_clean_base: bool) -> Self {
        Self {
            jpeg_quality,
            region_base_seq: 0,
            region_x: 0,
            region_y: 0,
            region_w: 0,
            region_h: 0,
            kind: FRAME_FULL_JPEG,
            arm_settle: arm_settle as u8,
            is_clean_base: is_clean_base as u8,
            _pad: 0,
        }
    }

    const fn region_png(jpeg_quality: f32, base_seq: u32, rect: [u16; 4]) -> Self {
        Self {
            jpeg_quality,
            region_base_seq: base_seq,
            region_x: rect[0],
            region_y: rect[1],
            region_w: rect[2],
            region_h: rect[3],
            kind: FRAME_JPEG_WITH_REGION_PNG,
            arm_settle: 0,
            is_clean_base: 1,
            _pad: 0,
        }
    }

    const fn defer_settle(arm_if_idle: bool) -> Self {
        Self {
            jpeg_quality: 0.0,
            region_base_seq: 0,
            region_x: 0,
            region_y: 0,
            region_w: 0,
            region_h: 0,
            kind: FRAME_DEFER_SETTLE,
            arm_settle: arm_if_idle as u8,
            is_clean_base: 0,
            _pad: 0,
        }
    }
}

impl CapturePlan {
    pub fn new(config: ScreenStreamConfig, viewport: Option<TargetViewport>) -> Self {
        // ScreenCaptureKit fits the full display. Let the client handle a
        // stretched image instead of encoding letterbox bars into the JPEG.
        let viewport = viewport.filter(|v| {
            config.preset == ScreenQualityPreset::Native
                && !v.stretch
                && (320..=4096).contains(&v.width)
                && (240..=4096).contains(&v.height)
        });
        Self {
            preset: config.preset,
            viewport,
            draw_cursor: config.draw_cursor,
            regions: config.desktop == DesktopStream::Regions,
        }
    }

    pub fn resolve(self, source_width: u32, source_height: u32) -> Settings {
        let (w, h) = self
            .preset
            .output_size_for_viewport(
                source_width as i32,
                source_height as i32,
                self.viewport,
                1, // The manager has merged all viewers' bounds.
            )
            .unwrap_or((0, 0));
        // Round up to cover odd device-pixel viewports, never past the source.
        let even = |n: u16, limit: u32| (u32::from(n) + 1).min(limit) & !1;
        let width = even(w, source_width);
        let height = even(h, source_height);
        let (_, _, quality) = self.preset.params();
        // Unlock 60 Hz across presets; ScreenCaptureKit stays quiet when idle
        // and per-viewer ACK flow control adapts to slower links and decoders.
        let fps = 60;
        // CoreImage's compression scale is non-linear (0.54 on Retina matches
        // ~Q82 IJG). Keep scrolling compact, then settle back to `quality`.
        let pixels = u64::from(width) * u64::from(height);
        let motion_quality = match self.preset {
            ScreenQualityPreset::Native if pixels > 3_000_000 => 0.54,
            ScreenQualityPreset::Native => 0.64,
            ScreenQualityPreset::Hd => 0.52,
            ScreenQualityPreset::Balanced => 0.50,
            ScreenQualityPreset::Eco => 0.42,
        };
        Settings {
            width,
            height,
            fps,
            quality,
            motion_quality,
            shows_cursor: self.draw_cursor.into(),
            regions: self.regions.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelDiff {
    Identical,
    Localized([u16; 4]),
    /// Two or more tiny indicators (e.g. menu-bar dot + sidebar spinner) span a
    /// wide bounding box while changing < 1.5% of actual pixels.
    DisjointMinor,
    Major,
}

#[derive(Default)]
pub(super) struct FrameTracker {
    reference: Vec<u8>,
    size: (u16, u16),
    clean_seq: Option<u32>,
    reference_quality: f32,
    last_major_at: Option<Instant>,
    last_disjoint_at: Option<Instant>,
    last_patch: Option<[u16; 4]>,
    pending_clean: bool,
}

impl FrameTracker {
    pub fn plan(
        &mut self,
        bgra: &[u8],
        bytes_per_row: usize,
        size: (u16, u16),
        settings: Settings,
        settle_pass: bool,
        now: Instant,
    ) -> FramePlan {
        let (w, h) = (usize::from(size.0), usize::from(size.1));
        let Some(row_bytes) = w.checked_mul(4) else {
            return FramePlan::skip();
        };
        if !(1..=4096).contains(&w)
            || !(1..=4096).contains(&h)
            || bytes_per_row < row_bytes
            || bgra.len() < (h - 1) * bytes_per_row + row_bytes
        {
            return FramePlan::skip();
        }

        let Some(total_bytes) = row_bytes.checked_mul(h) else {
            return FramePlan::skip();
        };
        if self.size != size || self.reference.len() != total_bytes {
            self.copy_full(bgra, bytes_per_row, w, h);
            self.size = size;
            self.clean_seq = None;
            self.reference_quality = settings.quality;
            self.last_major_at = None;
            self.last_disjoint_at = None;
            self.last_patch = None;
            self.pending_clean = true;
            return FramePlan::full_jpeg(settings.quality, false, true);
        }

        if settings.quality > self.reference_quality + f32::EPSILON {
            self.clean_seq = None;
        }

        let limit = (w * h / 8).min(MAX_REGION_PIXELS);
        let major_pixels = (w * h / 64).clamp(1, MAX_DISJOINT_MINOR_PIXELS);
        let settled_due = settle_pass
            || self
                .last_major_at
                .is_none_or(|t| now.saturating_duration_since(t) >= SETTLE_DELAY);

        match diff_bgra(&self.reference, bgra, bytes_per_row, size, limit, major_pixels) {
            PixelDiff::Identical => {
                if self.clean_seq.is_none() && settled_due {
                    self.reference_quality = settings.quality;
                    self.last_major_at = None;
                    self.last_patch = None;
                    self.pending_clean = true;
                    FramePlan::full_jpeg(settings.quality, false, true)
                } else {
                    FramePlan::skip()
                }
            }
            PixelDiff::DisjointMinor => {
                // While recovering from active scrolling (`!settled_due`), emit
                // turnaround frames immediately at motion_quality without stalling.
                if !settled_due {
                    self.copy_full(bgra, bytes_per_row, w, h);
                    self.last_patch = None;
                    self.reference_quality = settings.motion_quality;
                    self.pending_clean = false;
                    return FramePlan::full_jpeg(settings.motion_quality, false, false);
                }
                let disjoint_due = settle_pass
                    || self.clean_seq.is_none()
                    || self
                        .last_disjoint_at
                        .is_none_or(|t| now.saturating_duration_since(t) >= SETTLE_DELAY);
                if disjoint_due {
                    self.copy_full(bgra, bytes_per_row, w, h);
                    self.last_disjoint_at = Some(now);
                    self.last_patch = None;
                    self.reference_quality = settings.quality;
                    self.last_major_at = None;
                    self.pending_clean = true;
                    FramePlan::full_jpeg(settings.quality, false, true)
                } else {
                    // Keep `self.reference` aligned with the last published frame so
                    // either a subsequent single-spinner tick emits a PNG patch or
                    // the trailing settle timer flushes the final crisp state.
                    FramePlan::defer_settle(true)
                }
            }
            PixelDiff::Major => {
                self.copy_full(bgra, bytes_per_row, w, h);
                self.last_patch = None;
                self.last_disjoint_at = None;
                if settings.motion_quality + f32::EPSILON < settings.quality {
                    self.clean_seq = None;
                    self.reference_quality = settings.motion_quality;
                    self.last_major_at = Some(now);
                    self.pending_clean = false;
                    FramePlan::full_jpeg(settings.motion_quality, true, false)
                } else {
                    self.reference_quality = settings.quality;
                    self.last_major_at = None;
                    self.pending_clean = true;
                    FramePlan::full_jpeg(settings.quality, false, true)
                }
            }
            PixelDiff::Localized(rect) => {
                self.copy_rect(bgra, bytes_per_row, w, rect);
                if let Some(base_seq) = self.clean_seq {
                    if settings.regions != 0 {
                        let merged = cover_nearby(rect, self.last_patch, size);
                        self.last_patch = Some(merged);
                        self.reference_quality = settings.quality;
                        self.pending_clean = true;
                        return FramePlan::region_png(settings.quality, base_seq, merged);
                    }
                    self.last_patch = None;
                    self.reference_quality = settings.quality;
                    self.pending_clean = true;
                    return FramePlan::full_jpeg(settings.quality, false, true);
                }

                // Recovering after lossy motion: never attach a PNG patch to a
                // reduced-quality motion base. Promote one clean full frame as
                // soon as the quiet period expires, even if a small spinner ticks.
                if settled_due {
                    self.reference_quality = settings.quality;
                    self.last_major_at = None;
                    self.last_patch = None;
                    self.pending_clean = true;
                    FramePlan::full_jpeg(settings.quality, false, true)
                } else {
                    let area = usize::from(rect[2]) * usize::from(rect[3]);
                    let extend_motion = area > MINOR_DURING_SETTLE_PIXELS;
                    if extend_motion {
                        self.last_major_at = Some(now);
                    }
                    self.last_patch = None;
                    self.reference_quality = settings.motion_quality;
                    self.pending_clean = false;
                    FramePlan::full_jpeg(settings.motion_quality, extend_motion, false)
                }
            }
        }
    }

    pub fn record_published(&mut self, seq: u32, is_clean_base: bool) {
        if is_clean_base && self.pending_clean {
            self.clean_seq = Some(seq);
        } else if !is_clean_base {
            self.clean_seq = None;
        }
    }

    fn copy_full(&mut self, bgra: &[u8], bytes_per_row: usize, width: usize, height: usize) {
        let row_bytes = width * 4;
        self.reference.resize(row_bytes * height, 0);
        if bytes_per_row == row_bytes {
            self.reference
                .copy_from_slice(&bgra[..row_bytes * height]);
            return;
        }
        for y in 0..height {
            let src = &bgra[y * bytes_per_row..y * bytes_per_row + row_bytes];
            let dst = &mut self.reference[y * row_bytes..(y + 1) * row_bytes];
            dst.copy_from_slice(src);
        }
    }

    fn copy_rect(&mut self, bgra: &[u8], bytes_per_row: usize, width: usize, rect: [u16; 4]) {
        let [left, top, rw, rh] = rect.map(usize::from);
        let row_bytes = width * 4;
        let col_start = left * 4;
        let col_end = (left + rw) * 4;
        for y in top..(top + rh) {
            let src = &bgra[y * bytes_per_row + col_start..y * bytes_per_row + col_end];
            let dst = &mut self.reference[y * row_bytes + col_start..y * row_bytes + col_end];
            dst.copy_from_slice(src);
        }
    }
}

fn cover_nearby(rect: [u16; 4], last: Option<[u16; 4]>, size: (u16, u16)) -> [u16; 4] {
    let Some([px, py, pw, ph]) = last else {
        return rect;
    };
    let [x, y, w, h] = rect;
    let left = x.min(px);
    let top = y.min(py);
    let width = (x + w).max(px + pw) - left;
    let height = (y + h).max(py + ph) - top;
    let max_area = usize::from(size.0) * usize::from(size.1) / 8;
    if width <= 128 && height <= 128 && usize::from(width) * usize::from(height) <= max_area {
        [left, top, width, height]
    } else {
        rect
    }
}

fn diff_bgra(
    previous: &[u8],
    current: &[u8],
    bytes_per_row: usize,
    size: (u16, u16),
    limit: usize,
    major_pixels: usize,
) -> PixelDiff {
    let (w, h) = (usize::from(size.0), usize::from(size.1));
    let row_bytes = w * 4;
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0usize, 0usize);
    let mut changed_pixels = 0usize;
    for y in 0..h {
        let before = &previous[y * row_bytes..(y + 1) * row_bytes];
        let now = &current[y * bytes_per_row..y * bytes_per_row + row_bytes];
        if before == now {
            continue;
        }
        let mut row_first = None;
        let mut row_last = 0usize;
        for (x, (a, b)) in before.chunks_exact(4).zip(now.chunks_exact(4)).enumerate() {
            // Ignore the alpha channel on opaque desktop IOSurfaces.
            if a[..3] != b[..3] {
                if row_first.is_none() {
                    row_first = Some(x);
                }
                row_last = x + 1;
                changed_pixels += 1;
            }
        }
        let Some(x) = row_first else {
            continue;
        };
        left = left.min(x);
        right = right.max(row_last);
        top = top.min(y);
        bottom = y + 1;
        if (right - left) * (bottom - top) > limit && changed_pixels > major_pixels {
            return PixelDiff::Major;
        }
    }
    if bottom == 0 {
        PixelDiff::Identical
    } else if (right - left) * (bottom - top) > limit {
        PixelDiff::DisjointMinor
    } else {
        PixelDiff::Localized([
            left as u16,
            top as u16,
            (right - left) as u16,
            (bottom - top) as u16,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn fitted(width: u16, height: u16) -> TargetViewport {
        TargetViewport {
            width,
            height,
            stretch: false,
        }
    }

    #[test]
    fn chrome_window_uses_device_pixels_and_the_local_cursor() {
        let args = BTreeMap::from([
            ("preset".into(), "native".into()),
            ("cursor".into(), "local".into()),
            ("flow".into(), "ack".into()),
            ("still".into(), "png".into()),
            ("vw".into(), "1879".into()),
            ("vh".into(), "1694".into()),
        ]);
        let (config, viewport, _) = ScreenStreamConfig::from_subscribe_args(&args);
        assert_eq!(
            CapturePlan::new(config, viewport).resolve(2880, 1864),
            Settings {
                width: 1880,
                height: 1216,
                fps: 60,
                quality: 0.92,
                motion_quality: 0.64,
                shows_cursor: 0,
                regions: 0,
            }
        );
    }

    #[test]
    fn tablet_regions_subscription_enables_png_patches_and_compact_5mp_motion() {
        let args = BTreeMap::from([
            ("preset".into(), "native".into()),
            ("flow".into(), "ack".into()),
            ("still".into(), "png".into()),
            ("regions".into(), "png".into()),
            ("vw".into(), "2800".into()),
            ("vh".into(), "1840".into()),
        ]);
        let (config, viewport, _) = ScreenStreamConfig::from_subscribe_args(&args);
        let resolved = CapturePlan::new(config, viewport).resolve(2880, 1864);
        assert_eq!(
            resolved,
            Settings {
                width: 2800,
                height: 1812,
                fps: 60,
                quality: 0.92,
                motion_quality: 0.54,
                shows_cursor: 1,
                regions: 1,
            }
        );
    }

    #[test]
    fn height_limits_and_zoom_preserve_aspect_and_stop_at_native_size() {
        let config = ScreenStreamConfig::default();
        let fit = |w, h| CapturePlan::new(config, Some(fitted(w, h))).resolve(2880, 1864);
        let short = fit(3500, 932);
        assert_eq!((short.width, short.height, short.fps), (1440, 932, 60));
        let zoom = fit(2400, 2000);
        assert_eq!((zoom.width, zoom.height, zoom.fps), (2400, 1554, 60));
        let full = fit(4096, 4096);
        assert_eq!((full.width, full.height, full.fps), (2880, 1864, 60));
        assert_eq!(full.shows_cursor, 1);
        for vp in [
            None,
            Some(TargetViewport {
                stretch: true,
                ..fitted(1080, 720)
            }),
            Some(fitted(12, 30)),
        ] {
            assert_eq!(CapturePlan::new(config, vp).resolve(2880, 1864), full);
        }
    }

    #[test]
    fn fixed_presets_ignore_resize_and_unlock_60fps_with_native_bounds() {
        use ScreenQualityPreset::*;
        for preset in [Eco, Balanced, Hd] {
            let config = ScreenStreamConfig {
                preset,
                ..Default::default()
            };
            let got = CapturePlan::new(config, Some(fitted(1024, 768))).resolve(2880, 1864);
            let (max_w, _, settled_q) = preset.params();
            assert_eq!((got.width, got.fps, got.quality), (max_w, 60, settled_q));
            assert!(got.motion_quality < got.quality);
        }
        let plan = CapturePlan::new(ScreenStreamConfig::default(), None);
        for (w, h) in [(5400, 9600), (5120, 2880), (1921, 1081), (720, 1280)] {
            let got = plan.resolve(w, h);
            assert!(got.width <= w.min(4096) && got.height <= h.min(4096));
            assert_eq!((got.width | got.height) % 2, 0);
            assert!((got.width * h).abs_diff(got.height * w) <= 2 * w.max(h));
        }
    }

    #[test]
    fn tracker_skips_unchanged_frames_coalesces_spinners_and_settles_after_scroll() {
        let size = (320u16, 240u16);
        // Simulate 64-byte IOSurface row padding: 320 * 4 = 1280 + 64 = 1344 bytes/row.
        let stride = 1344usize;
        let mut buf = vec![40u8; stride * usize::from(size.1)];
        let settings = Settings {
            width: 320,
            height: 240,
            fps: 60,
            quality: 0.92,
            motion_quality: 0.54,
            shows_cursor: 1,
            regions: 1,
        };
        let t0 = Instant::now();
        let mut tracker = FrameTracker::default();

        // 1. First frame always emits settled full JPEG even if SCStream reported no dirty rect.
        let first = tracker.plan(&buf, stride, size, settings, false, t0);
        assert_eq!(first.kind, FRAME_FULL_JPEG);
        assert_eq!(first.jpeg_quality, 0.92);
        assert_eq!(first.is_clean_base, 1);
        tracker.record_published(1, true);

        // 2. Identical frame (or alpha-only change + stride garbage) skips completely.
        buf[3] = 255;
        buf[1285] = 99; // Inside stride padding beyond width * 4!
        let same = tracker.plan(&buf, stride, size, settings, false, t0 + Duration::from_millis(16));
        assert_eq!(same.kind, FRAME_SKIP);

        // 3. Localized spinner ticks emit PNG regions covering prior positions.
        let put_px = |b: &mut [u8], x: usize, y: usize, val: u8| {
            let idx = y * stride + x * 4;
            b[idx..idx + 3].fill(val);
        };
        put_px(&mut buf, 100, 80, 220);
        let p1 = tracker.plan(&buf, stride, size, settings, false, t0 + Duration::from_millis(32));
        assert_eq!(p1.kind, FRAME_JPEG_WITH_REGION_PNG);
        assert_eq!(p1.region_base_seq, 1);
        assert_eq!(
            [p1.region_x, p1.region_y, p1.region_w, p1.region_h],
            [100, 80, 1, 1]
        );
        tracker.record_published(2, true);

        put_px(&mut buf, 112, 90, 240);
        let p2 = tracker.plan(&buf, stride, size, settings, false, t0 + Duration::from_millis(48));
        assert_eq!(p2.kind, FRAME_JPEG_WITH_REGION_PNG);
        assert_eq!(p2.region_base_seq, 2);
        assert_eq!(
            [p2.region_x, p2.region_y, p2.region_w, p2.region_h],
            [100, 80, 13, 11]
        );
        tracker.record_published(3, true);

        // 4. Full-screen scroll drops to motion_quality and arms the settle timer.
        buf.fill(180);
        let scroll = tracker.plan(&buf, stride, size, settings, false, t0 + Duration::from_millis(64));
        assert_eq!(scroll.kind, FRAME_FULL_JPEG);
        assert_eq!(scroll.jpeg_quality, 0.54);
        assert_eq!(scroll.arm_settle, 1);
        assert_eq!(scroll.is_clean_base, 0);
        tracker.record_published(4, false);

        // 5. Tiny spinner tick before SETTLE_DELAY must NOT attach a PNG patch to lossy seq 4,
        //    nor reset the settle deadline.
        put_px(&mut buf, 50, 50, 10);
        let during_cooldown = tracker.plan(
            &buf,
            stride,
            size,
            settings,
            false,
            t0 + Duration::from_millis(120),
        );
        assert_eq!(during_cooldown.kind, FRAME_FULL_JPEG);
        assert_eq!(during_cooldown.jpeg_quality, 0.54);
        assert_eq!(during_cooldown.arm_settle, 0);
        assert_eq!(during_cooldown.is_clean_base, 0);
        tracker.record_published(5, false);

        // 6. Settle pass promotes one clean 0.92 reference, re-enabling PNG patches on seq 6.
        let settled = tracker.plan(
            &buf,
            stride,
            size,
            settings,
            true,
            t0 + Duration::from_millis(250),
        );
        assert_eq!(settled.kind, FRAME_FULL_JPEG);
        assert_eq!(settled.jpeg_quality, 0.92);
        assert_eq!(settled.is_clean_base, 1);
        tracker.record_published(6, true);

        put_px(&mut buf, 60, 60, 25);
        let resumed_patch = tracker.plan(
            &buf,
            stride,
            size,
            settings,
            false,
            t0 + Duration::from_millis(266),
        );
        assert_eq!(resumed_patch.kind, FRAME_JPEG_WITH_REGION_PNG);
        assert_eq!(resumed_patch.region_base_seq, 6);

        // 7. Two tiny indicators at opposite corners (wide bbox, < 1.5% pixels) keep full
        //    settled quality instead of dropping to motion_quality, and throttle bursts.
        put_px(&mut buf, 2, 2, 250);
        put_px(&mut buf, 317, 237, 250);
        let disjoint1 = tracker.plan(
            &buf,
            stride,
            size,
            settings,
            false,
            t0 + Duration::from_millis(282),
        );
        assert_eq!(disjoint1.kind, FRAME_FULL_JPEG);
        assert_eq!(disjoint1.jpeg_quality, 0.92);
        assert_eq!(disjoint1.is_clean_base, 1);
        tracker.record_published(7, true);

        put_px(&mut buf, 3, 2, 240);
        put_px(&mut buf, 316, 237, 240);
        let disjoint_deferred = tracker.plan(
            &buf,
            stride,
            size,
            settings,
            false,
            t0 + Duration::from_millis(298),
        );
        assert_eq!(disjoint_deferred.kind, FRAME_DEFER_SETTLE);

        let disjoint_flushed = tracker.plan(
            &buf,
            stride,
            size,
            settings,
            true,
            t0 + Duration::from_millis(485),
        );
        assert_eq!(disjoint_flushed.kind, FRAME_FULL_JPEG);
        assert_eq!(disjoint_flushed.jpeg_quality, 0.92);
        assert_eq!(disjoint_flushed.is_clean_base, 1);
    }
}

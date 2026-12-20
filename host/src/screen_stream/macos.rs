//! ScreenCaptureKit reports the Retina source size after choosing a display.
//! Resolve the viewer's request at that point, in physical pixels only.
use super::{ScreenQualityPreset, ScreenStreamConfig, TargetViewport};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CapturePlan {
    preset: ScreenQualityPreset,
    viewport: Option<TargetViewport>,
    draw_cursor: bool,
}

// Keep in sync with LanScreenSettings in native/macos_screen_capture.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: f32,
    pub shows_cursor: u32,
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
        let (_, default_fps, quality) = self.preset.params();
        // Spend the savings from downscaling on motion. Limit the encoder
        // work to roughly a 2880x1864 Retina display at the original 30 Hz.
        // Preserve the 1:1 and fixed-preset budgets and the original floor.
        let fps = if self.viewport.is_some() {
            const PIXELS_PER_SECOND: u32 = 2880 * 1864 * 30;
            (PIXELS_PER_SECOND / (width * height).max(1)).clamp(default_fps, 60)
        } else {
            default_fps
        };
        Settings {
            width,
            height,
            fps,
            quality,
            shows_cursor: self.draw_cursor.into(),
        }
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
                shows_cursor: 0,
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
        assert_eq!((zoom.width, zoom.height), (2400, 1554));
        assert!((30..60).contains(&zoom.fps));
        let full = fit(4096, 4096);
        assert_eq!((full.width, full.height, full.fps), (2880, 1864, 30));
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
    fn fixed_presets_ignore_resize_and_native_bounds_both_axes() {
        use ScreenQualityPreset::*;
        for preset in [Eco, Balanced, Hd] {
            let config = ScreenStreamConfig {
                preset,
                ..Default::default()
            };
            let got = CapturePlan::new(config, Some(fitted(1024, 768))).resolve(2880, 1864);
            assert_eq!((got.width, got.fps, got.quality), preset.params());
        }
        let plan = CapturePlan::new(ScreenStreamConfig::default(), None);
        for (w, h) in [(5400, 9600), (5120, 2880), (1921, 1081), (720, 1280)] {
            let got = plan.resolve(w, h);
            assert!(got.width <= w.min(4096) && got.height <= h.min(4096));
            assert_eq!((got.width | got.height) % 2, 0);
            assert!((got.width * h).abs_diff(got.height * w) <= 2 * w.max(h));
        }
    }
}

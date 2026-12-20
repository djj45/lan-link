//! Lossless updates for localized changes on an already sharp desktop.
//! Always compare actual scaled pixels. DXGI's dirty bounds alone can miss
//! changes outside the rectangle after filtering or a dropped capture.
use super::{encode_still_png, settle_delay, DesktopStream, Encoding};
use std::{sync::Arc, time::Instant};

#[derive(Clone)]
pub(super) struct Reference {
    pub seq: u32,
    pub pixels: Arc<Vec<u8>>,
    last_patch: Option<[u16; 4]>,
    // Motion pixels are for change detection only. They must never be a
    // patch base: a palette or a scrolling JPEG may have discarded detail.
    motion_at: Option<Instant>,
}

pub(super) struct Plan {
    pub encoding: Encoding,
    motion_at: Option<Instant>,
    patch: Option<(u32, [u16; 4])>,
}

impl Plan {
    pub fn choose(
        requested: Encoding,
        previous: Option<&Reference>,
        pixels: &[u8],
        size: (u16, u16),
        now: Instant,
    ) -> Self {
        let mut plan = Self {
            encoding: requested,
            motion_at: (requested == Encoding::TextMotion).then_some(now),
            patch: None,
        };
        if !matches!(requested, Encoding::TextMotion | Encoding::Local) {
            return plan;
        }
        let Some(before) = previous else { return plan };
        let Some(rect) = bounds(&before.pixels, pixels, size) else {
            return plan;
        };
        let area = usize::from(rect[2]) * usize::from(rect[3]);
        let frame_area = usize::from(size.0) * usize::from(size.1);
        if requested == Encoding::TextMotion && area > (frame_area / 32).min(64 * 1024) {
            return plan;
        }
        if let Some(last_motion) = before.motion_at {
            // A spinner may keep resetting DXGI's idle timer forever. Allow
            // only tiny changes through the quiet period before establishing
            // one independent RGB reference, even if DXGI dirties a window.
            if requested == Encoding::TextMotion {
                if now.saturating_duration_since(last_motion)
                    >= settle_delay(DesktopStream::Regions, size)
                {
                    plan.encoding = Encoding::Reference;
                    plan.motion_at = None;
                } else {
                    plan.motion_at = Some(last_motion);
                }
            }
        } else {
            plan.encoding = Encoding::Local;
            plan.motion_at = None;
            plan.patch = Some((before.seq, rect));
        }
        plan
    }

    pub fn reference(&self, seq: u32, pixels: Vec<u8>, last_patch: Option<[u16; 4]>) -> Reference {
        Reference {
            seq,
            pixels: Arc::new(pixels),
            last_patch,
            motion_at: self.motion_at,
        }
    }

    // Full fallback encoding can take longer than one capture interval.
    // Another worker may have published in between. Recheck the actual new
    // base instead of losing every second patch to an outdated comparison.
    pub fn update(
        &self,
        current: Option<Reference>,
        pixels: &[u8],
        size: (u16, u16),
        png: &mut Vec<u8>,
    ) -> Option<(u32, [u16; 4])> {
        let before = current.filter(|r| r.motion_at.is_none())?;
        let rect = match self.patch {
            Some((seq, rect)) if seq == before.seq => rect,
            _ => bounds(&before.pixels, pixels, size)?,
        };
        let rect = cover_nearby(rect, before.last_patch, size);
        encode_crop(pixels, size, rect, png)?;
        Some((before.seq, rect))
    }
}

// A moving dot dirties a different part of its spinner each time. Include
// the preceding small patch so a viewer can skip intermediate rotations.
// Never grow to cover a whole cursor trail or two distant widgets.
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

fn bounds(previous: &[u8], current: &[u8], size: (u16, u16)) -> Option<[u16; 4]> {
    let (w, h) = (usize::from(size.0), usize::from(size.1));
    if !(1..=4096).contains(&w)
        || !(1..=4096).contains(&h)
        || previous.len() != current.len()
        || current.len() != w * h * 4
    {
        return None;
    }
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
    let stride = w * 4;
    // Cap both work and packet size for distant widgets, scrolling or video.
    let limit = (w * h / 8).min(384 * 1024);
    for (y, (before, now)) in previous
        .chunks_exact(stride)
        .zip(current.chunks_exact(stride))
        .enumerate()
    {
        if before == now {
            continue;
        }
        let old = before.as_chunks::<4>().0;
        let new = now.as_chunks::<4>().0;
        let mut diff = old.iter().zip(new);
        // The source alpha byte is undefined on some desktop surfaces.
        let Some(x) = diff.position(|(a, b)| a[..3] != b[..3]) else {
            continue;
        };
        let end = diff
            .rposition(|(a, b)| a[..3] != b[..3])
            .map_or(x + 1, |n| x + 2 + n);
        left = left.min(x);
        right = right.max(end);
        top = top.min(y);
        bottom = y + 1;
        if (right - left) * (bottom - top) > limit {
            return None;
        }
    }
    // An identical desktop (including an alpha-only change) needs no JPEG
    // repaint. A one-pixel lossless refresh keeps the sequence in sync.
    if bottom == 0 {
        (left, top, right, bottom) = (0, 0, 1, 1);
    }
    Some([
        left as u16,
        top as u16,
        (right - left) as u16,
        (bottom - top) as u16,
    ])
}

fn encode_crop(current: &[u8], size: (u16, u16), rect: [u16; 4], png: &mut Vec<u8>) -> Option<()> {
    let [left, top, width, height] = rect.map(usize::from);
    let stride = usize::from(size.0) * 4;
    let right = left + width;
    let bottom = top + height;
    let mut crop = Vec::with_capacity(width * height * 4);
    for y in top..bottom {
        crop.extend_from_slice(&current[y * stride + left * 4..y * stride + right * 4]);
    }
    encode_still_png(&crop, (rect[2], rect[3]), png)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(
        previous: &[u8],
        current: &[u8],
        size: (u16, u16),
        png: &mut Vec<u8>,
    ) -> Option<[u16; 4]> {
        let rect = bounds(previous, current, size)?;
        encode_crop(current, size, rect, png)?;
        Some(rect)
    }

    #[test]
    fn continuous_tiny_updates_promote_one_clean_base_after_the_quiet_period() {
        let t = Instant::now();
        let size = (1920, 1080);
        let mut pixels = vec![255; 1920 * 1080 * 4];
        let choose = |previous: Option<&Reference>, data: &[u8], millis| {
            Plan::choose(
                Encoding::TextMotion,
                previous,
                data,
                size,
                t + std::time::Duration::from_millis(millis),
            )
        };
        let moving = choose(None, &pixels, 0).reference(7, pixels.clone(), None);
        pixels[4] = 45;
        let almost = choose(Some(&moving), &pixels, 449);
        assert!(matches!(almost.encoding, Encoding::TextMotion));
        assert!(almost.patch.is_none());
        let next = almost.reference(8, pixels.clone(), None);
        pixels[4] = 65;
        let refresh = choose(Some(&next), &pixels, 450);
        assert!(matches!(refresh.encoding, Encoding::Reference));
        assert!(refresh.patch.is_none());
        let clean = refresh.reference(9, pixels.clone(), None);
        pixels[4] = 130;
        let local = choose(Some(&clean), &pixels, 478);
        assert!(matches!(local.encoding, Encoding::Local));
        let mut png = Vec::new();
        assert_eq!(
            local.update(Some(clean), &pixels, size, &mut png),
            Some((9, [1, 0, 1, 1]))
        );
        assert_eq!(png[25], 2); // true-colour PNG
        assert!(local
            .update(Some(moving), &pixels, size, &mut png)
            .is_none());
        let reference = local.reference(10, pixels.clone(), None);
        pixels.fill(0);
        let scroll = choose(Some(&reference), &pixels, 510);
        assert!(matches!(scroll.encoding, Encoding::TextMotion));
        assert!(scroll.patch.is_none());
        let moving = scroll.reference(11, pixels.clone(), None);
        assert!(matches!(
            choose(Some(&moving), &pixels, 700).encoding,
            Encoding::TextMotion
        ));
    }

    #[test]
    fn patches_follow_the_latest_clean_reference_when_encoders_overlap() {
        let now = Instant::now();
        let size = (320, 240);
        let mut pixels = vec![0; 320 * 240 * 4];
        let clean = Plan::choose(Encoding::Reference, None, &pixels, size, now);
        let before = clean.reference(10, pixels.clone(), None);
        pixels[4] = 20;
        let local = Plan::choose(Encoding::TextMotion, Some(&before), &pixels, size, now);
        assert_eq!(local.patch, Some((10, [1, 0, 1, 1])));
        let mut middle = pixels.clone();
        middle[24] = 50;
        let newer = clean.reference(11, middle, None);
        let mut png = Vec::new();
        assert_eq!(
            local.update(Some(newer), &pixels, size, &mut png),
            Some((11, [6, 0, 1, 1]))
        );
        assert!(local.update(None, &pixels, size, &mut png).is_none());
        let incompatible = clean.reference(12, vec![0; 40 * 40 * 4], None);
        assert!(local
            .update(Some(incompatible), &pixels, size, &mut png)
            .is_none());
    }

    #[test]
    fn moving_spinner_replaces_all_its_earlier_positions_without_growing_a_trail() {
        let size = (320, 240);
        let now = Instant::now();
        let mut pixels = vec![255; 320 * 240 * 4];
        let clean = Plan::choose(Encoding::Reference, None, &pixels, size, now);
        let mut before = clean.reference(5, pixels.clone(), None);
        let mut png = Vec::new();
        for (i, (x, y)) in [(80, 50), (95, 60), (80, 75), (65, 60)]
            .into_iter()
            .enumerate()
        {
            pixels.fill(255);
            pixels[(y * 320 + x) * 4] = 0;
            let plan = Plan::choose(Encoding::TextMotion, Some(&before), &pixels, size, now);
            let (base, rect) = plan.update(Some(before), &pixels, size, &mut png).unwrap();
            assert_eq!(base, i as u32 + 5);
            assert!(rect[0] <= 80 && rect[1] <= 50);
            assert!(rect[0] + rect[2] > 80 && rect[1] + rect[3] > 50);
            before = plan.reference(base + 1, pixels.clone(), Some(rect));
        }
        assert_eq!(before.last_patch, Some([65, 50, 31, 26]));
        let far = [265, 61, 12, 12];
        assert_eq!(cover_nearby(far, before.last_patch, size), far);
        let next = [99, 95, 10, 10];
        assert_eq!(cover_nearby(next, Some([0, 0, 10, 10]), size), next); // > 1/8 of image
    }

    #[test]
    fn exact_changed_pixels_include_disjoint_rows_and_the_last_column() {
        let before = vec![0; 64 * 32 * 4];
        let mut now = before.clone();
        now[3] = 255;
        for (x, y) in [(50, 23), (57, 23), (63, 31)] {
            let i = (y * 64 + x) * 4;
            now[i..i + 4].copy_from_slice(&[30, 20, 10, 255]);
        }
        let mut png = Vec::new();
        assert_eq!(
            encode(&before, &now, (64, 32), &mut png),
            Some([50, 23, 14, 9])
        );
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
            .read_info()
            .unwrap();
        let mut rgb = vec![0; 14 * 9 * 3];
        let info = reader.next_frame(&mut rgb).unwrap();
        assert_eq!((info.width, info.height), (14, 9));
        for y in 0..9 {
            for x in 0..14 {
                let source = ((y + 23) * 64 + x + 50) * 4;
                let dest = (y * 14 + x) * 3;
                assert_eq!(
                    &rgb[dest..dest + 3],
                    &[now[source + 2], now[source + 1], now[source]]
                );
            }
        }
    }

    #[test]
    fn rejects_large_or_mismatched_updates_and_handles_a_caret() {
        let mut png = Vec::new();
        let before = vec![0; 80 * 48 * 4];
        let mut now = before.clone();
        now[3] = 255;
        assert_eq!(
            encode(&before, &now, (80, 48), &mut png),
            Some([0, 0, 1, 1])
        );
        for row in 10..30 {
            now[(row * 80 + 55) * 4] = 200;
        }
        assert_eq!(
            encode(&before, &now, (80, 48), &mut png),
            Some([55, 10, 1, 20])
        );
        now[0] = 255;
        assert!(encode(&before, &now, (80, 48), &mut png).is_none());
        assert!(encode(&before, &now[4..], (80, 48), &mut png).is_none());
        assert!(encode(&[], &[], (0, 0), &mut png).is_none());
    }
}

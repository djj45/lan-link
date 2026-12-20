//! A single independently decodable picture for a zoomed desktop. Keep the
//! visible area at source resolution and put a small live overview below it.
//! No part of a previous desktop is exposed while the viewport is moving.
use super::{encode_bgra_jpeg, encode_png, SamplingFactor};
use crate::screen_stream::DetailWindow;

const PREVIEW_STEP: usize = 8;
const MAX_PIXELS: usize = 5 * 1024 * 1024;
const WIDE_MAX_PIXELS: usize = 6400 * 1024;

fn axis(first: u16, last: u16, side: usize, divisor: usize) -> (usize, usize) {
    let low = usize::from(first) * side / 10000;
    let high = (usize::from(last) * side).div_ceil(10000);
    // Leave a guard band for small pans and keep JPEG blocks aligned.
    let extra = (high - low).checked_div(divisor).map_or(0, |v| v.max(8));
    let start = low.saturating_sub(extra) & !7;
    let end = (high + extra).next_multiple_of(8).min(side);
    (start, end - start)
}

fn pack(
    pixels: &[u8],
    size: (u16, u16),
    window: DetailWindow,
    image: &mut Vec<u8>,
) -> Option<[u16; 6]> {
    let (w, h) = (usize::from(size.0), usize::from(size.1));
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) || pixels.len() != w * h * 4 {
        return None;
    }
    let [x0, y0, x1, y1] = window.0;
    // Older viewers only request windows up to 54% of the source and
    // validate against 5 Mi pixels. Preserve their original decode limit.
    let area = u32::from(x1 - x0) * u32::from(y1 - y0);
    let limit = if area > 54_000_000 {
        WIDE_MAX_PIXELS
    } else {
        MAX_PIXELS
    };
    let pw = w.div_ceil(PREVIEW_STEP);
    let ph = h.div_ceil(PREVIEW_STEP);
    // At intermediate zoom a fixed guard band can tip a valid viewport
    // over the decode budget. Shrink the margin before falling back to 4K.
    let (x, y, width, height) = [12, 24, 48, 96, 0].into_iter().find_map(|divisor| {
        let (x, width) = axis(x0, x1, w, divisor);
        let (y, height) = axis(y0, y1, h, divisor);
        let count = width.max(pw) * (height + ph);
        (height + ph <= 4096 && count <= limit && count < w * h).then_some((x, y, width, height))
    })?;
    let stride = width.max(pw);
    let rows = height + ph;
    image.resize(rows * stride * 4, 0);
    let (detail, overview) = image.split_at_mut(height * stride * 4);
    for (i, row) in detail.chunks_exact_mut(stride * 4).enumerate() {
        let start = ((y + i) * w + x) * 4;
        row[..width * 4].copy_from_slice(&pixels[start..start + width * 4]);
        row[width * 4..].fill(0);
    }
    // Sample four distributed points per preview pixel. Always refresh the
    // padding too, as buffers are recycled across display changes.
    for (j, row) in overview.chunks_exact_mut(stride * 4).enumerate() {
        let a = (j * PREVIEW_STEP + 2).min(h - 1) * w;
        let b = (j * PREVIEW_STEP + 5).min(h - 1) * w;
        for (i, dst) in row[..pw * 4].as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let c = (i * PREVIEW_STEP + 2).min(w - 1);
            let d = (i * PREVIEW_STEP + 5).min(w - 1);
            for k in 0..3 {
                let sample = |index: usize| u16::from(pixels[index * 4 + k]);
                dst[k] =
                    ((sample(a + c) + sample(a + d) + sample(b + c) + sample(b + d) + 2) / 4) as u8;
            }
            dst[3] = 255;
        }
        row[pw * 4..].fill(0);
    }
    Some([
        x as u16,
        y as u16,
        width as u16,
        height as u16,
        pw as u16,
        ph as u16,
    ])
}

// Text and UI backgrounds compress well as PNG. Do not spend time trying
// lossless compression on every frame of a photographic or video scene.
fn mostly_flat(image: &[u8], width: usize, height: usize, stride: usize) -> bool {
    let mut flat = 0;
    let mut total = 0;
    for row in image.chunks_exact(stride * 4).take(height).step_by(7) {
        for pair in row[..width * 4].as_chunks::<8>().0.iter().step_by(5) {
            total += 1;
            if pair[..3] == pair[4..7] {
                flat += 1;
            }
        }
    }
    total != 0 && flat * 100 >= total * 64
}

pub(in crate::screen_stream) fn encode(
    pixels: &[u8],
    size: (u16, u16),
    window: DetailWindow,
    still: bool,
    scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Option<[u16; 6]> {
    let layout = pack(pixels, size, window, scratch)?;
    let [_, _, w, h, pw, ph] = layout;
    let packed = (w.max(pw), h + ph);
    let text = mostly_flat(scratch, w.into(), h.into(), packed.0.into());
    if (still || text)
        && encode_png(scratch, packed, out, text).is_some()
        && (still || out.len() <= 576 * 1024)
    {
        return Some(layout);
    }
    encode_bgra_jpeg(
        scratch,
        packed.0,
        packed.1,
        if still { 97 } else { 92 },
        SamplingFactor::R_4_4_4,
        out,
    )?;
    Some(layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_contains_source_pixels_and_a_current_overview_at_every_edge() {
        let (w, h) = (391, 217);
        let mut pixels = vec![0; w * h * 4];
        for (i, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p.copy_from_slice(&[(i % w) as u8, (i / w) as u8, 87, 255]);
        }
        let mut image = vec![91; w * h * 4];
        for bounds in [
            [0, 0, 2500, 2800],
            [4000, 2000, 6500, 4800],
            [7500, 7200, 10000, 10000],
            [0, 0, 20, 1100],
        ] {
            let rect = pack(
                &pixels,
                (w as u16, h as u16),
                DetailWindow(bounds),
                &mut image,
            )
            .unwrap();
            let [x, y, cw, ch, pw, ph] = rect.map(usize::from);
            let stride = cw.max(pw) * 4;
            assert!(
                x <= usize::from(bounds[0]) * w / 10000 && y <= usize::from(bounds[1]) * h / 10000
            );
            assert!(x + cw >= (usize::from(bounds[2]) * w).div_ceil(10000));
            assert!(y + ch >= (usize::from(bounds[3]) * h).div_ceil(10000));
            assert_eq!(image.len(), stride * (ch + ph));
            for (j, row) in image.chunks_exact(stride).enumerate() {
                let n = if j < ch {
                    let at = ((y + j) * w + x) * 4;
                    assert_eq!(&row[..cw * 4], &pixels[at..at + cw * 4]);
                    cw
                } else {
                    assert!(row[..pw * 4].as_chunks::<4>().0.iter().all(|p| p[2] == 87));
                    pw
                };
                assert!(row[n * 4..].iter().all(|p| *p == 0));
            }
        }
    }

    #[test]
    fn intermediate_retina_zoom_preserves_the_visible_area_under_the_decode_limit() {
        let src = vec![0; 3840 * 2160 * 4];
        let mut image = Vec::new();
        for bounds in [
            [1644, 1259, 8356, 8741],
            [0, 0, 6667, 7433],
            [3670, 2943, 10000, 10000],
        ] {
            let [x, y, cw, ch, _, _] = pack(&src, (3840, 2160), DetailWindow(bounds), &mut image)
                .unwrap()
                .map(usize::from);
            assert!(image.len() <= MAX_PIXELS * 4);
            let [x0, y0, x1, y1] = bounds.map(usize::from);
            assert!(x <= x0 * 3840 / 10000 && y <= y0 * 2160 / 10000);
            assert!(x + cw >= (x1 * 3840).div_ceil(10000) && y + ch >= (y1 * 2160).div_ceil(10000));
        }
    }

    #[test]
    fn first_retina_crop_at_130_percent_is_bounded_and_keeps_every_visible_pixel() {
        let src = vec![0; 3840 * 2160 * 4];
        let mut image = Vec::new();
        let bounds = DetailWindow([1153, 712, 8847, 9288]);
        let [x, y, w, h, _, _] = pack(&src, (3840, 2160), bounds, &mut image).unwrap();
        assert!(image.len() <= WIDE_MAX_PIXELS * 4);
        assert!(x <= 442 && y <= 153 && x + w >= 3398 && y + h >= 2007);
    }

    #[test]
    fn text_survives_motion_losslessly_and_noise_uses_full_chroma_jpeg() {
        let window = DetailWindow([3750, 3600, 6250, 6400]);
        let mut buf = Vec::new();
        let mut out = Vec::new();
        let mut src = vec![255; 960 * 540 * 4];
        for y in 180..350 {
            src[(y * 960 + 450) * 4..(y * 960 + 450) * 4 + 4].copy_from_slice(&[205, 86, 17, 255]);
        }
        let [x, y, w, _, _, _] =
            encode(&src, (960, 540), window, false, &mut buf, &mut out).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(&out))
            .read_info()
            .unwrap();
        let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut rgb).unwrap();
        let at = ((240 - usize::from(y)) * usize::from(w) + (450 - usize::from(x))) * 3;
        assert_eq!(&rgb[at..at + 3], &[17, 86, 205]);
        assert_eq!(&rgb[at + 3..at + 6], &[255, 255, 255]);
        for (i, v) in src.iter_mut().enumerate() {
            *v = i.wrapping_mul(7) as u8;
        }
        encode(&src, (960, 540), window, false, &mut buf, &mut out).unwrap();
        assert!(out.starts_with(&[255, 216]));
        assert!(encode(&src[4..], (960, 540), window, true, &mut buf, &mut out).is_none());
    }
}

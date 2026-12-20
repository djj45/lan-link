//! A small, independently decodable frame for scrolling text on Safari.
//! This deliberately quantizes colours during movement only. Never use a
//! palette frame as a source for local updates or as the final RGB refresh.
const SLOTS: usize = 1 << 15;
const MAX_COLOURS: usize = 6144;

// Avoid a second encoding attempt on busy photographs, video and gradients.
// Count runs of varying colour in both directions, ignoring undefined alpha.
pub(super) fn looks_like_text(pixels: &[[u8; 4]], width: usize) -> bool {
    let mut dense = 0;
    let mut different = 0;
    let mut count = 0;
    for start in (0..pixels.len().saturating_sub(width + 16)).step_by(97) {
        let mut dx = 0;
        let mut dy = 0;
        for i in start..start + 16 {
            dx += usize::from(pixels[i][..3] != pixels[i + 1][..3]);
            dy += usize::from(pixels[i][..3] != pixels[i + width][..3]);
        }
        dense += usize::from(dx >= 15 && dy >= 15);
        different += dx;
        count += 1;
    }
    dense * 100 < count && different < 3 * count
}

fn key(p: &[u8; 4]) -> usize {
    (usize::from(p[2] >> 3) << 10) | (usize::from(p[1] >> 3) << 5) | usize::from(p[0] >> 3)
}

#[derive(Clone, Copy, Default)]
struct Bin {
    count: u32,
    sum: [u32; 3],
}

struct Colour {
    slot: usize,
    rgb: [u8; 3],
    count: u32,
    error: u32,
}

fn palette(pixels: &[[u8; 4]], map: &mut [u8]) -> Option<Vec<u8>> {
    // Bin by the five high bits of each channel, retaining the full RGB
    // average. At most 4096² pixels contribute to any one channel sum.
    let mut bins = vec![Bin::default(); SLOTS];
    for run in pixels.chunk_by(|a, b| a == b) {
        let p = run[0];
        let n = run.len() as u32;
        let bin = &mut bins[key(&p)];
        bin.count += n;
        for (acc, c) in bin.sum.iter_mut().zip([p[2], p[1], p[0]]) {
            *acc += u32::from(c) * n;
        }
    }
    let mut colours = Vec::new();
    for (slot, bin) in bins.iter().enumerate() {
        if bin.count == 0 {
            continue;
        }
        if colours.len() >= MAX_COLOURS {
            return None;
        }
        colours.push(Colour {
            slot,
            count: bin.count,
            rgb: bin.sum.map(|v| ((v + bin.count / 2) / bin.count) as u8),
            error: u32::MAX,
        });
    }
    // A stable tie break keeps the palette independent of scroll direction.
    colours.sort_unstable_by_key(|c| (std::cmp::Reverse(c.count), c.slot));
    let mut entries = Vec::with_capacity(256 * 3);
    if colours.len() <= 256 {
        for (i, c) in colours.iter().enumerate() {
            map[c.slot] = i as u8;
            entries.extend_from_slice(&c.rgb);
        }
        return Some(entries);
    }

    // Reserve common background and ink colours first. Spend remaining
    // entries on the largest weighted errors, including small coloured icons.
    let mut next = colours[0].rgb;
    for i in 0..256 {
        if i < 20 && colours[i].count as usize >= pixels.len() / 2000 {
            next = colours[i].rgb;
        }
        let center = next;
        entries.extend_from_slice(&center);
        let mut score = 0;
        for c in &mut colours {
            let dist = |a: u8, b: u8| u32::from(a.abs_diff(b)).pow(2);
            let error =
                dist(c.rgb[0], center[0]) + dist(c.rgb[1], center[1]) + dist(c.rgb[2], center[2]);
            if error < c.error {
                map[c.slot] = i as u8;
                c.error = error;
            }
            let priority = c.error * (40 + c.count.min(256));
            if priority > score {
                next = c.rgb;
                score = priority;
            }
        }
        if score == 0 {
            break;
        }
    }

    // Reject a poor fit even if most of the picture is one flat colour.
    let mut sum = 0;
    for c in colours {
        if c.error > 36 * 36 {
            return None;
        }
        sum += u64::from(c.error) * u64::from(c.count);
    }
    (sum <= 9 * pixels.len() as u64).then_some(entries)
}

#[derive(Default)]
pub(super) struct MotionPng {
    indices: Vec<u8>,
    retry_in: u8,
}

impl MotionPng {
    pub(super) fn encode(
        &mut self,
        pixels: &[u8],
        size: (u16, u16),
        out: &mut Vec<u8>,
    ) -> Option<()> {
        let (w, h) = (usize::from(size.0), usize::from(size.1));
        if !(320..=4096).contains(&w) || !(240..=4096).contains(&h) || pixels.len() != w * h * 4 {
            return None;
        }
        if self.retry_in != 0 {
            self.retry_in -= 1;
            return None;
        }
        let pixels = pixels.as_chunks::<4>().0;
        if !looks_like_text(pixels, w) {
            return None;
        }
        // If an unusual scene defeats the cheap probe, avoid paying for
        // two codecs on every frame. The JPEG path is always available.
        self.retry_in = 12;
        let mut map = vec![0; SLOTS];
        let entries = palette(pixels, &mut map)?;
        self.indices.clear();
        self.indices.extend(pixels.iter().map(|p| map[key(p)]));

        out.clear();
        let mut encoder = png::Encoder::new(&mut *out, w as u32, h as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(entries);
        encoder.set_deflate_compression(png::DeflateCompression::Level(2));
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&self.indices).ok()?;
        writer.finish().ok()?;
        if out.len() > (w * h / 6).clamp(96 * 1024, 768 * 1024) {
            return None;
        }
        self.retry_in = 0;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DesktopStream, Encoding};
    use super::*;

    #[test]
    fn only_moving_region_capable_desktops_use_the_palette() {
        assert!(matches!(
            Encoding::motion(DesktopStream::Regions, false),
            Encoding::TextMotion
        ));
        assert!(matches!(
            Encoding::motion(DesktopStream::Regions, true),
            Encoding::Local
        ));
        assert!(matches!(
            Encoding::still(DesktopStream::Regions),
            Encoding::Reference
        ));
        assert!(!Encoding::TextMotion.lossless());
        for desktop in [
            DesktopStream::Shared,
            DesktopStream::Adaptive,
            DesktopStream::Text,
        ] {
            assert!(matches!(Encoding::motion(desktop, false), Encoding::Jpeg));
        }
    }

    fn decode(data: &[u8]) -> Vec<u8> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().color_type, png::ColorType::Indexed);
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        pixels
    }

    #[test]
    fn sparse_text_preserves_solid_colours_and_never_reuses_a_previous_row() {
        let mut codec = MotionPng::default();
        let mut out = vec![0u8; 10];
        for x in [31, 0, 319] {
            let mut pixels = [235, 247, 246, 0].repeat(320 * 240);
            for y in 0..240 {
                let at = (y * 320 + x) * 4;
                pixels[at..at + 4].copy_from_slice(&[128, 44, 2, y as u8]);
            }
            codec.encode(&pixels, (320, 240), &mut out).unwrap();
            let rgb = decode(&out);
            for (p, q) in pixels.as_chunks::<4>().0.iter().zip(rgb.as_chunks::<3>().0) {
                assert_eq!(*q, [p[2], p[1], p[0]]);
            }
        }
    }

    #[test]
    fn many_text_shades_are_bounded_and_stable_across_a_scroll() {
        let mut pixels = vec![255; 640 * 360 * 4];
        for y in 0..360 {
            let i = (y * 640 + y % 30) * 4;
            pixels[i..i + 4].copy_from_slice(&[(y / 32 * 8) as u8, (y % 32 * 8) as u8, 97, 255]);
        }
        let mut codec = MotionPng::default();
        let mut out = Vec::new();
        codec.encode(&pixels, (640, 360), &mut out).unwrap();
        let mut rgb = decode(&out);
        for (p, q) in pixels.as_chunks::<4>().0.iter().zip(rgb.as_chunks::<3>().0) {
            assert!(
                p[0].abs_diff(q[2]) <= 8 && p[1].abs_diff(q[1]) <= 8 && p[2].abs_diff(q[0]) <= 8
            );
        }
        pixels.rotate_left(640 * 4);
        codec.encode(&pixels, (640, 360), &mut out).unwrap();
        rgb.rotate_left(640 * 3);
        assert_eq!(decode(&out), rgb);
    }

    #[test]
    fn gradients_photographic_regions_and_bad_dimensions_fall_back() {
        let mut codec = MotionPng::default();
        let mut out = Vec::new();
        let mut src = vec![255; 640 * 360 * 4];
        assert!(codec.encode(&src[..40], (640, 360), &mut out).is_none());
        assert!(codec.encode(&[], (0, 0), &mut out).is_none());
        for (i, px) in src.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i % 640 / 3) as u8;
        }
        assert!(codec.encode(&src, (640, 360), &mut out).is_none());
        src.fill(255);
        for (i, px) in src
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .take(640 * 16)
            .enumerate()
        {
            px[0] = i.wrapping_mul(79) as u8;
        }
        assert!(codec.encode(&src, (640, 360), &mut out).is_none());
    }
}

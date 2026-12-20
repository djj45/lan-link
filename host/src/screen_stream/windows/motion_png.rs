//! A small, independently decodable frame for scrolling text on Safari.
//! This deliberately quantizes colours during movement only. Never use a
//! palette frame as a source for local updates or as the final RGB refresh.
const SLOTS: usize = 1 << 15;
// An icon may occupy thousands of bins but only a small part of the image.
const COMMON_BINS: usize = 6144;
// Five-bit bins can split nearly identical shades across an 8-level
// boundary. Do not spend extra entries on such noise in small surfaces.
const CLOSE_RGB_SQUARED: u32 = 5 * 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Skip {
    Invalid,
    Backoff { oversize: bool },
    Texture,
    Colours,
    CommonError,
    MeanError,
    Oversize,
    Encoder,
}

// Local aggregate counters for the authenticated loopback console. They count
// encoder decisions, not transmissions (a newer frame may win the race).
#[derive(Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MotionStats {
    indexed: u64,
    indexed_bytes: u64,
    texture: u64,
    colours: u64,
    common_error: u64,
    mean_error: u64,
    oversize: u64,
    backoff: u64,
    failed: u64,
}

impl MotionStats {
    pub(super) fn record(&mut self, result: Result<(), Skip>, bytes: usize) {
        match result {
            Ok(()) => {
                self.indexed += 1;
                self.indexed_bytes += bytes as u64;
            }
            Err(Skip::Texture) => self.texture += 1,
            Err(Skip::Colours) => self.colours += 1,
            Err(Skip::CommonError) => self.common_error += 1,
            Err(Skip::MeanError) => self.mean_error += 1,
            Err(Skip::Oversize) => self.oversize += 1,
            Err(Skip::Backoff { .. }) => self.backoff += 1,
            Err(Skip::Invalid | Skip::Encoder) => self.failed += 1,
        }
    }
}

// During motion, treat small variations in shadows and composited chrome
// as one surface. The palette itself always sees the original RGB values.
// A zero tolerance keeps the still encoder's exact-match filter selection.
pub(super) fn looks_like_text<const TOLERANCE: u8>(pixels: &[[u8; 4]], width: usize) -> bool {
    let different = |a: &[u8; 4], b: &[u8; 4]| {
        if TOLERANCE == 0 {
            a[..3] != b[..3]
        } else {
            a[0].abs_diff(b[0])
                .max(a[1].abs_diff(b[1]))
                .max(a[2].abs_diff(b[2]))
                > TOLERANCE
        }
    };
    let mut dense = 0;
    let mut changes = 0;
    let mut ramps = 0;
    let mut count = 0;
    let span = 16 * width;
    for start in (0..pixels.len().saturating_sub(width + 16)).step_by(97) {
        let mut dx = 0;
        let mut dy = 0;
        for i in start..start + 16 {
            dx += usize::from(different(&pixels[i], &pixels[i + 1]));
            dy += usize::from(different(&pixels[i], &pixels[i + width]));
        }
        // A large smooth gradient can have no individual edges, yet would
        // show bands when quantized. Check the span of quiet runs as well.
        let other = if start + span < pixels.len() {
            start + span
        } else {
            start.saturating_sub(span)
        };
        if TOLERANCE != 0
            && ((dx == 0 && different(&pixels[start], &pixels[start + 16]))
                || (dy == 0 && different(&pixels[start], &pixels[other])))
        {
            ramps += 1;
        }
        dense += usize::from(dx >= 15 && dy >= 15);
        changes += dx;
        count += 1;
    }
    dense * 100 < count && changes < 3 * count && ramps * 2 < count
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

fn palette(pixels: &[[u8; 4]], map: &mut [u8]) -> Result<Vec<u8>, Skip> {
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
        colours.push(Colour {
            slot,
            count: bin.count,
            rgb: bin.sum.map(|v| ((v + bin.count / 2) / bin.count) as u8),
            error: u32::MAX,
        });
    }
    // A stable tie break keeps the palette independent of scroll direction.
    colours.sort_unstable_by_key(|c| (std::cmp::Reverse(c.count), c.slot));
    // Keep the work bounded by the 15-bit histogram. Judge the tail by
    // coverage rather than vetoing a desktop for a few colourful icons.
    if colours.len() > COMMON_BINS
        && colours[COMMON_BINS..]
            .iter()
            .map(|c| c.count as usize)
            .sum::<usize>()
            > pixels.len() / 200
    {
        return Err(Skip::Colours);
    }
    let mut entries = Vec::with_capacity(256 * 3);
    if colours.len() <= 256 {
        for (i, c) in colours.iter().enumerate() {
            map[c.slot] = i as u8;
            entries.extend_from_slice(&c.rgb);
        }
        return Ok(entries);
    }

    // Reserve common background and ink colours first. Spend remaining
    // entries on the largest weighted errors, including small coloured icons.
    let mut next = colours[0].rgb;
    for i in 0..256 {
        if i < 20
            && colours[i].count as usize >= pixels.len() / 2000
            && (colours[i].error > CLOSE_RGB_SQUARED
                || colours[i].count as usize >= pixels.len() / 32)
        {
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
            // Account for repeated antialiasing shades on Retina-sized
            // surfaces before spending the remaining slots on icon outliers.
            let weight = if c.error > CLOSE_RGB_SQUARED {
                c.count.min(1024)
            } else {
                0
            };
            let priority = c.error * (40 + weight);
            if priority > score {
                next = c.rgb;
                score = priority;
            }
        }
        if score == 0 {
            break;
        }
    }

    validate_error(&colours, pixels.len())?;
    Ok(entries)
}

fn validate_error(colours: &[Colour], total: usize) -> Result<(), Skip> {
    // Protect common colours individually. All colours, including the rare
    // ones, still contribute to the same area-weighted error budget.
    let common = total.div_ceil(4096);
    let mut sum = 0;
    for c in colours {
        if c.count as usize >= common && c.error > 36 * 36 {
            return Err(Skip::CommonError);
        }
        sum += u64::from(c.error) * u64::from(c.count);
    }
    if sum > 9 * total as u64 {
        return Err(Skip::MeanError);
    }
    Ok(())
}

const RETRY_FRAMES: u8 = 12;

// Safari decodes a large indexed PNG more slowly than a JPEG. Only spend
// that time when the payload is small enough to save substantial work in
// the network and frame worker. Allow a little more per pixel in a window.
fn motion_byte_limit(pixels: usize) -> usize {
    let window = (pixels / 15).min(136 * 1024);
    (pixels / 20).max(window).clamp(8 * 1024, 384 * 1024)
}

// Limit the output while compressing. A busy wallpaper can exceed
// the frame budget well before the last row is encoded.
fn encode_indexed(
    dst: &mut &mut [u8],
    size: (u16, u16),
    entries: Vec<u8>,
    pixels: &[[u8; 4]],
    map: &[u8],
) -> Result<(), png::EncodingError> {
    use std::io::Write;
    let mut encoder = png::Encoder::new(dst, size.0.into(), size.1.into());
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_palette(entries);
    encoder.set_deflate_compression(png::DeflateCompression::Level(2));
    encoder.set_filter(png::Filter::NoFilter);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(16 * 1024)?;
    // Process one row at a time, without a second frame-sized buffer.
    let row = &mut [0u8; 4096][..usize::from(size.0)];
    for src in pixels.chunks_exact(row.len()) {
        for (index, pixel) in row.iter_mut().zip(src) {
            *index = map[key(pixel)];
        }
        stream.write_all(row)?;
    }
    stream.finish()?;
    writer.finish()
}

#[derive(Default)]
pub(super) struct MotionPng {
    retry_in: u8,
    retry_size: (u16, u16),
    oversize: bool,
}

impl MotionPng {
    pub(super) fn encode(
        &mut self,
        pixels: &[u8],
        size: (u16, u16),
        out: &mut Vec<u8>,
    ) -> Result<(), Skip> {
        let (w, h) = (usize::from(size.0), usize::from(size.1));
        if !(320..=4096).contains(&w) || !(240..=4096).contains(&h) || pixels.len() != w * h * 4 {
            return Err(Skip::Invalid);
        }
        if self.retry_in != 0 && self.retry_size == size {
            self.retry_in -= 1;
            return Err(Skip::Backoff {
                oversize: self.oversize,
            });
        }
        let pixels = pixels.as_chunks::<4>().0;
        if !looks_like_text::<3>(pixels, w) {
            return Err(Skip::Texture);
        }
        // If an unusual scene defeats the cheap probe, avoid paying for
        // two codecs on every frame. The JPEG path is always available.
        self.retry_size = size;
        self.retry_in = RETRY_FRAMES;
        self.oversize = false;
        let mut map = vec![0; SLOTS];
        let entries = palette(pixels, &mut map)?;

        let limit = motion_byte_limit(w * h);
        out.resize(limit, 0);
        let mut dst = out.as_mut_slice();
        let result = encode_indexed(&mut dst, size, entries, pixels, &map);
        let remaining = dst.len();
        if result.is_err() {
            out.clear();
            self.oversize = remaining == 0;
            return Err(if self.oversize {
                Skip::Oversize
            } else {
                Skip::Encoder
            });
        }
        out.truncate(limit - remaining);
        self.retry_in = 0;
        Ok(())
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
    fn faint_window_chrome_is_not_dense_texture_or_a_visible_ramp() {
        let mut bgra = vec![255; 640 * 360 * 4];
        for (i, p) in bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .take(640 * 60)
            .enumerate()
        {
            let tone = ((i + i / 640) % 4) as u8;
            *p = [235 + tone, 224 + tone, 230 - tone, i as u8];
        }
        let mut out = Vec::new();
        let mut codec = MotionPng::default();
        codec.encode(&bgra, (640, 360), &mut out).unwrap();
        let rgb = decode(&out);
        assert_eq!(rgb.len(), 640 * 360 * 3);
        for (p, q) in bgra.as_chunks::<4>().0.iter().zip(rgb.as_chunks::<3>().0) {
            for i in 0..3 {
                assert!(p[i].abs_diff(q[2 - i]) <= 3);
            }
        }
        assert!(!looks_like_text::<0>(bgra.as_chunks::<4>().0, 640));
        assert!(looks_like_text::<3>(bgra.as_chunks::<4>().0, 640));
        let mut busy = vec![[200, 200, 224, 0]; 640 * 360];
        for (i, p) in busy.iter_mut().enumerate() {
            p[1] += 4 * ((i + i / 640) % 2) as u8;
        }
        assert!(!looks_like_text::<3>(&busy, 640));
        for (i, p) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [160, 160, (i / 640 / 2) as u8, 255];
        }
        assert_eq!(
            codec.encode(&bgra, (640, 360), &mut out),
            Err(Skip::Texture)
        );
    }

    #[test]
    fn rare_outliers_count_toward_error_without_vetoing_an_entire_page() {
        let bin = |count, error| Colour {
            slot: 0,
            rgb: [0; 3],
            count,
            error,
        };
        let check = |n, error| validate_error(&[bin(n, error), bin(409_600 - n, 0)], 409_600);
        assert_eq!(check(99, 37 * 37), Ok(()));
        assert_eq!(check(100, 37 * 37), Err(Skip::CommonError));
        assert_eq!(check(100, 36 * 36), Ok(()));
        assert_eq!(check(99, 200 * 200), Err(Skip::MeanError));
        assert_eq!(check(409_600, 10), Err(Skip::MeanError));
    }

    fn swatch(i: usize) -> [u8; 4] {
        [
            ((i & 31) * 8) as u8,
            (((i >> 5) & 31) * 8) as u8,
            (((i >> 10) & 31) * 8) as u8,
            255,
        ]
    }

    #[test]
    fn repeated_edge_shades_get_slots_before_isolated_icon_colours() {
        // Each shade occurs in fewer than 1/1000 of the frame's pixels.
        // Saturating the priority at 256 copies made these shades lose
        // too many slots to the 5000 single-pixel colours (mean error > 11).
        let mut cells = vec![[255; 4]; 1920 * 1080];
        let (ink, background) = cells.split_at_mut(192 * 1250);
        for (i, shade) in ink.as_chunks_mut::<1250>().0.iter_mut().enumerate() {
            let v = (i % 32 * 8) as u8;
            let delta = (i / 32 * 8) as u8;
            shade.fill([v, v.saturating_add(delta), v.saturating_sub(delta), 255]);
        }
        for (i, p) in background.iter_mut().take(5000).enumerate() {
            *p = swatch((i * 7919) % SLOTS);
        }
        let mut map = vec![0; SLOTS];
        let colours = palette(&cells, &mut map).unwrap();
        assert!(colours.len() <= 256 * 3);
        for shade in cells.iter().take(192 * 1250).step_by(1250) {
            let start = usize::from(map[key(shade)]) * 3;
            for ch in 0..3 {
                assert!(shade[ch].abs_diff(colours[start + 2 - ch]) <= 10);
            }
        }
    }

    #[test]
    fn colour_coverage_and_backoff_distinguish_toolbar_icons_from_a_busy_image() {
        let mut pixels = vec![255; 1920 * 1080 * 4];
        let mut out = Vec::new();
        let mut codec = MotionPng::default();
        // Distribute a small set of multicoloured icons across an otherwise
        // flat desktop. A pure bin count formerly rejected this image.
        for (i, p) in pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .take(7_000)
            .enumerate()
        {
            *p = swatch((i * 7919) % SLOTS);
        }
        codec.encode(&pixels, (1920, 1080), &mut out).unwrap();
        assert_eq!(out[25], png::ColorType::Indexed as u8);
        // The same colours covering the desktop must still fall back early.
        for (i, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = swatch(i / 200);
        }
        assert_eq!(
            codec.encode(&pixels, (1920, 1080), &mut out),
            Err(Skip::Colours)
        );
        assert_eq!(
            codec.encode(&pixels, (1920, 1080), &mut out),
            Err(Skip::Backoff { oversize: false })
        );
        let clean = vec![255; 640 * 360 * 4];
        codec.encode(&clean, (640, 360), &mut out).unwrap();
        pixels.fill(255);
        codec.encode(&pixels, (1920, 1080), &mut out).unwrap();
    }

    #[test]
    fn motion_budget_reflects_the_cost_of_decoding_large_palettes() {
        let window = motion_byte_limit(1929 * 1085);
        let fullscreen = motion_byte_limit(2880 * 1620);
        // Leave room for scrolling documents while rejecting the much
        // larger Windows wallpaper frames (300 KB and 555 KB or more).
        assert!((135_300..=140_000).contains(&window));
        assert!((220_000..=240_000).contains(&fullscreen));
        assert!(motion_byte_limit(4096 * 4096) <= 384 * 1024);
    }

    #[test]
    fn oversized_textures_fall_back_then_recheck_at_the_same_size() {
        let size = (640, 360);
        // Quiet two-colour noise straddles a histogram boundary. It passes
        // the texture and palette checks but compresses poorly.
        let mut src = vec![255; 640 * 360 * 4];
        let mut seed = 7u32;
        for pixel in src.as_chunks_mut::<4>().0 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            pixel[0] = 127 + (seed & 1) as u8;
        }
        let mut codec = MotionPng::default();
        let mut out = Vec::new();
        assert_eq!(codec.encode(&src, size, &mut out), Err(Skip::Oversize));
        assert!(out.is_empty());
        src.fill(255);
        for _ in 0..RETRY_FRAMES {
            assert_eq!(
                codec.encode(&src, size, &mut out),
                Err(Skip::Backoff { oversize: true })
            );
        }
        assert_eq!(codec.encode(&src, size, &mut out), Ok(()));
        assert_eq!(decode(&out), vec![255; 640 * 360 * 3]);
    }

    #[test]
    fn local_stats_count_each_decision_once_and_exclude_fallback_bytes() {
        let mut stats = MotionStats::default();
        stats.record(Ok(()), 1777);
        stats.record(Err(Skip::Texture), 999);
        stats.record(Err(Skip::MeanError), 777);
        stats.record(Err(Skip::Backoff { oversize: true }), 555);
        stats.record(Err(Skip::Oversize), 3_000_000);
        assert_eq!((stats.indexed, stats.indexed_bytes), (1, 1777));
        assert_eq!(
            (
                stats.texture,
                stats.mean_error,
                stats.backoff,
                stats.oversize
            ),
            (1, 1, 1, 1)
        );
    }

    #[test]
    fn gradients_photographic_regions_and_bad_dimensions_fall_back() {
        let mut codec = MotionPng::default();
        let mut out = Vec::new();
        let mut src = vec![255; 640 * 360 * 4];
        assert!(codec.encode(&src[..40], (640, 360), &mut out).is_err());
        assert!(codec.encode(&[], (0, 0), &mut out).is_err());
        for (i, px) in src.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i % 640 / 3) as u8;
        }
        assert!(codec.encode(&src, (640, 360), &mut out).is_err());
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
        assert!(codec.encode(&src, (640, 360), &mut out).is_err());
    }
}

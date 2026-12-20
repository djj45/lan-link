//! JPEG fallback for captured BGRA images, including Safari's motion stream.
use super::{Encoding, SamplingFactor};
use jpeg_encoder::{ColorType, Encoder, QuantizationTableType};

pub(super) fn encode(
    pixels: &[u8],
    (w, h): (u16, u16),
    (quality, sampling): (u8, SamplingFactor),
    encoding: Encoding,
    jpeg: &mut Vec<u8>,
) -> Option<()> {
    if !(1..=4096).contains(&w)
        || !(1..=4096).contains(&h)
        || pixels.len() != usize::from(w) * usize::from(h) * 4
    {
        return None;
    }
    jpeg.clear();
    let mut encoder = Encoder::new(&mut *jpeg, quality);
    encoder.set_sampling_factor(sampling);
    if encoding == Encoding::TextMotion && w >= 2560 && sampling == SamplingFactor::F_2_1 {
        // Large 4:2:2 motion only. A flat AC step suppresses faint texture
        // without discarding the high frequencies of small strokes as heavily
        // as lowering the standard quality alone. Keep DC fine for flat fills.
        // Custom values are absolute. Quality scales only the chroma table.
        let mut luma = [22; 64];
        luma[0] = 6;
        encoder.set_quality(quality.min(80));
        encoder.set_quantization_tables(
            QuantizationTableType::Custom(Box::new(luma)),
            QuantizationTableType::Default,
        );
    }
    encoder.encode(pixels, w, h, ColorType::Bgra).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen_stream::windows::{windows_jpeg_params, FrameMotion, ScreenQualityPreset};

    fn encode_pattern(width: u16, encoding: Encoding, motion: FrameMotion) -> Vec<u8> {
        let size = (width, 64);
        let params = windows_jpeg_params(ScreenQualityPreset::Native, size, motion);
        let mut pixels = vec![0u8; usize::from(width) * 64 * 4];
        let mut seed = 123u32;
        for (i, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let x = i % usize::from(width);
            let y = i / usize::from(width);
            let c = if x >= 1536 {
                40 + (seed % 13) as u8
            } else if x % 12 == 3 && y % 16 < 12 {
                30
            } else {
                250
            };
            *p = [c, c, c, 255];
        }
        let mut bytes = Vec::new();
        encode(&pixels, size, params, encoding, &mut bytes).unwrap();
        bytes
    }

    #[test]
    fn only_large_region_motion_uses_compact_jpeg_tables() {
        use Encoding::*;
        use FrameMotion::*;
        for width in [1929, 2559] {
            assert_eq!(
                encode_pattern(width, TextMotion, Major),
                encode_pattern(width, Jpeg, Major)
            );
        }
        for mode in [Jpeg, TextMotion, Reference, Local, Still] {
            assert_eq!(
                encode_pattern(2880, mode, Minor),
                encode_pattern(2880, Jpeg, Settled)
            );
        }
        for width in [2560, 2880, 3840] {
            let standard = encode_pattern(width, Jpeg, Major);
            let motion = encode_pattern(width, TextMotion, Major);
            assert!(motion.len() < standard.len());
            let sof = motion.windows(2).position(|p| p == [0xff, 0xc0]).unwrap();
            assert_eq!(motion[sof + 11], 0x21); // 4:2:2
            let table = motion.windows(2).position(|p| p == [0xff, 0xdb]).unwrap();
            assert_eq!(motion[table + 5], 6);
            assert_eq!(&motion[table + 6..table + 69], &[22; 63]);
        }
    }
}

//! Lossless updates for localized changes on an already sharp desktop.
//! Always compare actual scaled pixels. DXGI's dirty bounds alone can miss
//! changes outside the rectangle after filtering or a dropped capture.
use super::encode_still_png;

pub(super) fn encode(
    previous: &[u8],
    current: &[u8],
    size: (u16, u16),
    png: &mut Vec<u8>,
) -> Option<[u16; 4]> {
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
    let width = right - left;
    let height = bottom - top;
    let mut crop = Vec::with_capacity(width * height * 4);
    for y in top..bottom {
        crop.extend_from_slice(&current[y * stride + left * 4..y * stride + right * 4]);
    }
    encode_still_png(&crop, (width as u16, height as u16), png)?;
    Some([left as u16, top as u16, width as u16, height as u16])
}

#[cfg(test)]
mod tests {
    use super::*;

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

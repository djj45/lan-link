//! Pure translation of Remote events to Win32 virtual keys and desktop coordinates.
//! https://learn.microsoft.com/windows/win32/inputdev/virtual-key-codes
use crate::screen_stream::LogicalDisplayRect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyStroke {
    pub virtual_key: u16,
    pub scan: u16,
    pub extended: bool,
    pub released: bool,
}

pub fn unicode(text: &str) -> impl Iterator<Item = KeyStroke> + '_ {
    text.encode_utf16().flat_map(|scan| {
        [false, true].map(|released| KeyStroke {
            virtual_key: 0,
            scan,
            extended: false,
            released,
        })
    })
}

fn keycode(key: &str) -> Option<u16> {
    let key = key.to_ascii_lowercase();
    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(u16::from(key.as_bytes()[0].to_ascii_uppercase()));
    }
    if let Some(number) = key.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
        return (1..=24).contains(&number).then(|| 0x70 + number - 1);
    }
    Some(match key.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "return" | "enter" => 0x0d,
        "escape" | "esc" => 0x1b,
        "space" | " " => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "arrowleft" | "left" => 0x25,
        "arrowup" | "up" => 0x26,
        "arrowright" | "right" => 0x27,
        "arrowdown" | "down" => 0x28,
        "printscreen" => 0x2c,
        "insert" => 0x2d,
        "delete" | "forwarddelete" | "del" => 0x2e,
        "win" | "meta" => 0x5b,
        ";" | "semicolon" => 0xba,
        "=" | "equal" => 0xbb,
        "," | "comma" => 0xbc,
        "-" | "minus" => 0xbd,
        "." | "period" => 0xbe,
        "/" | "slash" => 0xbf,
        "`" | "backquote" => 0xc0,
        "[" | "bracketleft" => 0xdb,
        "\\" | "backslash" => 0xdc,
        "]" | "bracketright" => 0xdd,
        "'" | "quote" => 0xde,
        _ => return None,
    })
}

pub fn shortcut(modifiers: &[String], key: &str) -> Option<Vec<KeyStroke>> {
    let mut codes = Vec::with_capacity(5);
    for modifier in modifiers {
        let code = match modifier.to_ascii_lowercase().as_str() {
            "shift" => 0x10,
            "ctrl" | "control" | "cmd" | "command" => 0x11,
            "alt" | "opt" | "option" => 0x12,
            "meta" | "win" | "super" => 0x5b,
            _ => return None,
        };
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    let key = keycode(key)?;
    if codes.contains(&key) {
        return None;
    }
    codes.push(key);
    Some(key_sequence(&codes))
}

pub(crate) fn key_sequence(codes: &[u16]) -> Vec<KeyStroke> {
    let stroke = |&virtual_key: &u16, released| KeyStroke {
        virtual_key,
        scan: 0,
        extended: matches!(virtual_key, 0x21..=0x28 | 0x2c..=0x2e | 0x5b | 0xad..=0xb3),
        released,
    };
    codes
        .iter()
        .map(|k| stroke(k, false))
        .chain(codes.iter().rev().map(|k| stroke(k, true)))
        .collect()
}

/// Convert a point in a selected monitor to the center of a physical pixel
/// in the MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK coordinate space.
pub fn absolute_point(
    desktop: LogicalDisplayRect,
    monitor: LogicalDisplayRect,
    x: f64,
    y: f64,
) -> Option<(i32, i32)> {
    fn axis(origin: f64, size: f64, start: f64, length: f64, value: f64) -> Option<i32> {
        if ![origin, size, start, length, value]
            .into_iter()
            .all(f64::is_finite)
            || size < 1.
            || length < 1.
            || start < origin
            || start + length > origin + size
        {
            return None;
        }
        let pixel = start - origin + (value.clamp(0., 1.) * (length - 1.)).round();
        Some(((pixel + 0.5) * 65536. / size).floor().clamp(0., 65535.) as i32)
    }
    Some((
        axis(desktop.x, desktop.width, monitor.x, monitor.width, x)?,
        axis(desktop.y, desktop.height, monitor.y, monitor.height, y)?,
    ))
}

#[derive(Default)]
pub struct Wheel {
    x: i32,
    y: i32,
}

impl Wheel {
    /// A browser's three 16-pixel lines correspond to one 120-unit Win32
    /// detent. Accumulate small trackpad deltas for apps that ignore fractions.
    pub fn scroll(&mut self, dx: i32, dy: i32) -> (i32, i32) {
        fn advance(total: &mut i32, delta: i32) -> i32 {
            *total = total.saturating_add(delta);
            let steps = *total / 48;
            *total %= 48;
            steps.saturating_mul(120)
        }
        (
            advance(&mut self.x, dx.saturating_neg()),
            advance(&mut self.y, dy),
        )
    }
}

/// Scales relative touchpad deltas from logical points (~1600pt reference width)
/// to Windows physical pixels so 2.5K/4K displays feel consistent with 1080p/Mac,
/// while preserving sub-pixel precision via remainder accumulation.
#[derive(Default)]
pub struct RelativePointer {
    rem_x: f64,
    rem_y: f64,
    last_cursor: Option<(i32, i32)>,
}

impl RelativePointer {
    fn scale_factor(display_width: f64) -> f64 {
        if display_width.is_finite() {
            (display_width / 1600.0).clamp(1.0, 3.5)
        } else {
            1.0
        }
    }

    pub fn scale(&mut self, dx: i32, dy: i32, display_width: f64) -> (i32, i32) {
        let factor = Self::scale_factor(display_width);
        let sx = f64::from(dx) * factor + self.rem_x;
        let sy = f64::from(dy) * factor + self.rem_y;
        let out_x = sx.round() as i32;
        let out_y = sy.round() as i32;
        self.rem_x = sx - f64::from(out_x);
        self.rem_y = sy - f64::from(out_y);
        (out_x, out_y)
    }

    /// Integrates relative touchpad deltas directly onto the physical virtual-desktop
    /// cursor coordinate and maps to `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`
    /// (`[0..65535]`), bypassing `win32k` fixed-125Hz "Enhance Pointer Precision"
    /// threshold jumps while keeping sub-pixel precision and physical-mouse handoff.
    pub fn move_on_desktop(
        &mut self,
        current_cursor: (i32, i32),
        desktop: LogicalDisplayRect,
        dx: i32,
        dy: i32,
        display_width: f64,
    ) -> Option<(i32, i32)> {
        if ![desktop.x, desktop.y, desktop.width, desktop.height]
            .into_iter()
            .all(f64::is_finite)
            || desktop.width < 1.0
            || desktop.height < 1.0
        {
            return None;
        }
        if self.last_cursor != Some(current_cursor) {
            self.last_cursor = Some(current_cursor);
            self.rem_x = 0.0;
            self.rem_y = 0.0;
        }

        let (step_x, step_y) = self.scale(dx, dy, display_width);
        if step_x == 0 && step_y == 0 {
            return None;
        }

        let min_x = desktop.x.round() as i32;
        let min_y = desktop.y.round() as i32;
        let max_x = (desktop.x + desktop.width).round() as i32 - 1;
        let max_y = (desktop.y + desktop.height).round() as i32 - 1;
        if max_x < min_x || max_y < min_y {
            return None;
        }

        let target_x = current_cursor.0.saturating_add(step_x).clamp(min_x, max_x);
        let target_y = current_cursor.1.saturating_add(step_y).clamp(min_y, max_y);
        if (target_x, target_y) == current_cursor {
            return None;
        }
        self.last_cursor = Some((target_x, target_y));

        let abs_x = (((f64::from(target_x) - desktop.x + 0.5) * 65536.0) / desktop.width)
            .floor()
            .clamp(0.0, 65535.0) as i32;
        let abs_y = (((f64::from(target_y) - desktop.y + 0.5) * 65536.0) / desktop.height)
            .floor()
            .clamp(0.0, 65535.0) as i32;
        Some((abs_x, abs_y))
    }
}

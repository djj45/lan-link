#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_clipboard;
pub mod windows_events;

use std::sync::{Arc, Mutex};

use serde::Serialize;

#[cfg(not(windows))]
use crate::capabilities::{DragPhase, InputSink, MouseButton, SystemAction};
use crate::screen_stream::{check_screen_capture_permission, LogicalDisplayRect};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionStatus {
    pub platform: &'static str,
    pub accessibility_granted: bool,
    pub screen_capture_granted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_guidance: Option<String>,
}

/// Maps cross-platform key names to macOS virtual key codes (`CGKeyCode`).
pub fn map_macos_keycode(key: &str) -> Option<u16> {
    match key.to_ascii_lowercase().as_str() {
        "a" => Some(0x00),
        "s" => Some(0x01),
        "d" => Some(0x02),
        "f" => Some(0x03),
        "h" => Some(0x04),
        "g" => Some(0x05),
        "z" => Some(0x06),
        "x" => Some(0x07),
        "c" => Some(0x08),
        "v" => Some(0x09),
        "b" => Some(0x0B),
        "q" => Some(0x0C),
        "w" => Some(0x0D),
        "e" => Some(0x0E),
        "r" => Some(0x0F),
        "y" => Some(0x10),
        "t" => Some(0x11),
        "1" => Some(0x12),
        "2" => Some(0x13),
        "3" => Some(0x14),
        "4" => Some(0x15),
        "6" => Some(0x16),
        "5" => Some(0x17),
        "=" | "equal" => Some(0x18),
        "9" => Some(0x19),
        "7" => Some(0x1A),
        "-" | "minus" => Some(0x1B),
        "8" => Some(0x1C),
        "0" => Some(0x1D),
        "]" | "bracketright" => Some(0x1E),
        "o" => Some(0x1F),
        "u" => Some(0x20),
        "[" | "bracketleft" => Some(0x21),
        "i" => Some(0x22),
        "p" => Some(0x23),
        "return" | "enter" => Some(0x24),
        "l" => Some(0x25),
        "j" => Some(0x26),
        "'" | "quote" => Some(0x27),
        "k" => Some(0x28),
        ";" | "semicolon" => Some(0x29),
        "\\" | "backslash" => Some(0x2A),
        "," | "comma" => Some(0x2B),
        "/" | "slash" => Some(0x2C),
        "n" => Some(0x2D),
        "m" => Some(0x2E),
        "." | "period" => Some(0x2F),
        "tab" => Some(0x30),
        "space" | " " => Some(0x31),
        "`" | "backquote" => Some(0x32),
        "backspace" | "delete" => Some(0x33),
        "escape" | "esc" => Some(0x35),
        "f1" => Some(0x7A),
        "f2" => Some(0x78),
        "f3" => Some(0x63),
        "f4" => Some(0x76),
        "f5" => Some(0x60),
        "f6" => Some(0x61),
        "f7" => Some(0x62),
        "f8" => Some(0x64),
        "f9" => Some(0x65),
        "f10" => Some(0x6D),
        "f11" => Some(0x67),
        "f12" => Some(0x6F),
        "home" => Some(0x73),
        "pageup" => Some(0x74),
        "forwarddelete" => Some(0x75),
        "end" => Some(0x77),
        "pagedown" => Some(0x79),
        "arrowleft" | "left" => Some(0x7B),
        "arrowright" | "right" => Some(0x7C),
        "arrowdown" | "down" => Some(0x7D),
        "arrowup" | "up" => Some(0x7E),
        _ => None,
    }
}

pub fn check_input_permissions() -> PermissionStatus {
    #[cfg(target_os = "macos")]
    {
        let granted = macos::is_accessibility_trusted();
        let screen_granted = check_screen_capture_permission();
        let guidance = if granted {
            None
        } else {
            Some(
                "请在 macOS「系统设置 → 隐私与安全 → 设备控制和数据访问（旧版称辅助功能）」中开启当前终端或 Antigravity 的开关。"
                    .to_string(),
            )
        };
        let screen_guidance = if screen_granted {
            None
        } else {
            Some(
                "如需查看电脑实时画面，请在 macOS「系统设置 → 隐私与安全 → 录屏与系统录音」中开启当前终端或 Antigravity 的开关。"
                    .to_string(),
            )
        };
        PermissionStatus {
            platform: "macos",
            accessibility_granted: granted,
            screen_capture_granted: screen_granted,
            guidance,
            screen_guidance,
        }
    }
    #[cfg(windows)]
    {
        let ready = crate::windows_desktop::interactive();
        let screen = check_screen_capture_permission();
        PermissionStatus {
            platform: "windows",
            accessibility_granted: ready,
            screen_capture_granted: screen,
            guidance: (!ready).then(|| "请解锁 Windows，在当前用户桌面运行 LAN Control。".into()),
            screen_guidance: (!screen)
                .then(|| "请解锁 Windows 并检查显示器连接，然后重试。".into()),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        PermissionStatus {
            platform: std::env::consts::OS,
            accessibility_granted: true,
            screen_capture_granted: false,
            guidance: None,
            screen_guidance: None,
        }
    }
}

#[derive(Default)]
pub struct OsInputSink {
    #[cfg(not(windows))]
    left_button_held: bool,
    #[cfg(windows)]
    failure: Option<crate::capabilities::CapabilityError>,
    #[cfg(windows)]
    wheel: windows_events::Wheel,
    #[cfg(windows)]
    pointer: windows_events::RelativePointer,
    active_display_rect: Option<Arc<Mutex<Option<LogicalDisplayRect>>>>,
}

impl OsInputSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_display_rect(rect: Arc<Mutex<Option<LogicalDisplayRect>>>) -> Self {
        Self {
            active_display_rect: Some(rect),
            ..Self::default()
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::process::Command;
    use std::ptr;

    use super::map_macos_keycode;
    use crate::capabilities::{DragPhase, MouseButton, SystemAction};
    use crate::screen_stream::LogicalDisplayRect;

    type CGEventRef = *mut c_void;
    type CGEventSourceRef = *mut c_void;
    type CGDirectDisplayID = u32;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct CGSize {
        pub width: f64,
        pub height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct CGRect {
        pub origin: CGPoint,
        pub size: CGSize,
    }

    const K_CG_HID_EVENT_TAP: u32 = 0;

    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
    const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;

    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
    const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;

    const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
    const K_CG_MOUSE_EVENT_DELTA_X: u32 = 4;
    const K_CG_MOUSE_EVENT_DELTA_Y: u32 = 5;
    const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;

    const K_CG_EVENT_FLAG_SHIFT: u64 = 0x0002_0000;
    const K_CG_EVENT_FLAG_CONTROL: u64 = 0x0004_0000;
    const K_CG_EVENT_FLAG_ALTERNATE: u64 = 0x0008_0000;
    const K_CG_EVENT_FLAG_COMMAND: u64 = 0x0010_0000;

    const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
    const K_VK_COMMAND: u16 = 0x37;
    const K_VK_SHIFT: u16 = 0x38;
    const K_VK_OPTION: u16 = 0x3A;
    const K_VK_CONTROL: u16 = 0x3B;

    extern "C" {
        fn lan_macos_pasteboard_change_count() -> u64;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
        fn CGMainDisplayID() -> CGDirectDisplayID;
        fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
        fn CGGetDisplaysWithPoint(
            point: CGPoint,
            max_displays: u32,
            displays: *mut CGDirectDisplayID,
            matching_display_count: *mut u32,
        ) -> i32;
        fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
        fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
        fn CGEventCreateMouseEvent(
            source: CGEventSourceRef,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> CGEventRef;
        fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
        fn CGEventCreateScrollWheelEvent2(
            source: CGEventSourceRef,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> CGEventRef;
        fn CGEventCreateKeyboardEvent(
            source: CGEventSourceRef,
            virtual_key: u16,
            key_down: bool,
        ) -> CGEventRef;
        fn CGEventKeyboardSetUnicodeString(
            event: CGEventRef,
            string_length: usize,
            unicode_string: *const u16,
        );
        fn CGEventSetFlags(event: CGEventRef, flags: u64);
        fn CGEventPost(tap: u32, event: CGEventRef);
    }

    pub fn is_accessibility_trusted() -> bool {
        unsafe { AXIsProcessTrusted() != 0 }
    }

    fn current_cursor_location() -> CGPoint {
        unsafe {
            let ev = CGEventCreate(ptr::null_mut());
            if ev.is_null() {
                return CGPoint { x: 200.0, y: 200.0 };
            }
            let loc = CGEventGetLocation(ev);
            CFRelease(ev);
            loc
        }
    }

    fn clamp_to_active_displays(current: CGPoint, candidate: CGPoint) -> CGPoint {
        unsafe {
            let mut display_id: CGDirectDisplayID = 0;
            let mut count: u32 = 0;
            if CGGetDisplaysWithPoint(candidate, 1, &mut display_id, &mut count) == 0 && count > 0 {
                return candidate;
            }
            // Clamp inside the display currently holding the cursor (or main display fallback)
            let active_display = if CGGetDisplaysWithPoint(current, 1, &mut display_id, &mut count)
                == 0
                && count > 0
            {
                display_id
            } else {
                CGMainDisplayID()
            };
            let bounds = CGDisplayBounds(active_display);
            let max_x = (bounds.origin.x + bounds.size.width - 1.0).max(bounds.origin.x);
            let max_y = (bounds.origin.y + bounds.size.height - 1.0).max(bounds.origin.y);
            CGPoint {
                x: candidate.x.clamp(bounds.origin.x, max_x),
                y: candidate.y.clamp(bounds.origin.y, max_y),
            }
        }
    }

    pub fn move_pointer(dx: i32, dy: i32, left_held: bool) {
        let cur = current_cursor_location();
        let target = clamp_to_active_displays(
            cur,
            CGPoint {
                x: cur.x + f64::from(dx),
                y: cur.y + f64::from(dy),
            },
        );
        let event_type = if left_held {
            K_CG_EVENT_LEFT_MOUSE_DRAGGED
        } else {
            K_CG_EVENT_MOUSE_MOVED
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(
                ptr::null_mut(),
                event_type,
                target,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if !ev.is_null() {
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_DELTA_X, i64::from(dx));
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_DELTA_Y, i64::from(dy));
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    pub fn scroll_pixel(dx: i32, dy: i32) {
        unsafe {
            let ev = CGEventCreateScrollWheelEvent2(
                ptr::null_mut(),
                K_CG_SCROLL_EVENT_UNIT_PIXEL,
                2,
                dy,
                dx,
                0,
            );
            if !ev.is_null() {
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    pub fn set_button(button: MouseButton, pressed: bool) {
        let loc = current_cursor_location();
        post_button_at(loc, button, pressed, 1);
    }

    fn resolve_norm_point(
        norm_x: f64,
        norm_y: f64,
        override_rect: Option<LogicalDisplayRect>,
    ) -> CGPoint {
        let rect = override_rect.unwrap_or_else(|| unsafe {
            let bounds = CGDisplayBounds(CGMainDisplayID());
            LogicalDisplayRect {
                x: bounds.origin.x,
                y: bounds.origin.y,
                width: bounds.size.width,
                height: bounds.size.height,
            }
        });
        let w = (rect.width - 1.0).max(1.0);
        let h = (rect.height - 1.0).max(1.0);
        CGPoint {
            x: rect.x + norm_x.clamp(0.0, 1.0) * w,
            y: rect.y + norm_y.clamp(0.0, 1.0) * h,
        }
    }

    fn post_button_at(loc: CGPoint, button: MouseButton, pressed: bool, click_state: i64) {
        let (event_type, cg_btn) = match (button, pressed) {
            (MouseButton::Left, true) => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_LEFT),
            (MouseButton::Left, false) => (K_CG_EVENT_LEFT_MOUSE_UP, K_CG_MOUSE_BUTTON_LEFT),
            (MouseButton::Right, true) => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_RIGHT),
            (MouseButton::Right, false) => (K_CG_EVENT_RIGHT_MOUSE_UP, K_CG_MOUSE_BUTTON_RIGHT),
            (MouseButton::Middle, true) => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_MOUSE_BUTTON_CENTER),
            (MouseButton::Middle, false) => (K_CG_EVENT_OTHER_MOUSE_UP, K_CG_MOUSE_BUTTON_CENTER),
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(ptr::null_mut(), event_type, loc, cg_btn);
            if !ev.is_null() {
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, click_state);
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    pub fn move_norm(norm_x: f64, norm_y: f64, left_held: bool, rect: Option<LogicalDisplayRect>) {
        let target = resolve_norm_point(norm_x, norm_y, rect);
        let event_type = if left_held {
            K_CG_EVENT_LEFT_MOUSE_DRAGGED
        } else {
            K_CG_EVENT_MOUSE_MOVED
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(
                ptr::null_mut(),
                event_type,
                target,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if !ev.is_null() {
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    pub fn click_norm(
        norm_x: f64,
        norm_y: f64,
        button: MouseButton,
        click_count: u8,
        rect: Option<LogicalDisplayRect>,
    ) {
        let target = resolve_norm_point(norm_x, norm_y, rect);
        move_norm(norm_x, norm_y, false, rect);
        for step in 1..=click_count.max(1) {
            post_button_at(target, button, true, i64::from(step));
            post_button_at(target, button, false, i64::from(step));
        }
    }

    pub fn drag_norm(phase: DragPhase, norm_x: f64, norm_y: f64, rect: Option<LogicalDisplayRect>) {
        let target = resolve_norm_point(norm_x, norm_y, rect);
        match phase {
            DragPhase::Start => {
                move_norm(norm_x, norm_y, false, rect);
                post_button_at(target, MouseButton::Left, true, 1);
            }
            DragPhase::Move => {
                move_norm(norm_x, norm_y, true, rect);
            }
            DragPhase::End => {
                post_button_at(target, MouseButton::Left, false, 1);
            }
        }
    }

    pub fn insert_unicode(text: &str) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return;
        }
        unsafe {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
            // Chunk in 20-UTF16-unit slices so CGEventKeyboardSetUnicodeString never truncates long pastes
            for chunk in utf16.chunks(20) {
                let down = CGEventCreateKeyboardEvent(src, 0, true);
                let up = CGEventCreateKeyboardEvent(src, 0, false);
                if !down.is_null() {
                    CGEventSetFlags(down, 0);
                    CGEventKeyboardSetUnicodeString(down, chunk.len(), chunk.as_ptr());
                    CGEventPost(K_CG_HID_EVENT_TAP, down);
                    CFRelease(down);
                }
                if !up.is_null() {
                    CGEventSetFlags(up, 0);
                    CGEventKeyboardSetUnicodeString(up, chunk.len(), chunk.as_ptr());
                    CGEventPost(K_CG_HID_EVENT_TAP, up);
                    CFRelease(up);
                }
            }
            if !src.is_null() {
                CFRelease(src);
            }
        }
    }

    pub fn press_combo(modifiers: &[String], key: &str) {
        let mut flags: u64 = 0;
        let mut mod_keys: Vec<(u64, u16)> = Vec::with_capacity(4);
        for m in modifiers {
            let spec = match m.to_ascii_lowercase().as_str() {
                "meta" | "cmd" | "command" | "super" => {
                    Some((K_CG_EVENT_FLAG_COMMAND, K_VK_COMMAND))
                }
                "ctrl" | "control" => Some((K_CG_EVENT_FLAG_CONTROL, K_VK_CONTROL)),
                "alt" | "opt" | "option" => Some((K_CG_EVENT_FLAG_ALTERNATE, K_VK_OPTION)),
                "shift" => Some((K_CG_EVENT_FLAG_SHIFT, K_VK_SHIFT)),
                _ => None,
            };
            if let Some((flag, kc)) = spec {
                if (flags & flag) == 0 {
                    flags |= flag;
                    mod_keys.push((flag, kc));
                }
            }
        }

        if let Some(keycode) = map_macos_keycode(key) {
            unsafe {
                let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
                let mut active_flags: u64 = 0;
                for &(flag, mod_kc) in &mod_keys {
                    active_flags |= flag;
                    let ev = CGEventCreateKeyboardEvent(src, mod_kc, true);
                    if !ev.is_null() {
                        CGEventSetFlags(ev, active_flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, ev);
                        CFRelease(ev);
                    }
                }

                let down = CGEventCreateKeyboardEvent(src, keycode, true);
                if !down.is_null() {
                    CGEventSetFlags(down, flags);
                    CGEventPost(K_CG_HID_EVENT_TAP, down);
                    CFRelease(down);
                }
                let up = CGEventCreateKeyboardEvent(src, keycode, false);
                if !up.is_null() {
                    CGEventSetFlags(up, flags);
                    CGEventPost(K_CG_HID_EVENT_TAP, up);
                    CFRelease(up);
                }

                for &(flag, mod_kc) in mod_keys.iter().rev() {
                    active_flags &= !flag;
                    let ev = CGEventCreateKeyboardEvent(src, mod_kc, false);
                    if !ev.is_null() {
                        CGEventSetFlags(ev, active_flags);
                        CGEventPost(K_CG_HID_EVENT_TAP, ev);
                        CFRelease(ev);
                    }
                }
                if !src.is_null() {
                    CFRelease(src);
                }
            }
        } else if flags == 0 && !key.is_empty() {
            insert_unicode(key);
        }
    }

    fn run_osascript(script: &str) {
        let _ = Command::new("osascript").arg("-e").arg(script).spawn();
    }

    pub fn run_system_action(action: SystemAction) {
        match action {
            SystemAction::VolumeUp => run_osascript(
                "set volume output volume (min(100, (output volume of (get volume settings)) + 8)) --",
            ),
            SystemAction::VolumeDown => run_osascript(
                "set volume output volume (max(0, (output volume of (get volume settings)) - 8)) --",
            ),
            SystemAction::VolumeSet(level) => {
                let capped = level.min(100);
                run_osascript(&format!("set volume output volume {capped}"));
            }
            SystemAction::VolumeMuteToggle => run_osascript(
                "set volume output muted (not (output muted of (get volume settings)))",
            ),
            SystemAction::MediaPlayPause => {
                run_osascript("tell application \"System Events\" to key code 49")
            }
            SystemAction::MediaNextTrack => {
                press_combo(&["meta".to_string()], "ArrowRight");
            }
            SystemAction::MediaPrevTrack => {
                press_combo(&["meta".to_string()], "ArrowLeft");
            }
            SystemAction::LockScreen => {
                // macOS standard Lock Screen shortcut: Ctrl + Cmd + Q
                press_combo(&["ctrl".to_string(), "meta".to_string()], "q");
            }
            SystemAction::SleepDisplay => {
                let _ = Command::new("pmset").arg("displaysleepnow").spawn();
            }
        }
    }

    pub fn read_clipboard_utf8() -> String {
        Command::new("pbpaste")
            .env("LANG", "en_US.UTF-8")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default()
    }

    pub fn clipboard_change_count() -> u64 {
        unsafe { lan_macos_pasteboard_change_count() }
    }

    pub fn write_clipboard_utf8(text: &str) {
        use std::io::Write;
        use std::process::Stdio;
        if let Ok(mut child) = Command::new("pbcopy")
            .env("LANG", "en_US.UTF-8")
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
}

#[cfg(not(windows))]
impl InputSink for OsInputSink {
    fn move_pointer_rel(&mut self, dx: i32, dy: i32) {
        #[cfg(target_os = "macos")]
        macos::move_pointer(dx, dy, self.left_button_held);
        #[cfg(not(target_os = "macos"))]
        let _ = (dx, dy);
    }

    fn scroll_rel(&mut self, dx: i32, dy: i32) {
        #[cfg(target_os = "macos")]
        macos::scroll_pixel(dx, dy);
        #[cfg(not(target_os = "macos"))]
        let _ = (dx, dy);
    }

    fn mouse_click(&mut self, button: MouseButton) {
        self.set_mouse_button(button, true);
        self.set_mouse_button(button, false);
    }

    fn set_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        if button == MouseButton::Left {
            self.left_button_held = pressed;
        }
        #[cfg(target_os = "macos")]
        macos::set_button(button, pressed);
    }

    fn insert_unicode_text(&mut self, text: &str) {
        #[cfg(target_os = "macos")]
        macos::insert_unicode(text);
        #[cfg(not(target_os = "macos"))]
        let _ = text;
    }

    fn press_key_combo(&mut self, modifiers: &[String], key: &str) {
        #[cfg(target_os = "macos")]
        macos::press_combo(modifiers, key);
        #[cfg(not(target_os = "macos"))]
        let _ = (modifiers, key);
    }

    fn trigger_system_action(&mut self, action: SystemAction) {
        #[cfg(target_os = "macos")]
        macos::run_system_action(action);
        #[cfg(not(target_os = "macos"))]
        let _ = action;
    }

    fn read_clipboard(&mut self) -> String {
        #[cfg(target_os = "macos")]
        {
            macos::read_clipboard_utf8()
        }
        #[cfg(not(target_os = "macos"))]
        {
            String::new()
        }
    }

    fn clipboard_seq(&mut self) -> u64 {
        #[cfg(target_os = "macos")]
        {
            macos::clipboard_change_count()
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    }

    fn write_clipboard(&mut self, text: &str) {
        #[cfg(target_os = "macos")]
        macos::write_clipboard_utf8(text);
        #[cfg(not(target_os = "macos"))]
        let _ = text;
    }

    fn move_pointer_norm(&mut self, norm_x: f64, norm_y: f64) {
        #[cfg(target_os = "macos")]
        {
            let rect = self
                .active_display_rect
                .as_ref()
                .and_then(|r| r.lock().ok().and_then(|g| *g));
            macos::move_norm(norm_x, norm_y, self.left_button_held, rect);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (norm_x, norm_y);
    }

    fn click_pointer_norm(
        &mut self,
        norm_x: f64,
        norm_y: f64,
        button: MouseButton,
        click_count: u8,
    ) {
        #[cfg(target_os = "macos")]
        {
            let rect = self
                .active_display_rect
                .as_ref()
                .and_then(|r| r.lock().ok().and_then(|g| *g));
            macos::click_norm(norm_x, norm_y, button, click_count, rect);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (norm_x, norm_y, button, click_count);
    }

    fn drag_pointer_norm(&mut self, phase: DragPhase, norm_x: f64, norm_y: f64) {
        match phase {
            DragPhase::Start => self.left_button_held = true,
            DragPhase::End => self.left_button_held = false,
            DragPhase::Move => {}
        }
        #[cfg(target_os = "macos")]
        {
            let rect = self
                .active_display_rect
                .as_ref()
                .and_then(|r| r.lock().ok().and_then(|g| *g));
            macos::drag_norm(phase, norm_x, norm_y, rect);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (phase, norm_x, norm_y);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn macos_pasteboard_change_count_and_copy_paste_keycodes_are_live() {
        assert_eq!(map_macos_keycode("c"), Some(0x08));
        assert_eq!(map_macos_keycode("v"), Some(0x09));
        assert_eq!(map_macos_keycode("x"), Some(0x07));
        assert_eq!(map_macos_keycode("z"), Some(0x06));
        assert!(macos::clipboard_change_count() > 0);
    }
}

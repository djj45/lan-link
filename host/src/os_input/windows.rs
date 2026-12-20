use std::ptr::{null, null_mut};

use ::windows::Win32::{
    Media::Audio::{
        eMultimedia, eRender, Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator,
        MMDeviceEnumerator,
    },
    System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    },
};
use windows_sys::Win32::{
    Foundation::POINT,
    Graphics::Gdi::ClientToScreen,
    System::Shutdown::LockWorkStation,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use super::{
    windows_clipboard,
    windows_events::{self, KeyStroke},
    OsInputSink,
};
use crate::{
    capabilities::{
        CapabilityError, DragPhase, InputSink, MouseButton, SystemAction, TextCaretProbe,
    },
    screen_stream::LogicalDisplayRect,
    windows_desktop::interactive,
};

fn key_input(event: KeyStroke) -> INPUT {
    let mut flags = 0;
    if event.released {
        flags |= KEYEVENTF_KEYUP;
    }
    if event.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if event.virtual_key == 0 {
        flags |= KEYEVENTF_UNICODE;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: event.virtual_key,
                wScan: event.scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn mouse(flags: u32, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                dwFlags: flags,
                mouseData: data as u32,
                ..Default::default()
            },
        },
    }
}

fn button_event(button: MouseButton, down: bool) -> INPUT {
    let flag = match (button, down) {
        (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
        (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
        (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
    };
    mouse(flag, 0, 0, 0)
}

fn submit(events: &[INPUT]) -> bool {
    if events.is_empty() {
        return true;
    }
    if !interactive() {
        return false;
    }
    // Send a complete chord in one call. SendInput obeys Windows integrity levels.
    let count = unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    } as usize;
    if count == events.len() {
        return true;
    }
    if count > 0 {
        // If only a prefix was accepted, release the keys/buttons we pressed.
        for event in &events[count..] {
            unsafe {
                let release = match event.r#type {
                    INPUT_KEYBOARD => event.Anonymous.ki.dwFlags & KEYEVENTF_KEYUP != 0,
                    INPUT_MOUSE => {
                        event.Anonymous.mi.dwFlags
                            & (MOUSEEVENTF_LEFTUP | MOUSEEVENTF_MIDDLEUP | MOUSEEVENTF_RIGHTUP)
                            != 0
                    }
                    _ => false,
                };
                if release {
                    SendInput(1, event, size_of::<INPUT>() as i32);
                }
            }
        }
    }
    false
}

fn set_volume(level: u8) -> ::windows::core::Result<()> {
    // Tokio can dispatch consecutive actions on different worker threads. Keep
    // all COM objects inside a matching per-thread initialization scope.
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        volume.SetMasterVolumeLevelScalar(f32::from(level.min(100)) / 100., null())
    }
}

impl OsInputSink {
    fn send(&mut self, events: &[INPUT]) -> bool {
        let ok = submit(events);
        if !ok {
            self.failure = Some(CapabilityError::Unavailable("desktop_input"));
        }
        ok
    }

    fn virtual_desktop_rect() -> LogicalDisplayRect {
        let metric = |index| f64::from(unsafe { GetSystemMetrics(index) });
        LogicalDisplayRect {
            x: metric(SM_XVIRTUALSCREEN),
            y: metric(SM_YVIRTUALSCREEN),
            width: metric(SM_CXVIRTUALSCREEN),
            height: metric(SM_CYVIRTUALSCREEN),
        }
    }

    fn current_monitor_rect(&self) -> Option<LogicalDisplayRect> {
        let metric = |index| f64::from(unsafe { GetSystemMetrics(index) });
        match &self.active_display_rect {
            Some(rect) => rect.lock().ok().and_then(|r| *r),
            None => Some(LogicalDisplayRect {
                x: 0.,
                y: 0.,
                width: metric(SM_CXSCREEN),
                height: metric(SM_CYSCREEN),
            }),
        }
    }

    fn position(&mut self, x: f64, y: f64) -> Option<INPUT> {
        let desktop = Self::virtual_desktop_rect();
        // Don't redirect stale clicks to the primary screen during a display change.
        let Some(monitor) = self.current_monitor_rect() else {
            self.failure = Some(CapabilityError::Unavailable("display"));
            return None;
        };
        let Some((dx, dy)) = windows_events::absolute_point(desktop, monitor, x, y) else {
            self.failure = Some(CapabilityError::Unavailable("display"));
            return None;
        };
        Some(mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            dx,
            dy,
            0,
        ))
    }

    fn active_display_width(&self) -> f64 {
        if let Some(rect) = self
            .active_display_rect
            .as_ref()
            .and_then(|r| r.lock().ok())
            .and_then(|r| *r)
        {
            if rect.width.is_finite() && rect.width > 0. {
                return rect.width;
            }
        }
        f64::from(unsafe { GetSystemMetrics(SM_CXSCREEN) })
    }

    fn send_keys(&mut self, keys: Vec<KeyStroke>) {
        self.send(&keys.into_iter().map(key_input).collect::<Vec<_>>());
    }
}

impl InputSink for OsInputSink {
    fn check_status(&mut self) -> Result<(), CapabilityError> {
        self.failure.take().map_or(Ok(()), Err)
    }

    fn move_pointer_rel(&mut self, dx: i32, dy: i32) {
        let width = self.active_display_width();
        let desktop = Self::virtual_desktop_rect();
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) != 0 } {
            if let Some((ax, ay)) =
                self.pointer
                    .move_on_desktop((pt.x, pt.y), desktop, dx, dy, width)
            {
                self.send(&[mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ax,
                    ay,
                    0,
                )]);
            }
            return;
        }
        let (sx, sy) = self.pointer.scale(dx, dy, width);
        if sx != 0 || sy != 0 {
            self.send(&[mouse(MOUSEEVENTF_MOVE, sx, sy, 0)]);
        }
    }

    fn scroll_rel(&mut self, dx: i32, dy: i32) {
        let (horizontal, vertical) = self.wheel.scroll(dx, dy);
        if vertical != 0 {
            self.send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, vertical)]);
        }
        if horizontal != 0 {
            self.send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, horizontal)]);
        }
    }

    fn mouse_click(&mut self, button: MouseButton) {
        self.send(&[button_event(button, true), button_event(button, false)]);
    }

    fn set_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        self.send(&[button_event(button, pressed)]);
    }

    fn move_pointer_norm(&mut self, x: f64, y: f64) {
        if let Some(pos) = self.position(x, y) {
            self.send(&[pos]);
        }
    }

    fn click_pointer_norm(&mut self, x: f64, y: f64, button: MouseButton, clicks: u8) {
        let Some(pos) = self.position(x, y) else {
            return;
        };
        let mut events = vec![pos];
        for _ in 0..clicks.clamp(1, 3) {
            events.extend([button_event(button, true), button_event(button, false)]);
        }
        self.send(&events);
    }

    fn drag_pointer_norm(&mut self, phase: DragPhase, x: f64, y: f64) {
        let pos = self.position(x, y);
        match (phase, pos) {
            (DragPhase::Start, Some(pos)) => {
                self.send(&[pos, button_event(MouseButton::Left, true)]);
            }
            (DragPhase::Move, Some(pos)) => {
                self.send(&[pos]);
            }
            (DragPhase::End, Some(pos)) => {
                self.send(&[pos, button_event(MouseButton::Left, false)]);
            }
            (DragPhase::End, None) => self.set_mouse_button(MouseButton::Left, false),
            _ => {}
        }
    }

    fn insert_unicode_text(&mut self, text: &str) {
        let mut events = Vec::with_capacity(128);
        for ch in text.chars() {
            // Never split the two UTF-16 units of a supplementary character.
            if events.len() + ch.len_utf16() * 2 > 128 {
                if !self.send(&events) {
                    return;
                }
                events.clear();
            }
            events.extend(windows_events::unicode(ch.encode_utf8(&mut [0; 4])).map(key_input));
        }
        self.send(&events);
    }

    fn press_key_combo(&mut self, modifiers: &[String], key: &str) {
        if let Some(keys) = windows_events::shortcut(modifiers, key) {
            self.send_keys(keys);
        } else if modifiers.is_empty() && key.chars().count() == 1 {
            self.insert_unicode_text(key);
        } else {
            self.failure = Some(CapabilityError::InvalidArgument("unsupported shortcut"));
        }
    }

    fn trigger_system_action(&mut self, action: SystemAction) {
        if !interactive() {
            self.failure = Some(CapabilityError::Unavailable("desktop_input"));
            return;
        }
        let ok = match action {
            SystemAction::LockScreen => unsafe { LockWorkStation() != 0 },
            SystemAction::SleepDisplay => unsafe {
                PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2) != 0
            },
            SystemAction::VolumeSet(level) => set_volume(level).is_ok(),
            action => {
                let vk = match action {
                    SystemAction::VolumeUp => VK_VOLUME_UP,
                    SystemAction::VolumeDown => VK_VOLUME_DOWN,
                    SystemAction::VolumeMuteToggle => VK_VOLUME_MUTE,
                    SystemAction::MediaPlayPause => VK_MEDIA_PLAY_PAUSE,
                    SystemAction::MediaNextTrack => VK_MEDIA_NEXT_TRACK,
                    SystemAction::MediaPrevTrack => VK_MEDIA_PREV_TRACK,
                    _ => unreachable!(),
                };
                self.send_keys(windows_events::key_sequence(&[vk]));
                return;
            }
        };
        if !ok {
            self.failure = Some(CapabilityError::Unavailable("system_action"));
        }
    }

    fn read_clipboard(&mut self) -> String {
        windows_clipboard::read().unwrap_or_else(|| {
            self.failure = Some(CapabilityError::Unavailable("clipboard"));
            String::new()
        })
    }

    fn clipboard_seq(&mut self) -> u64 {
        windows_clipboard::sequence()
    }

    fn write_clipboard(&mut self, text: &str) {
        if !windows_clipboard::write(text) {
            self.failure = Some(CapabilityError::Unavailable("clipboard"));
        }
    }

    fn probe_text_caret(&mut self) -> TextCaretProbe {
        if !interactive() {
            return TextCaretProbe::default();
        }
        let mut gti = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let gti_ok = unsafe { GetGUIThreadInfo(0, &mut gti) != 0 };
        let has_caret_rect = !gti.hwndCaret.is_null()
            && (gti.rcCaret.right > gti.rcCaret.left || gti.rcCaret.bottom > gti.rcCaret.top);
        let has_gui_caret = gti_ok && ((gti.flags & GUI_CARETBLINKING) != 0 || has_caret_rect);

        let mut caret_screen_pt: Option<POINT> = None;
        if has_caret_rect {
            let mut pt = POINT {
                x: gti.rcCaret.left + (gti.rcCaret.right - gti.rcCaret.left) / 2,
                y: gti.rcCaret.top + (gti.rcCaret.bottom - gti.rcCaret.top) / 2,
            };
            if unsafe { ClientToScreen(gti.hwndCaret, &mut pt) != 0 } {
                caret_screen_pt = Some(pt);
            }
        }

        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        let ci_ok = unsafe { GetCursorInfo(&mut ci) != 0 };
        let ibeam = unsafe { LoadCursorW(null_mut(), IDC_IBEAM) };
        let is_ibeam =
            ci_ok && (ci.flags & CURSOR_SHOWING) != 0 && !ibeam.is_null() && ci.hCursor == ibeam;

        let screen_pt = caret_screen_pt.or_else(|| {
            if ci_ok {
                Some(ci.ptScreenPos)
            } else {
                let mut pt = POINT::default();
                (unsafe { GetCursorPos(&mut pt) != 0 }).then_some(pt)
            }
        });

        let monitor = self.current_monitor_rect().or_else(|| {
            let w = f64::from(unsafe { GetSystemMetrics(SM_CXSCREEN) });
            let h = f64::from(unsafe { GetSystemMetrics(SM_CYSCREEN) });
            (w >= 1.0 && h >= 1.0).then_some(LogicalDisplayRect {
                x: 0.0,
                y: 0.0,
                width: w,
                height: h,
            })
        });

        let (x, y) = match (screen_pt, monitor) {
            (Some(pt), Some(mon)) if mon.width >= 1.0 && mon.height >= 1.0 => (
                Some(((f64::from(pt.x) - mon.x) / mon.width).clamp(0.0, 1.0)),
                Some(((f64::from(pt.y) - mon.y) / mon.height).clamp(0.0, 1.0)),
            ),
            _ => (None, None),
        };

        TextCaretProbe {
            active: has_gui_caret || is_ibeam,
            x,
            y,
        }
    }
}

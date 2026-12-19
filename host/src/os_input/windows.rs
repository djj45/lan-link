use std::ptr::null;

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
    System::Shutdown::LockWorkStation,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use super::{
    windows_clipboard,
    windows_events::{self, KeyStroke},
    OsInputSink,
};
use crate::{
    capabilities::{CapabilityError, DragPhase, InputSink, MouseButton, SystemAction},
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

    fn position(&mut self, x: f64, y: f64) -> Option<INPUT> {
        let metric = |index| f64::from(unsafe { GetSystemMetrics(index) });
        let desktop = LogicalDisplayRect {
            x: metric(SM_XVIRTUALSCREEN),
            y: metric(SM_YVIRTUALSCREEN),
            width: metric(SM_CXVIRTUALSCREEN),
            height: metric(SM_CYVIRTUALSCREEN),
        };
        let monitor = match &self.active_display_rect {
            Some(rect) => {
                // Don't redirect stale clicks to the primary screen during a display change.
                let Some(screen) = rect.lock().ok().and_then(|r| *r) else {
                    self.failure = Some(CapabilityError::Unavailable("display"));
                    return None;
                };
                screen
            }
            None => LogicalDisplayRect {
                x: 0.,
                y: 0.,
                width: metric(SM_CXSCREEN),
                height: metric(SM_CYSCREEN),
            },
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

    fn write_clipboard(&mut self, text: &str) {
        if !windows_clipboard::write(text) {
            self.failure = Some(CapabilityError::Unavailable("clipboard"));
        }
    }
}

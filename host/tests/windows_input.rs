use lan_control_host::capabilities::deck::windows_shortcut;
use lan_control_host::os_input::windows_events::{absolute_point, shortcut, unicode};
use lan_control_host::screen_stream::LogicalDisplayRect;

#[test]
fn windows_shortcuts_hold_modifiers_once_then_release_in_reverse_order() {
    let keys = shortcut(&["Ctrl".into(), "ctrl".into(), "shift".into()], "c").unwrap();
    assert_eq!(
        keys.iter()
            .map(|k| (k.virtual_key, k.released))
            .collect::<Vec<_>>(),
        [
            (17, false),
            (16, false),
            (67, false),
            (67, true),
            (16, true),
            (17, true)
        ]
    );
    let nav = shortcut(&["meta".into()], "ArrowLeft").unwrap();
    assert_eq!((nav[0].virtual_key, nav[1].virtual_key), (0x5b, 0x25));
    assert!(nav.iter().all(|k| k.extended));
    assert_eq!(shortcut(&[], "F11").unwrap()[0].virtual_key, 0x7a);
    assert_eq!(shortcut(&[], "Backspace").unwrap()[0].virtual_key, 8);
    assert_eq!(shortcut(&[], "Delete").unwrap()[0].virtual_key, 0x2e);
    assert!(shortcut(&["unknown".into()], "v").is_none());
    assert!(shortcut(&[], "not a key").is_none());
}

#[test]
fn windows_ime_preserves_chinese_emoji_and_does_not_use_the_clipboard() {
    let text = "输入法👉𝄞";
    let keys: Vec<_> = unicode(text).collect();
    let mut units = Vec::new();
    let (pairs, rest) = keys.as_chunks::<2>();
    assert!(rest.is_empty());
    for pair in pairs {
        assert_eq!(pair[0].virtual_key, 0);
        assert_eq!(pair[0].scan, pair[1].scan);
        assert!(!pair[0].released && pair[1].released);
        units.push(pair[0].scan);
    }
    assert_eq!(String::from_utf16(&units).unwrap(), text);
}

#[test]
fn windows_deck_uses_windows_desktops_and_screen_snipping_shortcuts() {
    for (action, modifiers, key) in [
        ("mission_control", "meta", "Tab"),
        ("screenshot_area", "meta,shift", "s"),
        ("desktop_left", "meta,ctrl", "ArrowLeft"),
        ("desktop_right", "meta,ctrl", "ArrowRight"),
        ("window_fullscreen", "", "F11"),
        ("spotlight", "meta", "s"),
    ] {
        let (mods, actual_key) = windows_shortcut(action).unwrap();
        assert_eq!((mods.join(",").as_str(), actual_key), (modifiers, key));
        assert!(shortcut(&mods.iter().map(|m| m.to_string()).collect::<Vec<_>>(), key).is_some());
    }
    assert!(windows_shortcut("lock_screen").is_none());
}

#[test]
fn absolute_input_tracks_the_selected_monitor_in_a_negative_origin_desktop() {
    let desktop = LogicalDisplayRect {
        x: -1920.,
        y: -1080.,
        width: 3840.,
        height: 2160.,
    };
    let upper_left = LogicalDisplayRect {
        width: 1920.,
        height: 1080.,
        ..desktop
    };
    let lower_right = LogicalDisplayRect {
        x: 0.,
        y: 0.,
        ..upper_left
    };
    let resolve = |rect, x, y| {
        let (nx, ny) = absolute_point(desktop, rect, x, y).unwrap();
        // Windows maps the 16-bit coordinate to a physical pixel in the virtual desktop.
        (nx * 3840 / 65536 - 1920, ny * 2160 / 65536 - 1080)
    };
    assert_eq!(resolve(upper_left, 0., 0.), (-1920, -1080));
    assert_eq!(resolve(upper_left, 1., 1.), (-1, -1));
    assert_eq!(resolve(lower_right, 0., 0.), (0, 0));
    assert_eq!(resolve(lower_right, 2., 5.), (1919, 1079));
    assert!(absolute_point(desktop, upper_left, f64::NAN, 0.).is_none());
    assert!(absolute_point(
        desktop,
        LogicalDisplayRect {
            x: 1921.,
            ..upper_left
        },
        0.,
        0.
    )
    .is_none());
}

#[test]
fn windows_wheel_keeps_sub_notch_motion_and_reverses_the_horizontal_axis() {
    use lan_control_host::os_input::windows_events::Wheel;
    let mut wheel = Wheel::default();
    assert_eq!(wheel.scroll(0, 12), (0, 0));
    assert_eq!(wheel.scroll(0, 36), (0, 120));
    assert_eq!(wheel.scroll(-96, -48), (240, -120));
    assert_eq!(wheel.scroll(45, 2), (0, 0));
    assert_eq!(wheel.scroll(-45, -2), (0, 0));
    assert_eq!(wheel.scroll(48, 0), (-120, 0));
}

#[test]
fn windows_relative_pointer_scales_for_4k_displays_without_dropping_subpixel_deltas() {
    use lan_control_host::os_input::windows_events::RelativePointer;
    let mut ptr = RelativePointer::default();
    // On a 3840px 4K display (2.4x reference 1600pt width), five 1-unit moves sum to exactly 12px.
    let mut total_x = 0;
    let mut total_y = 0;
    for _ in 0..5 {
        let (dx, dy) = ptr.scale(1, -1, 3840.0);
        total_x += dx;
        total_y += dy;
    }
    assert_eq!((total_x, total_y), (12, -12));
    // Displays <= 1600px stay at 1.0x without shrinking deltas.
    let mut small = RelativePointer::default();
    assert_eq!(small.scale(3, -2, 1440.0), (3, -2));
}

#[test]
fn windows_relative_pointer_bypasses_epp_with_exact_virtual_desktop_coordinates_and_handoff() {
    use lan_control_host::os_input::windows_events::RelativePointer;
    let desktop = LogicalDisplayRect {
        x: -1920.0,
        y: 0.0,
        width: 5760.0,
        height: 2160.0,
    };
    let to_phys = |(ax, ay): (i32, i32)| {
        (
            (i64::from(ax) * 5760 / 65536) as i32 - 1920,
            (i64::from(ay) * 2160 / 65536) as i32,
        )
    };

    let mut ptr = RelativePointer::default();
    let mut cursor = (1000, 1000);
    // Five 1px touchpad steps on a 3840px 4K active display advance exactly +12, -12 physical pixels.
    for _ in 0..5 {
        if let Some(abs) = ptr.move_on_desktop(cursor, desktop, 1, -1, 3840.0) {
            cursor = to_phys(abs);
        }
    }
    assert_eq!(cursor, (1012, 988));

    // Physical PC mouse moves cursor to (-500, 10); RelativePointer resyncs from new cursor position.
    let jumped = ptr
        .move_on_desktop((-500, 10), desktop, 10, -20, 1920.0)
        .map(to_phys)
        .unwrap();
    assert_eq!(
        jumped,
        (-488, 0),
        "clamps Y at top edge while still sliding horizontally"
    );
}

#[test]
fn pointer_capability_probe_caret_serializes_active_coordinates() {
    use lan_control_host::capabilities::{
        pointer::PointerCapability, Capability, CommandArgs, InputSink, MouseButton, SystemAction,
        TextCaretProbe,
    };

    struct DummyCaretSink;
    impl InputSink for DummyCaretSink {
        fn move_pointer_rel(&mut self, _: i32, _: i32) {}
        fn scroll_rel(&mut self, _: i32, _: i32) {}
        fn mouse_click(&mut self, _: MouseButton) {}
        fn set_mouse_button(&mut self, _: MouseButton, _: bool) {}
        fn insert_unicode_text(&mut self, _: &str) {}
        fn press_key_combo(&mut self, _: &[String], _: &str) {}
        fn trigger_system_action(&mut self, _: SystemAction) {}
        fn probe_text_caret(&mut self) -> TextCaretProbe {
            TextCaretProbe {
                active: true,
                x: Some(0.35),
                y: Some(0.92),
            }
        }
    }

    let cap = PointerCapability;
    let out = cap
        .execute("probe_caret", &CommandArgs::new(), &mut DummyCaretSink)
        .unwrap()
        .unwrap();
    let parsed: TextCaretProbe = serde_json::from_str(&out).unwrap();
    assert_eq!(
        parsed,
        TextCaretProbe {
            active: true,
            x: Some(0.35),
            y: Some(0.92),
        }
    );
}

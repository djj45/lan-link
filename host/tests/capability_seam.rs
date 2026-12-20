use std::collections::BTreeMap;

use lan_control_host::capabilities::{
    CapabilityError, CapabilityRegistry, Command, DragPhase, InputSink, MouseButton, PointerFrame,
    PointerOp, SystemAction,
};

#[derive(Default, Debug, PartialEq, Eq)]
struct RecordingSink {
    events: Vec<String>,
    clipboard: String,
    clipboard_seq: u64,
    clipboard_busy: bool,
    failure: Option<CapabilityError>,
}

impl InputSink for RecordingSink {
    fn move_pointer_norm(&mut self, x: f64, y: f64) {
        self.events.push(format!("absolute:{x:.3},{y:.3}"));
    }

    fn move_pointer_rel(&mut self, dx: i32, dy: i32) {
        self.events.push(format!("move:{dx},{dy}"));
    }

    fn scroll_rel(&mut self, dx: i32, dy: i32) {
        self.events.push(format!("scroll:{dx},{dy}"));
    }

    fn mouse_click(&mut self, button: MouseButton) {
        self.events.push(format!("click:{button:?}"));
    }

    fn set_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        self.events.push(format!("button:{button:?}:{pressed}"));
    }

    fn insert_unicode_text(&mut self, text: &str) {
        self.events.push(format!("ime:{text}"));
    }

    fn press_key_combo(&mut self, modifiers: &[String], key: &str) {
        self.events
            .push(format!("combo:[{}]+{key}", modifiers.join("+")));
    }

    fn trigger_system_action(&mut self, action: SystemAction) {
        self.events.push(format!("sys:{action:?}"));
    }

    fn read_clipboard(&mut self) -> String {
        self.clipboard.clone()
    }

    fn clipboard_seq(&mut self) -> u64 {
        self.clipboard_seq
    }

    fn check_status(&mut self) -> Result<(), CapabilityError> {
        self.failure.take().map_or(Ok(()), Err)
    }

    fn write_clipboard(&mut self, text: &str) {
        if self.clipboard_busy {
            self.failure = Some(CapabilityError::Unavailable("clipboard"));
            return;
        }
        self.clipboard = text.to_string();
        if self.clipboard_seq != 0 {
            self.clipboard_seq += 1;
        }
        self.events.push(format!("clip_write:{text}"));
    }

    fn click_pointer_norm(
        &mut self,
        norm_x: f64,
        norm_y: f64,
        button: MouseButton,
        click_count: u8,
    ) {
        self.events.push(format!(
            "tap_norm:{norm_x:.2},{norm_y:.2}:{button:?}:{click_count}"
        ));
    }

    fn drag_pointer_norm(&mut self, phase: DragPhase, norm_x: f64, norm_y: f64) {
        self.events
            .push(format!("drag_norm:{phase:?}:{norm_x:.2},{norm_y:.2}"));
    }
}

#[test]
fn decodes_binary_pointer_frames_and_dispatches_to_sink() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();

    let encoded = PointerFrame {
        op: PointerOp::Move,
        dx: -18,
        dy: 42,
        dt_ms: 8,
    }
    .encode();

    let decoded = registry
        .handle_pointer_bytes(&encoded, &mut sink)
        .expect("9-byte frame should decode");

    assert_eq!(decoded.dx, -18);
    assert_eq!(decoded.dy, 42);
    assert_eq!(sink.events, vec!["move:-18,42"]);
}

#[test]
fn absolute_motion_reaches_the_last_pixel_and_rejects_signed_offsets() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();
    let bytes = [3, 0, 0, 127, 255, 0, 0, 0, 0];
    let frame = registry.handle_pointer_bytes(&bytes, &mut sink).unwrap();
    assert_eq!(frame.op, PointerOp::MoveAbsolute);
    assert_eq!(frame.encode(), bytes);
    let bad = [3, 0, 0, 255, 255, 0, 0, 0, 0];
    assert!(registry.handle_pointer_bytes(&bad, &mut sink).is_err());
    assert_eq!(sink.events, vec!["absolute:0.000,1.000"]);
}

#[test]
fn routes_commands_across_registered_capability_seams() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();

    assert_eq!(
        registry.registered_names(),
        vec![
            "clipboard",
            "deck",
            "keyboard",
            "media",
            "pointer",
            "screen"
        ]
    );

    let mut ime_args = BTreeMap::new();
    ime_args.insert("text".to_string(), "你好，局域网控制".to_string());
    registry
        .dispatch(
            &Command {
                id: "cmd_1".to_string(),
                cap: "keyboard".to_string(),
                action: "ime_commit".to_string(),
                args: ime_args,
            },
            &mut sink,
        )
        .expect("IME commit should succeed");

    let mut shortcut_args = BTreeMap::new();
    shortcut_args.insert("modifiers".to_string(), "meta,shift".to_string());
    shortcut_args.insert("key".to_string(), "4".to_string());
    registry
        .dispatch(
            &Command {
                id: "cmd_2".to_string(),
                cap: "keyboard".to_string(),
                action: "shortcut".to_string(),
                args: shortcut_args,
            },
            &mut sink,
        )
        .expect("Shortcut should succeed");

    registry
        .dispatch(
            &Command {
                id: "cmd_3".to_string(),
                cap: "deck".to_string(),
                action: "lock_screen".to_string(),
                args: BTreeMap::new(),
            },
            &mut sink,
        )
        .expect("Deck lock_screen should succeed");

    assert_eq!(
        sink.events,
        vec![
            "ime:你好，局域网控制",
            "combo:[meta+shift]+4",
            "sys:LockScreen"
        ]
    );
}

#[test]
fn splits_multiline_ime_text_with_return_keys_and_handles_volume_set_and_presenter() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();

    let mut multiline_args = BTreeMap::new();
    multiline_args.insert("text".to_string(), "第一行\r\n第二行".to_string());
    registry
        .dispatch(
            &Command {
                id: "m1".to_string(),
                cap: "keyboard".to_string(),
                action: "ime_commit".to_string(),
                args: multiline_args,
            },
            &mut sink,
        )
        .expect("multiline IME should succeed");

    let mut vol_args = BTreeMap::new();
    vol_args.insert("level".to_string(), "72".to_string());
    registry
        .dispatch(
            &Command {
                id: "m2".to_string(),
                cap: "media".to_string(),
                action: "volume_set".to_string(),
                args: vol_args,
            },
            &mut sink,
        )
        .expect("volume_set should succeed");

    registry
        .dispatch(
            &Command {
                id: "m3".to_string(),
                cap: "deck".to_string(),
                action: "present_blackout".to_string(),
                args: BTreeMap::new(),
            },
            &mut sink,
        )
        .expect("present_blackout should succeed");

    assert_eq!(
        sink.events,
        vec![
            "ime:第一行",
            "combo:[]+Return",
            "ime:第二行",
            "sys:VolumeSet(72)",
            "combo:[]+b",
        ]
    );
}

#[test]
fn supports_bidirectional_clipboard_push_paste_and_pull() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();

    let mut push_args = BTreeMap::new();
    push_args.insert("text".to_string(), "局域网剪贴板同步内容".to_string());
    let push_out = registry
        .dispatch(
            &Command {
                id: "clip_1".to_string(),
                cap: "clipboard".to_string(),
                action: "push_and_paste".to_string(),
                args: push_args,
            },
            &mut sink,
        )
        .expect("push_and_paste should succeed");
    assert_eq!(push_out, None);

    let pulled = registry
        .dispatch(
            &Command {
                id: "clip_2".to_string(),
                cap: "clipboard".to_string(),
                action: "pull".to_string(),
                args: BTreeMap::new(),
            },
            &mut sink,
        )
        .expect("pull should succeed");
    assert_eq!(pulled.as_deref(), Some("局域网剪贴板同步内容"));
}

#[test]
fn dispatches_normalized_screen_tap_double_click_and_drag() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();

    let mut tap_args = BTreeMap::new();
    tap_args.insert("x".to_string(), "0.25".to_string());
    tap_args.insert("y".to_string(), "0.75".to_string());
    tap_args.insert("button".to_string(), "left".to_string());
    tap_args.insert("clicks".to_string(), "2".to_string());
    registry
        .dispatch(
            &Command {
                id: "st1".to_string(),
                cap: "pointer".to_string(),
                action: "tap_norm".to_string(),
                args: tap_args,
            },
            &mut sink,
        )
        .expect("tap_norm should succeed");

    let mut drag_args = BTreeMap::new();
    drag_args.insert("phase".to_string(), "start".to_string());
    drag_args.insert("x".to_string(), "0.50".to_string());
    drag_args.insert("y".to_string(), "0.40".to_string());
    registry
        .dispatch(
            &Command {
                id: "sd1".to_string(),
                cap: "pointer".to_string(),
                action: "drag_norm".to_string(),
                args: drag_args,
            },
            &mut sink,
        )
        .expect("drag_norm should succeed");

    assert_eq!(
        sink.events,
        vec!["tap_norm:0.25,0.75:Left:2", "drag_norm:Start:0.50,0.40"]
    );
}

#[test]
fn a_busy_clipboard_does_not_paste_previous_contents_or_report_success() {
    let mut sink = RecordingSink {
        clipboard: "old".to_string(),
        clipboard_busy: true,
        ..Default::default()
    };
    let registry = CapabilityRegistry::with_defaults();
    for action in ["push", "push_and_paste"] {
        let cmd = Command {
            id: "clipboard".into(),
            cap: "clipboard".into(),
            action: action.into(),
            args: BTreeMap::from([("text".into(), "new".into())]),
        };
        assert_eq!(
            registry.dispatch(&cmd, &mut sink),
            Err(CapabilityError::Unavailable("clipboard"))
        );
        assert_eq!(sink.clipboard, "old");
        assert!(sink.events.is_empty());
    }
}

#[test]
fn conditional_push_and_paste_respects_remote_clipboard_sequence_changes() {
    let mut sink = RecordingSink {
        clipboard: "initial_remote".to_string(),
        clipboard_seq: 7,
        ..Default::default()
    };
    let registry = CapabilityRegistry::with_defaults();

    let seq = registry
        .dispatch(
            &Command {
                id: "s0".into(),
                cap: "clipboard".into(),
                action: "seq".into(),
                args: BTreeMap::new(),
            },
            &mut sink,
        )
        .expect("clipboard seq should succeed");
    assert_eq!(seq.as_deref(), Some("7"));

    // Matching sequence: local clipboard text replaces remote clipboard and pastes.
    let updated_seq = registry
        .dispatch(
            &Command {
                id: "p1".into(),
                cap: "clipboard".into(),
                action: "push_and_paste".into(),
                args: BTreeMap::from([
                    ("text".into(), "local_copied_text".into()),
                    ("if_seq".into(), "7".into()),
                ]),
            },
            &mut sink,
        )
        .expect("matching if_seq push_and_paste should succeed");
    assert_eq!(updated_seq.as_deref(), Some("8"));
    assert_eq!(sink.clipboard, "local_copied_text");

    // Simulate user copying a file/object directly on the remote OS (sequence advances to 9).
    sink.clipboard = "remote_finder_file".to_string();
    sink.clipboard_seq = 9;
    sink.events.clear();

    // Stale sequence: must NOT overwrite remote_finder_file, only emit native paste shortcut!
    let preserved_seq = registry
        .dispatch(
            &Command {
                id: "p2".into(),
                cap: "clipboard".into(),
                action: "push_and_paste".into(),
                args: BTreeMap::from([
                    ("text".into(), "stale_local_text".into()),
                    ("if_seq".into(), "8".into()),
                ]),
            },
            &mut sink,
        )
        .expect("stale if_seq push_and_paste should preserve remote clipboard");
    assert_eq!(preserved_seq.as_deref(), Some("9"));
    assert_eq!(sink.clipboard, "remote_finder_file");
    let expected_combo = if cfg!(target_os = "macos") {
        "combo:[meta]+v"
    } else {
        "combo:[ctrl]+v"
    };
    assert_eq!(sink.events, vec![expected_combo]);
}

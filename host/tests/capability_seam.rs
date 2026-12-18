use std::collections::BTreeMap;

use lan_control_host::capabilities::{
    CapabilityRegistry, Command, InputSink, MouseButton, PointerFrame, PointerOp, SystemAction,
};

#[derive(Default, Debug, PartialEq, Eq)]
struct RecordingSink {
    events: Vec<String>,
    clipboard: String,
}

impl InputSink for RecordingSink {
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

    fn write_clipboard(&mut self, text: &str) {
        self.clipboard = text.to_string();
        self.events.push(format!("clip_write:{text}"));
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
fn routes_commands_across_registered_capability_seams() {
    let registry = CapabilityRegistry::with_defaults();
    let mut sink = RecordingSink::default();

    assert_eq!(
        registry.registered_names(),
        vec!["clipboard", "deck", "keyboard", "media", "pointer"]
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

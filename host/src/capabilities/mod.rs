pub mod clipboard;
pub mod deck;
pub mod keyboard;
pub mod media;
pub mod pointer;
pub mod screen;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use self::clipboard::ClipboardCapability;
use self::deck::DeckCapability;
use self::keyboard::KeyboardCapability;
use self::media::MediaCapability;
use self::pointer::PointerCapability;
use self::screen::ScreenCapability;

pub const POINTER_FRAME_LEN: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PointerOp {
    Move = 0x01,
    Scroll = 0x02,
    /// Absolute position on the subscribed desktop, each axis in 0..=32767.
    MoveAbsolute = 0x03,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerFrame {
    pub op: PointerOp,
    pub dx: i16,
    pub dy: i16,
    pub dt_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameDecodeError {
    InvalidLength(usize),
    UnknownOpcode(u8),
    InvalidPosition,
}

impl PointerFrame {
    pub fn encode(&self) -> [u8; POINTER_FRAME_LEN] {
        let mut buf = [0u8; POINTER_FRAME_LEN];
        buf[0] = self.op as u8;
        buf[1..3].copy_from_slice(&self.dx.to_be_bytes());
        buf[3..5].copy_from_slice(&self.dy.to_be_bytes());
        buf[5..9].copy_from_slice(&self.dt_ms.to_be_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FrameDecodeError> {
        if bytes.len() != POINTER_FRAME_LEN {
            return Err(FrameDecodeError::InvalidLength(bytes.len()));
        }
        let op = match bytes[0] {
            0x01 => PointerOp::Move,
            0x02 => PointerOp::Scroll,
            0x03 => PointerOp::MoveAbsolute,
            other => return Err(FrameDecodeError::UnknownOpcode(other)),
        };
        let dx = i16::from_be_bytes([bytes[1], bytes[2]]);
        let dy = i16::from_be_bytes([bytes[3], bytes[4]]);
        if op == PointerOp::MoveAbsolute && (dx < 0 || dy < 0) {
            return Err(FrameDecodeError::InvalidPosition);
        }
        let dt_ms = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
        Ok(Self { op, dx, dy, dt_ms })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    Start,
    Move,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemAction {
    MediaPlayPause,
    MediaNextTrack,
    MediaPrevTrack,
    VolumeUp,
    VolumeDown,
    VolumeSet(u8),
    VolumeMuteToggle,
    LockScreen,
    SleepDisplay,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TextCaretProbe {
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
}

/// Thin OS input injection seam (implemented by Enigo/CGEvent/SendInput in production,
/// and by in-memory recorders in unit/integration tests).
pub trait InputSink {
    /// Consume any platform failure before acknowledging a command or continuing a sequence.
    fn check_status(&mut self) -> Result<(), CapabilityError> {
        Ok(())
    }
    fn move_pointer_rel(&mut self, dx: i32, dy: i32);
    fn scroll_rel(&mut self, dx: i32, dy: i32);
    fn mouse_click(&mut self, button: MouseButton);
    fn set_mouse_button(&mut self, button: MouseButton, pressed: bool);
    fn insert_unicode_text(&mut self, text: &str);
    fn press_key_combo(&mut self, modifiers: &[String], key: &str);
    fn trigger_system_action(&mut self, action: SystemAction);
    fn read_clipboard(&mut self) -> String {
        String::new()
    }
    fn clipboard_seq(&mut self) -> u64 {
        0
    }
    fn write_clipboard(&mut self, _text: &str) {}
    fn move_pointer_norm(&mut self, _norm_x: f64, _norm_y: f64) {}
    fn click_pointer_norm(
        &mut self,
        _norm_x: f64,
        _norm_y: f64,
        _button: MouseButton,
        _click_count: u8,
    ) {
    }
    fn drag_pointer_norm(&mut self, _phase: DragPhase, _norm_x: f64, _norm_y: f64) {}
    fn probe_text_caret(&mut self) -> TextCaretProbe {
        TextCaretProbe::default()
    }
}

pub type CommandArgs = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub id: String,
    pub cap: String,
    pub action: String,
    #[serde(default)]
    pub args: CommandArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityError {
    UnknownCapability(String),
    UnknownAction { cap: String, action: String },
    InvalidArgument(&'static str),
    Unavailable(&'static str),
}

/// Extension seam for every Host control domain.
pub trait Capability: Send + Sync {
    fn name(&self) -> &'static str;
    fn execute(
        &self,
        action: &str,
        args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError>;
}

#[derive(Default)]
pub struct CapabilityRegistry {
    capabilities: BTreeMap<&'static str, Box<dyn Capability>>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_defaults() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(PointerCapability));
        registry.register(Box::new(KeyboardCapability));
        registry.register(Box::new(MediaCapability));
        registry.register(Box::new(DeckCapability));
        registry.register(Box::new(ClipboardCapability));
        registry.register(Box::new(ScreenCapability));
        registry
    }

    pub fn register(&mut self, capability: Box<dyn Capability>) {
        self.capabilities.insert(capability.name(), capability);
    }

    pub fn registered_names(&self) -> Vec<&'static str> {
        self.capabilities.keys().copied().collect()
    }

    pub fn dispatch(
        &self,
        command: &Command,
        sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError> {
        let cap = self
            .capabilities
            .get(command.cap.as_str())
            .ok_or_else(|| CapabilityError::UnknownCapability(command.cap.clone()))?;
        // An earlier fire-and-forget pointer frame has no command acknowledgement.
        let _ = sink.check_status();
        let result = cap.execute(&command.action, &command.args, sink);
        sink.check_status()?;
        result
    }

    pub fn handle_pointer_bytes(
        &self,
        raw_frame: &[u8],
        sink: &mut dyn InputSink,
    ) -> Result<PointerFrame, FrameDecodeError> {
        let frame = PointerFrame::decode(raw_frame)?;
        match frame.op {
            PointerOp::Move => sink.move_pointer_rel(i32::from(frame.dx), i32::from(frame.dy)),
            PointerOp::Scroll => sink.scroll_rel(i32::from(frame.dx), i32::from(frame.dy)),
            PointerOp::MoveAbsolute => sink.move_pointer_norm(
                f64::from(frame.dx) / f64::from(i16::MAX),
                f64::from(frame.dy) / f64::from(i16::MAX),
            ),
        }
        Ok(frame)
    }
}

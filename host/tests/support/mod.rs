use lan_control_host::capabilities::{DragPhase, InputSink, MouseButton, SystemAction};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct SharedRecordingSink {
    events: Arc<Mutex<Vec<String>>>,
}

impl SharedRecordingSink {
    pub fn snapshot(&self) -> Vec<String> {
        self.events.lock().expect("events lock").clone()
    }
}

impl InputSink for SharedRecordingSink {
    fn move_pointer_norm(&mut self, x: f64, y: f64) {
        self.events
            .lock()
            .unwrap()
            .push(format!("absolute:{x:.3},{y:.3}"));
    }
    fn move_pointer_rel(&mut self, dx: i32, dy: i32) {
        self.events.lock().unwrap().push(format!("move:{dx},{dy}"));
    }
    fn scroll_rel(&mut self, dx: i32, dy: i32) {
        self.events
            .lock()
            .unwrap()
            .push(format!("scroll:{dx},{dy}"));
    }
    fn mouse_click(&mut self, button: MouseButton) {
        self.events
            .lock()
            .unwrap()
            .push(format!("click:{button:?}"));
    }
    fn set_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        self.events
            .lock()
            .unwrap()
            .push(format!("button:{button:?}:{pressed}"));
    }
    fn click_pointer_norm(&mut self, x: f64, y: f64, button: MouseButton, count: u8) {
        self.events
            .lock()
            .unwrap()
            .push(format!("tap:{x:.3},{y:.3}:{button:?}:{count}"));
    }
    fn drag_pointer_norm(&mut self, phase: DragPhase, x: f64, y: f64) {
        self.events
            .lock()
            .unwrap()
            .push(format!("drag:{phase:?}:{x:.3},{y:.3}"));
    }
    fn insert_unicode_text(&mut self, text: &str) {
        self.events.lock().unwrap().push(format!("ime:{text}"));
    }
    fn press_key_combo(&mut self, modifiers: &[String], key: &str) {
        self.events
            .lock()
            .unwrap()
            .push(format!("combo:[{}]+{key}", modifiers.join("+")));
    }
    fn trigger_system_action(&mut self, action: SystemAction) {
        self.events.lock().unwrap().push(format!("sys:{action:?}"));
    }
}

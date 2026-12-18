use super::{Capability, CapabilityError, CommandArgs, InputSink, SystemAction};

pub struct DeckCapability;

impl Capability for DeckCapability {
    fn name(&self) -> &'static str {
        "deck"
    }

    fn execute(
        &self,
        action: &str,
        _args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError> {
        match action {
            "lock_screen" => sink.trigger_system_action(SystemAction::LockScreen),
            "sleep_display" => sink.trigger_system_action(SystemAction::SleepDisplay),
            "mission_control" => sink.press_key_combo(&["ctrl".to_string()], "ArrowUp"),
            "desktop_left" => sink.press_key_combo(&["ctrl".to_string()], "ArrowLeft"),
            "desktop_right" => sink.press_key_combo(&["ctrl".to_string()], "ArrowRight"),
            "screenshot_area" => {
                sink.press_key_combo(&["meta".to_string(), "shift".to_string()], "4")
            }
            "window_fullscreen" => {
                sink.press_key_combo(&["ctrl".to_string(), "meta".to_string()], "f")
            }
            "spotlight" => sink.press_key_combo(&["meta".to_string()], "Space"),
            "present_next" => sink.press_key_combo(&[], "ArrowRight"),
            "present_prev" => sink.press_key_combo(&[], "ArrowLeft"),
            "present_blackout" => sink.press_key_combo(&[], "b"),
            "present_exit" => sink.press_key_combo(&[], "Escape"),
            other => {
                return Err(CapabilityError::UnknownAction {
                    cap: self.name().to_string(),
                    action: other.to_string(),
                })
            }
        }
        Ok(None)
    }
}

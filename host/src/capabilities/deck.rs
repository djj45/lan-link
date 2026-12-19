use super::{Capability, CapabilityError, CommandArgs, InputSink, SystemAction};

pub struct DeckCapability;

/// The wire action names are stable across desktop platforms.
pub fn windows_shortcut(action: &str) -> Option<(&'static [&'static str], &'static str)> {
    Some(match action {
        "mission_control" => (&["meta"], "Tab"),
        "desktop_left" => (&["meta", "ctrl"], "ArrowLeft"),
        "desktop_right" => (&["meta", "ctrl"], "ArrowRight"),
        "screenshot_area" => (&["meta", "shift"], "s"),
        "window_fullscreen" => (&[], "F11"),
        "spotlight" => (&["meta"], "s"),
        _ => return None,
    })
}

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
        #[cfg(windows)]
        if let Some((mods, key)) = windows_shortcut(action) {
            sink.press_key_combo(&mods.iter().map(|m| m.to_string()).collect::<Vec<_>>(), key);
            return Ok(None);
        }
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

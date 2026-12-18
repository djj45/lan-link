use super::{Capability, CapabilityError, CommandArgs, InputSink, SystemAction};

pub struct MediaCapability;

impl Capability for MediaCapability {
    fn name(&self) -> &'static str {
        "media"
    }

    fn execute(
        &self,
        action: &str,
        args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError> {
        match action {
            "play_pause" => sink.trigger_system_action(SystemAction::MediaPlayPause),
            "next_track" => sink.trigger_system_action(SystemAction::MediaNextTrack),
            "prev_track" => sink.trigger_system_action(SystemAction::MediaPrevTrack),
            "volume_up" => sink.trigger_system_action(SystemAction::VolumeUp),
            "volume_down" => sink.trigger_system_action(SystemAction::VolumeDown),
            "mute_toggle" => sink.trigger_system_action(SystemAction::VolumeMuteToggle),
            "volume_set" => {
                let level_str = args
                    .get("level")
                    .ok_or(CapabilityError::InvalidArgument("missing volume level"))?;
                let level: u8 = level_str
                    .parse::<u8>()
                    .map_err(|_| CapabilityError::InvalidArgument("volume level must be 0..=100"))?
                    .min(100);
                sink.trigger_system_action(SystemAction::VolumeSet(level));
            }
            "seek_forward" => sink.press_key_combo(&[], "ArrowRight"),
            "seek_backward" => sink.press_key_combo(&[], "ArrowLeft"),
            "fullscreen_video" => sink.press_key_combo(&[], "f"),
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

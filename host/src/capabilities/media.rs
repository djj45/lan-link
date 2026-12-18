use super::{Capability, CapabilityError, CommandArgs, InputSink, SystemAction};

pub struct MediaCapability;

impl Capability for MediaCapability {
    fn name(&self) -> &'static str {
        "media"
    }

    fn execute(
        &self,
        action: &str,
        _args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<(), CapabilityError> {
        let sys_action = match action {
            "play_pause" => SystemAction::MediaPlayPause,
            "next_track" => SystemAction::MediaNextTrack,
            "prev_track" => SystemAction::MediaPrevTrack,
            "volume_up" => SystemAction::VolumeUp,
            "volume_down" => SystemAction::VolumeDown,
            "mute_toggle" => SystemAction::VolumeMuteToggle,
            other => {
                return Err(CapabilityError::UnknownAction {
                    cap: self.name().to_string(),
                    action: other.to_string(),
                })
            }
        };
        sink.trigger_system_action(sys_action);
        Ok(())
    }
}

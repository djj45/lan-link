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
    ) -> Result<(), CapabilityError> {
        match action {
            "lock_screen" => {
                sink.trigger_system_action(SystemAction::LockScreen);
                Ok(())
            }
            "present_next" => {
                sink.press_key_combo(&[], "ArrowRight");
                Ok(())
            }
            "present_prev" => {
                sink.press_key_combo(&[], "ArrowLeft");
                Ok(())
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

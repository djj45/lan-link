use super::{Capability, CapabilityError, CommandArgs, InputSink};

pub struct KeyboardCapability;

impl Capability for KeyboardCapability {
    fn name(&self) -> &'static str {
        "keyboard"
    }

    fn execute(
        &self,
        action: &str,
        args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<(), CapabilityError> {
        match action {
            "ime_commit" => {
                let text = args
                    .get("text")
                    .ok_or(CapabilityError::InvalidArgument("missing text"))?;
                if !text.is_empty() {
                    sink.insert_unicode_text(text);
                }
                Ok(())
            }
            "shortcut" => {
                let key = args
                    .get("key")
                    .ok_or(CapabilityError::InvalidArgument("missing key"))?;
                let modifiers: Vec<String> = args
                    .get("modifiers")
                    .map(|m| {
                        m.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                sink.press_key_combo(&modifiers, key);
                Ok(())
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

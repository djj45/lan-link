use super::{Capability, CapabilityError, CommandArgs, InputSink};

pub struct ClipboardCapability;

impl ClipboardCapability {
    fn primary_paste_modifier() -> String {
        if cfg!(target_os = "macos") {
            "meta".to_string()
        } else {
            "ctrl".to_string()
        }
    }
}

impl Capability for ClipboardCapability {
    fn name(&self) -> &'static str {
        "clipboard"
    }

    fn execute(
        &self,
        action: &str,
        args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError> {
        match action {
            "push" => {
                let text = args
                    .get("text")
                    .ok_or(CapabilityError::InvalidArgument("missing clipboard text"))?;
                sink.write_clipboard(text);
                Ok(None)
            }
            "push_and_paste" => {
                let text = args
                    .get("text")
                    .ok_or(CapabilityError::InvalidArgument("missing clipboard text"))?;
                sink.write_clipboard(text);
                sink.check_status()?;
                sink.press_key_combo(&[Self::primary_paste_modifier()], "v");
                Ok(None)
            }
            "pull" => {
                let current = sink.read_clipboard();
                Ok(Some(current))
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

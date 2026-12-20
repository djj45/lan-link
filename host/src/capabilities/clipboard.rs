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
                sink.check_status()?;
                Ok(None)
            }
            "push_and_paste" => {
                let text = args
                    .get("text")
                    .ok_or(CapabilityError::InvalidArgument("missing clipboard text"))?;
                let remote_changed = args
                    .get("if_seq")
                    .and_then(|raw| raw.parse::<u64>().ok())
                    .filter(|&expected| expected != 0)
                    .is_some_and(|expected| {
                        let current = sink.clipboard_seq();
                        current != 0 && current != expected
                    });
                if !remote_changed {
                    sink.write_clipboard(text);
                    sink.check_status()?;
                }
                sink.press_key_combo(&[Self::primary_paste_modifier()], "v");
                let seq = sink.clipboard_seq();
                Ok((seq != 0).then(|| seq.to_string()))
            }
            "pull" => {
                let current = sink.read_clipboard();
                Ok(Some(current))
            }
            "seq" => Ok(Some(sink.clipboard_seq().to_string())),
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

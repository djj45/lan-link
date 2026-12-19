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
    ) -> Result<Option<String>, CapabilityError> {
        match action {
            "ime_commit" => {
                let raw_text = args
                    .get("text")
                    .ok_or(CapabilityError::InvalidArgument("missing text"))?;
                if raw_text.is_empty() {
                    return Ok(None);
                }
                // Normalize CRLF -> LF and emit explicit Return key presses between lines
                // so macOS/Windows editors, terminals, and chat boxes handle multi-line pastes cleanly.
                let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
                let lines: Vec<&str> = normalized.split('\n').collect();
                for (idx, line) in lines.iter().enumerate() {
                    if !line.is_empty() {
                        sink.insert_unicode_text(line);
                        sink.check_status()?;
                    }
                    if idx + 1 < lines.len() {
                        sink.press_key_combo(&[], "Return");
                        sink.check_status()?;
                    }
                }
                Ok(None)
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
                Ok(None)
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

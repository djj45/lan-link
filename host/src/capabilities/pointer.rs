use super::{Capability, CapabilityError, CommandArgs, InputSink, MouseButton};

pub struct PointerCapability;

impl Capability for PointerCapability {
    fn name(&self) -> &'static str {
        "pointer"
    }

    fn execute(
        &self,
        action: &str,
        args: &CommandArgs,
        sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError> {
        match action {
            "click" => {
                let button = match args.get("button").map(String::as_str).unwrap_or("left") {
                    "left" => MouseButton::Left,
                    "right" => MouseButton::Right,
                    "middle" => MouseButton::Middle,
                    _ => return Err(CapabilityError::InvalidArgument("unsupported mouse button")),
                };
                sink.mouse_click(button);
                Ok(None)
            }
            "drag_lock" => {
                let pressed = match args.get("active").map(String::as_str) {
                    Some("true") => true,
                    Some("false") => false,
                    _ => return Err(CapabilityError::InvalidArgument("active must be true/false")),
                };
                sink.set_mouse_button(MouseButton::Left, pressed);
                Ok(None)
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

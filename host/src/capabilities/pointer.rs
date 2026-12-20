use super::{Capability, CapabilityError, CommandArgs, DragPhase, InputSink, MouseButton};

pub struct PointerCapability;

fn parse_norm_coord(args: &CommandArgs, key: &'static str) -> Result<f64, CapabilityError> {
    let raw = args.get(key).ok_or(CapabilityError::InvalidArgument(
        "missing normalized coordinate",
    ))?;
    let val: f64 = raw
        .parse()
        .map_err(|_| CapabilityError::InvalidArgument("invalid coordinate float"))?;
    if !val.is_finite() {
        return Err(CapabilityError::InvalidArgument("non-finite coordinate"));
    }
    Ok(val.clamp(0.0, 1.0))
}

fn parse_button(args: &CommandArgs) -> Result<MouseButton, CapabilityError> {
    match args.get("button").map(String::as_str).unwrap_or("left") {
        "left" => Ok(MouseButton::Left),
        "right" => Ok(MouseButton::Right),
        "middle" => Ok(MouseButton::Middle),
        _ => Err(CapabilityError::InvalidArgument("unsupported mouse button")),
    }
}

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
                let button = parse_button(args)?;
                sink.mouse_click(button);
                Ok(None)
            }
            "drag_lock" => {
                let pressed = match args.get("active").map(String::as_str) {
                    Some("true") => true,
                    Some("false") => false,
                    _ => {
                        return Err(CapabilityError::InvalidArgument(
                            "active must be true/false",
                        ))
                    }
                };
                sink.set_mouse_button(MouseButton::Left, pressed);
                Ok(None)
            }
            "move_norm" => {
                let nx = parse_norm_coord(args, "x")?;
                let ny = parse_norm_coord(args, "y")?;
                sink.move_pointer_norm(nx, ny);
                Ok(None)
            }
            "tap_norm" => {
                let nx = parse_norm_coord(args, "x")?;
                let ny = parse_norm_coord(args, "y")?;
                let button = parse_button(args)?;
                let clicks: u8 = args
                    .get("clicks")
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(1)
                    .clamp(1, 3);
                sink.click_pointer_norm(nx, ny, button, clicks);
                Ok(None)
            }
            "drag_norm" => {
                let nx = parse_norm_coord(args, "x")?;
                let ny = parse_norm_coord(args, "y")?;
                let phase = match args.get("phase").map(String::as_str) {
                    Some("start") => DragPhase::Start,
                    Some("move") => DragPhase::Move,
                    Some("end") => DragPhase::End,
                    _ => {
                        return Err(CapabilityError::InvalidArgument(
                            "phase must be start/move/end",
                        ))
                    }
                };
                sink.drag_pointer_norm(phase, nx, ny);
                Ok(None)
            }
            "probe_caret" => {
                let probe = sink.probe_text_caret();
                let json = serde_json::to_string(&probe)
                    .map_err(|_| CapabilityError::Unavailable("serialize"))?;
                Ok(Some(json))
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

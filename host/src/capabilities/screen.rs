use super::{Capability, CapabilityError, CommandArgs, InputSink};
use crate::screen_stream::{check_screen_capture_permission, request_screen_capture_permission};

/// Metadata & permission capability for live desktop screen streaming.
/// Session-level stream subscription lifecycle (`subscribe` / `unsubscribe`) is handled
/// directly by the WebSocket session loop so frames push only to subscribed sockets.
pub struct ScreenCapability;

impl Capability for ScreenCapability {
    fn name(&self) -> &'static str {
        "screen"
    }

    fn execute(
        &self,
        action: &str,
        _args: &CommandArgs,
        _sink: &mut dyn InputSink,
    ) -> Result<Option<String>, CapabilityError> {
        match action {
            "status" => {
                let granted = check_screen_capture_permission();
                Ok(Some(
                    serde_json::json!({ "screenCaptureGranted": granted }).to_string(),
                ))
            }
            "request_permission" => {
                let granted = request_screen_capture_permission();
                Ok(Some(
                    serde_json::json!({ "screenCaptureGranted": granted }).to_string(),
                ))
            }
            other => Err(CapabilityError::UnknownAction {
                cap: self.name().to_string(),
                action: other.to_string(),
            }),
        }
    }
}

use lan_control_host::os_input::{check_input_permissions, map_macos_keycode};

#[test]
fn maps_standard_navigation_and_alphanumeric_keys_to_macos_keycodes() {
    assert_eq!(map_macos_keycode("Return"), Some(0x24));
    assert_eq!(map_macos_keycode("Escape"), Some(0x35));
    assert_eq!(map_macos_keycode("Backspace"), Some(0x33));
    assert_eq!(map_macos_keycode("Space"), Some(0x31));
    assert_eq!(map_macos_keycode("ArrowRight"), Some(0x7C));
    assert_eq!(map_macos_keycode("ArrowLeft"), Some(0x7B));
    assert_eq!(map_macos_keycode("q"), Some(0x0C));
    assert_eq!(map_macos_keycode("4"), Some(0x15));
    assert_eq!(map_macos_keycode("NonExistentKey"), None);
}

#[test]
fn reports_structured_platform_permission_status() {
    let status = check_input_permissions();
    assert!(!status.platform.is_empty());
    #[cfg(windows)]
    {
        assert_eq!(status.platform, "windows");
        assert_eq!(status.accessibility_granted, status.guidance.is_none());
        assert_eq!(
            status.screen_capture_granted,
            status.screen_guidance.is_none()
        );
    }
    if status.platform == "macos" && !status.accessibility_granted {
        assert!(
            status
                .guidance
                .as_deref()
                .unwrap_or_default()
                .contains("辅助功能"),
            "missing guidance when accessibility is not granted"
        );
    }
}

#![cfg(windows)]

#[test]
fn windows_double_click_uses_a_per_user_directory_not_the_working_directory() {
    use lan_control_host::windows_desktop::{data_directory, downloads_directory};
    let dir = data_directory().unwrap();
    assert!(dir.is_absolute());
    assert!(dir.ends_with("LAN Control"));
    if let Some(downloads) = downloads_directory() {
        assert!(downloads.is_absolute());
        assert_ne!(dir, downloads.join("LAN Control"));
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lan-control-host"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("LOCALAPPDATA") && help.contains("--https") && help.contains("--open"));
    assert!(!help.contains("this working directory"));
}

#[test]
fn windows_preflight_checks_the_profile_without_starting_a_listener_or_issuing_tickets() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_lan-control-host"))
        .args(["--check"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!stdout.contains("#ticket=") && !stdout.contains("listening on"));
    if result.status.success() {
        assert!(stdout.contains("Private Windows storage verified"));
    } else {
        assert!(stderr.contains("private Windows storage"), "{stderr}");
    }
}

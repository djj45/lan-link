use lan_control_host::{
    pairing::{PairingError, PairingStore},
    transport::{LaunchOptions, Mode, Transport},
};
use std::{fs, path::PathBuf};

fn dir(label: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("lan-control-https-{}-{label}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

#[test]
fn command_line_mode_and_certificate_selection_are_unambiguous() {
    let parse = |args: &[&str]| LaunchOptions::parse(args.iter().map(|s| s.to_string()));
    assert_eq!(parse(&[]).unwrap().mode, None);
    assert_eq!(parse(&["--https"]).unwrap().mode, Some(Mode::Https));
    assert_eq!(parse(&["--http"]).unwrap().mode, Some(Mode::Http));
    assert_eq!(parse(&["--local-cert"]).unwrap().mode, Some(Mode::Https));
    assert!(parse(&["--http", "--https"]).is_err());
    assert!(parse(&["--tls-cert", "chain.pem"]).is_err());
    assert!(parse(&["--tls-host", "--https"]).is_err());
    assert!(parse(&["--htps"]).is_err());
    let all = [
        "--tls-host",
        "remote.example.test",
        "--tls-cert",
        "chain.pem",
        "--tls-key",
        "key.pem",
    ];
    let options = parse(&all).unwrap();
    assert_eq!(options.mode, Some(Mode::Https));
    assert!(options.certificate.unwrap().chain.is_absolute());
    assert!(parse(&[&all[..], &["--local-cert"]].concat()).is_err());
}

#[test]
fn saved_mode_and_authority_survive_restart_and_credentials_are_scoped_to_one_mode() {
    let dir = dir("storage");
    let settings = dir.join("network.json");
    let state = dir.join("db.json");
    let load = || {
        PairingStore::load_with_persistence(&state)
            .unwrap()
            .with_transport(Transport::load(&settings, LaunchOptions::default()).unwrap())
    };
    let mut db = load();
    assert_eq!(db.mode(), Mode::Http);
    let ticket = db.issue_random_ticket(10, 100);
    db.redeem_ticket(&ticket.code, "old", "Phone", 11).unwrap();
    let before = db.issue_random_ticket(12, 100);
    assert!(db.switch_mode(Mode::Https).unwrap());
    assert!(db.get_trusted_device("old").is_none());
    assert_eq!(
        db.redeem_ticket(&before.code, "unexpected", "New", 13),
        Err(PairingError::InvalidOrUsedTicket)
    );
    let next = db.issue_random_ticket(14, 100);
    assert_eq!(
        db.redeem_ticket(&next.code, "old", "Other", 15),
        Err(PairingError::DeviceIdUnavailable)
    );
    let trusted = db.redeem_ticket(&next.code, "secure", "Phone", 16).unwrap();
    assert_eq!(trusted.mode, Mode::Https);
    assert!(db
        .build_pairing_url("192.168.0.1", 9845, "abc")
        .starts_with("https://192.168.0.1:9845/#ticket=abc&pk="));
    drop(db);
    let saved = fs::read(&settings).unwrap();
    let mut db = load();
    assert_eq!(db.mode(), Mode::Https);
    assert_eq!(db.get_trusted_device("secure"), Some(&trusted));
    assert!(db.get_trusted_device("old").is_none());
    db.switch_mode(Mode::Http).unwrap();
    assert!(db.get_trusted_device("old").is_some());
    assert!(db.get_trusted_device("secure").is_none());
    db.switch_mode(Mode::Https).unwrap();
    assert!(saved == fs::read(&settings).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn damaged_settings_are_never_downgraded_or_overwritten_and_write_failure_keeps_old_mode() {
    let dir = dir("fail");
    let path = dir.join("transport.json");
    for corrupt in [
        "{",
        r#"{"mode":"https"}"#,
        r#"{"mode":"bad"}"#,
        r#"{"mode":"https","local":{"root":"x","issuer":"x","issuer_key":"x"}}"#,
    ] {
        fs::write(&path, corrupt).unwrap();
        assert!(Transport::load(&path, LaunchOptions::default()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), corrupt);
    }
    fs::remove_file(&path).unwrap();
    let mut db = PairingStore::new()
        .with_transport(Transport::load(&path, LaunchOptions::default()).unwrap());
    db.switch_mode(Mode::Https).unwrap();
    let ticket = db.issue_random_ticket(10, 100);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(db.switch_mode(Mode::Http).is_err());
    assert_eq!(db.mode(), Mode::Https);
    assert_eq!(db.current_or_issue_ticket(11, 100), ticket);
    fs::remove_dir_all(dir).unwrap();
}

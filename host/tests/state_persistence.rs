use lan_control_host::pairing::{PairingError, PairingStore};
use std::{fs, path::PathBuf};
fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lan-control-state-{}-{name}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

#[test]
fn state_unavailable_or_corrupt_does_not_trigger_a_reset() {
    let root = dir("invalid");
    let path = root.join("state.json");
    assert!(PairingStore::load_with_persistence(root.join("absent/state.json")).is_err());
    for bad in [
        r#"{"devices":["#,
        r#"{"host_secret_key_hex":"bad","devices":[],"next_token_seq":0}"#,
    ] {
        fs::write(&path, bad).unwrap();
        assert!(PairingStore::load_with_persistence(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn commits_replace_the_inode_privately_and_restrict_old_permissions_on_load() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root = dir("private");
    let path = root.join("state.json");
    let mut db = PairingStore::load_with_persistence(&path).unwrap();
    let old = fs::File::open(&path).unwrap();
    assert_eq!(old.metadata().unwrap().mode() & 0o777, 0o600);
    let t = db.issue_random_ticket(10, 60);
    db.redeem_ticket(&t.code, "alice", "Phone", 11).unwrap();
    let current = fs::metadata(&path).unwrap();
    assert_ne!(old.metadata().unwrap().ino(), current.ino());
    assert_eq!(current.mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let reloaded = PairingStore::load_with_persistence(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(reloaded.host_public_key(), db.host_public_key());
    let link = root.join("link.json");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(PairingStore::load_with_persistence(&link).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_writes_report_errors_without_committing_partial_changes() {
    let root = dir("rollback");
    let path = root.join("state.json");
    let mut db = PairingStore::load_with_persistence(&path).unwrap();
    let t = db.issue_random_ticket(10, 60);
    db.redeem_ticket(&t.code, "alice", "Phone", 11).unwrap();
    let next = db.issue_random_ticket(13, 60);
    let backup = root.join("backup.json");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        db.redeem_ticket(&next.code, "bob", "Tablet", 14),
        Err(PairingError::PersistenceFailed)
    );
    assert!(db.rename_device("alice", "New").is_err());
    assert!(db.revoke_device("alice").is_err());
    assert_eq!(db.device_label("alice").as_deref(), Some("Phone"));
    assert!(db.get_trusted_device("bob").is_none());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    fs::remove_dir(&path).unwrap();
    fs::rename(backup, &path).unwrap();
    let mut reloaded = PairingStore::load_with_persistence(&path).unwrap();
    assert_eq!(
        reloaded.redeem_ticket(&next.code, "bob", "Tablet", 15),
        Err(PairingError::InvalidOrUsedTicket)
    );
    db.redeem_ticket(&next.code, "bob", "Tablet", 15).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_encrypted_state_keeps_keys_and_revoked_ids_stay_retired_after_restart() {
    let root = dir("upgrade");
    let path = root.join("state.json");
    let old = serde_json::json!({
        "host_secret_key_hex": "01".repeat(32),
        "next_token_seq": 42,
        "devices": [{
            "device_id": "rem_old",
            "device_label": "手\u{202e}机",
            "session_token": "legacy",
            "master_key_hex": "02".repeat(32),
            "paired_at_sec": 100,
        }]
    });
    fs::write(&path, old.to_string()).unwrap();
    let mut db = PairingStore::load_with_persistence(&path).unwrap();
    assert_eq!(
        db.host_public_key(),
        lan_control_host::crypto::x25519_base(&[1; 32])
    );
    let phone = db.get_trusted_device("rem_old").unwrap();
    assert_eq!(phone.master_key_bytes(), Some([2; 32]));
    assert_eq!(phone.device_label, "手机");
    db.rename_device("rem_old", "Phone").unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("session_token") && !saved.contains("next_token_seq"));
    assert!(db.revoke_device("rem_old").unwrap());
    let mut reloaded = PairingStore::load_with_persistence(&path).unwrap();
    let ticket = reloaded.issue_random_ticket(100, 60);
    assert_eq!(
        reloaded.redeem_ticket(&ticket.code, "rem_old", "Phone", 101),
        Err(PairingError::DeviceIdUnavailable)
    );
    reloaded
        .redeem_ticket(&ticket.code, "rem_new", "Phone", 102)
        .unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_private_state_refuses_hard_link_aliases() {
    let root = dir("win-alias");
    let path = root.join("state.json");
    let link = root.join("alias.json");
    let db = PairingStore::load_with_persistence(&path).unwrap();
    fs::hard_link(&path, &link).unwrap();
    assert!(PairingStore::load_with_persistence(&link).is_err());
    fs::remove_file(link).unwrap();
    let next = PairingStore::load_with_persistence(&path).unwrap();
    assert_eq!(db.host_public_key(), next.host_public_key());
    fs::remove_dir_all(root).unwrap();
}

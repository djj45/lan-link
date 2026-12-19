use lan_control_host::file_transfer::SharedFileEntry;
use lan_control_host::pairing::PairingStore;
use lan_control_host::peer_hub::{FileShareOrigin, PeerHub};

#[tokio::test]
async fn routes_targeted_phone_to_phone_drops_and_blocks_bystander_phone_access() {
    let mut store = PairingStore::new();
    let t1 = store.current_or_issue_ticket(1_000, 600);
    let dev_a = store
        .redeem_ticket(&t1.code, "rem_phone_a", "Android · a111", 1_005)
        .expect("pair phone A");

    // Next phone gets a fresh auto-issued ticket seamlessly
    let t2 = store.current_or_issue_ticket(1_006, 600);
    assert_ne!(t1.code, t2.code);
    let dev_b = store
        .redeem_ticket(&t2.code, "rem_phone_b", "iPhone · b222", 1_010)
        .expect("pair phone B");

    assert_eq!(
        store
            .rename_device(&dev_a.device_id, "我的安卓主力机")
            .unwrap()
            .as_deref(),
        Some("我的安卓主力机")
    );
    assert_eq!(store.list_devices().len(), 2);

    let hub = PeerHub::new();
    let mut rx = hub.subscribe();

    // 1. Phone A sends a private photo specifically to Phone B
    let private_photo = SharedFileEntry {
        name: "Photo_Private.jpg".to_string(),
        size_bytes: 204_800,
        modified_sec: 1_020,
    };
    hub.record_and_announce_file(
        private_photo.clone(),
        FileShareOrigin {
            from_device_id: dev_a.device_id.clone(),
            from_label: "我的安卓主力机".to_string(),
            target_device_id: Some(dev_b.device_id.clone()),
            target_label: Some(dev_b.device_label.clone()),
        },
    )
    .unwrap();

    let ev = rx.recv().await.expect("receive peer drop event");
    assert!(
        !ev.should_deliver_to("rem_phone_a"),
        "no self-echo to sender"
    );
    assert!(
        ev.should_deliver_to("rem_phone_b"),
        "target phone B receives toast"
    );
    assert!(
        !ev.should_deliver_to("rem_phone_c"),
        "bystander phone C must NOT receive private toast"
    );

    // Download & list authorization enforces private target boundary
    assert!(hub.can_device_access_file("Photo_Private.jpg", "rem_phone_a"));
    assert!(hub.can_device_access_file("Photo_Private.jpg", "rem_phone_b"));
    assert!(!hub.can_device_access_file("Photo_Private.jpg", "rem_phone_c"));

    // 2. Host-only upload ("host") stays on Mac without spamming phone toasts or phone file lists
    let host_only = SharedFileEntry {
        name: "MacBackup.zip".to_string(),
        size_bytes: 999,
        modified_sec: 1_025,
    };
    hub.record_and_announce_file(
        host_only.clone(),
        FileShareOrigin {
            from_device_id: dev_a.device_id.clone(),
            from_label: "我的安卓主力机".to_string(),
            target_device_id: Some("host".to_string()),
            target_label: Some("💻 电脑端".to_string()),
        },
    )
    .unwrap();
    assert!(hub.can_device_access_file("MacBackup.zip", "rem_phone_a"));
    assert!(!hub.can_device_access_file("MacBackup.zip", "rem_phone_b"));

    let visible_to_c = hub.annotate_files_for_device(vec![private_photo, host_only], "rem_phone_c");
    assert!(visible_to_c.is_empty());

    // 3. Direct text drop targeted to Phone B
    hub.send_peer_text(
        dev_a.device_id,
        "我的安卓主力机".to_string(),
        Some(dev_b.device_id),
        "https://lan.local/test".to_string(),
    );
    let text_ev = rx.recv().await.expect("receive text drop");
    assert!(text_ev.should_deliver_to("rem_phone_b"));
    assert!(!text_ev.should_deliver_to("rem_phone_c"));
}

#[tokio::test]
async fn file_permissions_survive_restart_and_unknown_or_replaced_files_are_private() {
    use lan_control_host::file_transfer::FileTransferStore;
    let dir = std::env::temp_dir().join(format!("lan-acl-{}", std::process::id()));
    let files = FileTransferStore::new(&dir);
    let hub = PeerHub::with_directory(&dir);
    for target in ["bob", "host", "all"] {
        let data = futures_util::stream::iter([Ok::<_, &'static str>(b"sample".as_slice())]);
        let file = files
            .save_stream(&format!("{target}.txt"), data)
            .await
            .unwrap();
        hub.record_and_announce_file(
            file,
            FileShareOrigin {
                from_device_id: "alice".into(),
                from_label: "Alice".into(),
                target_device_id: Some(target.into()),
                target_label: None,
            },
        )
        .unwrap();
    }
    drop(hub);
    std::fs::write(dir.join("legacy.txt"), b"no known origin").unwrap();
    let hub = PeerHub::with_directory(&dir);
    let entries = files.list_files().await.unwrap();
    assert_eq!(entries.len(), 4);
    for (id, count) in [("alice", 3), ("bob", 2), ("carol", 1)] {
        let listed = hub.annotate_files_for_device(entries.clone(), id);
        assert_eq!(listed.len(), count);
        for entry in &entries {
            assert_eq!(
                hub.can_device_access_file(&entry.name, id),
                listed.iter().any(|f| f.name == entry.name)
            );
        }
    }
    assert!(hub.can_device_access_file("bob.txt", "bob"));
    assert!(!hub.can_device_access_file("host.txt", "bob"));
    assert!(!hub.can_device_access_file("legacy.txt", "alice"));
    assert!(hub.can_device_access_file("all.txt", "carol"));
    std::fs::rename(dir.join("legacy.txt"), dir.join("all.txt")).unwrap();
    assert!(!hub.can_device_access_file("all.txt", "carol"));
    std::fs::write(dir.join(".lan-control-shares.json"), b"invalid").unwrap();
    let broken = PeerHub::with_directory(&dir);
    assert!(broken
        .annotate_files_for_device(entries, "alice")
        .is_empty());
    assert!(!broken.can_device_access_file("bob.txt", "bob"));
    let mut events = broken.subscribe();
    let denied = broken.record_and_announce_file(
        SharedFileEntry {
            name: "bob.txt".into(),
            size_bytes: 6,
            modified_sec: 1,
        },
        FileShareOrigin {
            from_device_id: "host".into(),
            from_label: "Host".into(),
            target_device_id: None,
            target_label: None,
        },
    );
    assert!(denied.is_err());
    assert!(events.try_recv().is_err());
    assert_eq!(
        std::fs::read(dir.join(".lan-control-shares.json")).unwrap(),
        b"invalid"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_missing_pairing_store_cannot_reassign_existing_file_grants() {
    use lan_control_host::{
        capabilities::CapabilityRegistry,
        file_transfer::FileTransferStore,
        os_input::OsInputSink,
        pairing::{PairingError, PairingStore},
        screen_stream::ScreenStreamManager,
        server::AppState,
    };
    use std::sync::{Arc, Mutex};
    let dir = std::env::temp_dir().join(format!("lan-orphans-{}", std::process::id()));
    let files = FileTransferStore::new(&dir);
    let data = futures_util::stream::iter([Ok::<_, &str>(b"fixture".as_slice())]);
    let entry = files.save_stream("private.txt", data).await.unwrap();
    PeerHub::with_directory(&dir)
        .record_and_announce_file(
            entry,
            FileShareOrigin {
                from_device_id: "alice".into(),
                from_label: "Alice".into(),
                target_device_id: Some("bob".into()),
                target_label: Some("Bob".into()),
            },
        )
        .unwrap();

    let app = AppState::with_port_screen_and_files(
        PairingStore::new(),
        CapabilityRegistry::with_defaults(),
        Box::new(OsInputSink::new()),
        Arc::new(ScreenStreamManager::new_headless_for_test(Arc::new(
            Mutex::new(None),
        ))),
        files,
        9845,
    );
    let mut db = app.pairing.lock().unwrap();
    let ticket = db.issue_random_ticket(100, 60);
    for id in ["alice", "bob"] {
        assert_eq!(
            db.redeem_ticket(&ticket.code, id, "New", 101),
            Err(PairingError::DeviceIdUnavailable)
        );
    }
    db.redeem_ticket(&ticket.code, "carol", "New", 101).unwrap();
    assert!(!app.peers.can_device_access_file("private.txt", "carol"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_replacement_preserving_the_length_and_timestamp_does_not_inherit_a_grant() {
    use lan_control_host::file_transfer::FileTransferStore;
    let dir = std::env::temp_dir().join(format!("lan-object-{}", std::process::id()));
    let files = FileTransferStore::new(&dir);
    let hub = PeerHub::with_directory(&dir);
    let data = futures_util::stream::iter([Ok::<_, &str>(b"first".as_slice())]);
    let original = files.save_stream("pic.txt", data).await.unwrap();
    hub.record_and_announce_file(
        original,
        FileShareOrigin {
            from_device_id: "a".into(),
            from_label: "Phone".into(),
            target_device_id: Some("b".into()),
            target_label: None,
        },
    )
    .unwrap();
    let path = dir.join("pic.txt");
    assert!(hub.can_device_access_file("pic.txt", "b"));
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::rename(&path, dir.join("previous.txt")).unwrap();
    std::fs::write(&path, b"other").unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert!(!hub.can_device_access_file("pic.txt", "b"));
    std::fs::remove_dir_all(dir).unwrap();
}

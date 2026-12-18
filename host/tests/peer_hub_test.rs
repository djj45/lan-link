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
        store.rename_device(&dev_a.device_id, "我的安卓主力机").as_deref(),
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
    );

    let ev = rx.recv().await.expect("receive peer drop event");
    assert!(!ev.should_deliver_to("rem_phone_a"), "no self-echo to sender");
    assert!(ev.should_deliver_to("rem_phone_b"), "target phone B receives toast");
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
    );
    assert!(hub.can_device_access_file("MacBackup.zip", "rem_phone_a"));
    assert!(!hub.can_device_access_file("MacBackup.zip", "rem_phone_b"));

    let visible_to_c =
        hub.annotate_files_for_device(vec![private_photo, host_only], "rem_phone_c");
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

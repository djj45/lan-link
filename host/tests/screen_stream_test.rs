use std::sync::{Arc, Mutex};

use lan_control_host::screen_stream::{
    ScreenQualityPreset, ScreenStreamConfig, ScreenStreamManager, SCREEN_FRAME_HEADER_LEN,
    SCREEN_FRAME_OPCODE,
};

#[test]
fn encodes_binary_screen_frames_and_manages_refcounted_subscriptions() {
    let rect = Arc::new(Mutex::new(None));
    let mgr = ScreenStreamManager::new_headless_for_test(rect.clone());
    assert_eq!(mgr.subscriber_count(), 0);

    let mut rx1 = mgr.subscribe(ScreenStreamConfig {
        display_index: 0,
        preset: ScreenQualityPreset::Native,
    });
    assert_eq!(ScreenQualityPreset::Native.params(), (0, 30, 0.92));
    let _rx2 = mgr.subscribe(ScreenStreamConfig {
        display_index: 0,
        preset: ScreenQualityPreset::Hd,
    });
    assert_eq!(mgr.subscriber_count(), 2);

    mgr.inject_test_frame(&[0xff, 0xd8, 0xaa, 0xff, 0xd9], 1280, 800);

    let frame = rx1
        .borrow_and_update()
        .clone()
        .expect("frame should be published");
    assert_eq!(frame.seq, 1);
    assert_eq!(frame.pixel_width, 1280);
    assert_eq!(frame.pixel_height, 800);
    assert_eq!(frame.wire_bytes[0], SCREEN_FRAME_OPCODE);
    assert_eq!(frame.wire_bytes.len(), SCREEN_FRAME_HEADER_LEN + 5);

    let stored_rect = rect.lock().unwrap().expect("display rect updated");
    assert_eq!(stored_rect.width, 1280.0);
    assert_eq!(stored_rect.height, 800.0);

    mgr.unsubscribe();
    assert_eq!(mgr.subscriber_count(), 1);
    mgr.unsubscribe();
    assert_eq!(mgr.subscriber_count(), 0);
    assert!(
        rx1.borrow().is_none(),
        "last unsubscribe clears cached frame buffer"
    );
}

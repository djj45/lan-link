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
        ..Default::default()
    });
    assert_eq!(ScreenQualityPreset::Native.params(), (0, 30, 0.92));
    let _rx2 = mgr.subscribe(ScreenStreamConfig {
        display_index: 0,
        preset: ScreenQualityPreset::Hd,
        ..Default::default()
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

#[test]
fn changing_the_viewport_on_the_same_display_keeps_the_last_frame_available() {
    let rect = Arc::new(Mutex::new(None));
    let mgr = ScreenStreamManager::new_headless_for_test(rect.clone());
    let mut rx = mgr.subscribe(ScreenStreamConfig::default());
    mgr.inject_test_frame(&[1, 2, 3], 2880, 1620);
    rx.borrow_and_update();
    mgr.reconfigure_with_viewport(
        ScreenStreamConfig::default(),
        Some(lan_control_host::screen_stream::TargetViewport {
            width: 3840,
            height: 2160,
            stretch: false,
        }),
    );
    assert!(!rx.has_changed().unwrap());
    assert_eq!(rx.borrow().as_ref().unwrap().pixel_width, 2880);
    assert!(rect.lock().unwrap().is_some());
    mgr.unsubscribe();
    assert!(rx.borrow().is_none());
}

#[test]
fn switching_displays_and_ending_the_stream_discard_pixels_and_input_bounds() {
    let rect = Arc::new(Mutex::new(None));
    let mgr = ScreenStreamManager::new_headless_for_test(rect.clone());
    let rx = mgr.subscribe(ScreenStreamConfig::default());
    mgr.inject_test_frame(&[1, 2, 3], 1920, 1080);
    mgr.reconfigure(ScreenStreamConfig {
        display_index: 1,
        ..Default::default()
    });
    assert!(rx.borrow().is_none());
    assert!(rect.lock().unwrap().is_none());
    mgr.inject_test_frame(&[4, 5, 6], 900, 1440);
    mgr.unsubscribe();
    assert!(rect.lock().unwrap().is_none());
}

#[test]
fn scales_windows_displays_without_upscaling_or_overflow() {
    use ScreenQualityPreset::*;
    assert_eq!(Eco.output_size(3840, 2160), Some((1280, 720)));
    assert_eq!(Balanced.output_size(1080, 1920), Some((1080, 1920)));
    assert_eq!(Hd.output_size(5120, 2880), Some((2560, 1440)));
    assert_eq!(Native.output_size(7680, 4320), Some((4096, 2304)));
    assert_eq!(Native.output_size(4320, 7680), Some((2304, 4096)));
    assert_eq!(Native.output_size(0, 1080), None);
    assert_eq!(Native.output_size(1920, -1), None);

    // Exact 1:1 physical viewport delivery for 2800x1840 tablet viewing a 3840x2160 4K desktop:
    use lan_control_host::screen_stream::TargetViewport;
    let fit_vp = Some(TargetViewport {
        width: 2800,
        height: 1840,
        stretch: false,
    });
    assert_eq!(
        Native.output_size_for_viewport(3840, 2160, fit_vp, 1),
        Some((2800, 1575))
    );
    let cover = Some(TargetViewport {
        width: 3271,
        height: 2150,
        stretch: false,
    });
    assert_eq!(
        Native.output_size_for_viewport(3840, 2160, cover, 1),
        Some((3271, 1840))
    );
    let stretch_vp = Some(TargetViewport {
        width: 2800,
        height: 1840,
        stretch: true,
    });
    assert_eq!(
        Native.output_size_for_viewport(3840, 2160, stretch_vp, 1),
        Some((2800, 1840))
    );
    // Multi-subscriber sessions or smaller 1080p monitors never upscale or distort:
    assert_eq!(
        Native.output_size_for_viewport(3840, 2160, stretch_vp, 2),
        Some((3840, 2160))
    );
    assert_eq!(
        Native.output_size_for_viewport(1920, 1080, stretch_vp, 1),
        Some((1920, 1080))
    );
}

#[test]
fn desktop_screen_modes_are_negotiated_without_changing_mobile_defaults() {
    use lan_control_host::screen_stream::DesktopStream;
    let mut args = std::collections::BTreeMap::from([
        ("flow".to_owned(), "ack".to_owned()),
        ("vw".to_owned(), "2880".to_owned()),
        ("vh".to_owned(), "1806".to_owned()),
    ]);
    let (cfg, vp, ack) = ScreenStreamConfig::from_subscribe_args(&args);
    assert!(ack);
    assert_eq!(cfg.desktop, DesktopStream::Shared);
    assert!(cfg.draw_cursor);
    assert_eq!(
        cfg.preset.output_size_for_viewport(3840, 2160, vp, 1),
        Some((2880, 1620))
    );
    let mode = |a: &std::collections::BTreeMap<String, String>| {
        ScreenStreamConfig::from_subscribe_args(a).0.desktop
    };
    let mut touch = args.clone();
    touch.insert("still".into(), "png".into());
    touch.insert("regions".into(), "png".into());
    assert_eq!(mode(&touch), DesktopStream::Regions);
    assert!(
        ScreenStreamConfig::from_subscribe_args(&touch)
            .0
            .draw_cursor
    );
    touch.insert("motion".into(), "1080".into());
    assert_eq!(mode(&touch), DesktopStream::Adaptive);
    touch.remove("motion");
    touch.remove("flow");
    assert_eq!(mode(&touch), DesktopStream::Text);

    args.insert("cursor".into(), "local".into());
    assert!(!ScreenStreamConfig::from_subscribe_args(&args).0.draw_cursor);
    assert_eq!(mode(&args), DesktopStream::Shared);
    args.insert("still".into(), "png".into());
    assert_eq!(mode(&args), DesktopStream::Text);
    args.insert("regions".into(), "png".into());
    assert_eq!(mode(&args), DesktopStream::Regions);
    args.remove("flow");
    assert_eq!(mode(&args), DesktopStream::Text);
    args.insert("flow".into(), "ack".into());
    args.insert("motion".into(), "1080".into());
    assert_eq!(mode(&args), DesktopStream::Adaptive);
    args.insert("preset".into(), "eco".into());
    assert_eq!(mode(&args), DesktopStream::Shared);
    let mgr = ScreenStreamManager::new_headless_for_test(Arc::new(Mutex::new(None)));
    let rx = mgr.subscribe(cfg);
    mgr.inject_test_frame(b"\x89PNG\r\n\x1a\n", 2880, 1620);
    assert_eq!(rx.borrow().as_ref().unwrap().wire_bytes[3], 1);
    mgr.unsubscribe();
}

#[cfg(windows)]
#[test]
fn windows_bgra_frame_uses_the_existing_jpeg_wire_protocol_without_a_live_desktop() {
    use lan_control_host::screen_stream::{LogicalDisplayRect, ScreenFrame};
    let rect = LogicalDisplayRect {
        x: -32.,
        y: 0.,
        width: 32.,
        height: 24.,
    };
    let pixels = [0u8, 128, 255, 0].repeat(32 * 24);
    let encode = |data: &[u8]| {
        ScreenFrame::from_windows_bgra(
            23,
            (1, 2),
            rect,
            (32, 24),
            ScreenQualityPreset::Balanced,
            data,
        )
    };
    let frame = encode(&pixels).unwrap();
    assert_eq!(frame.logical_rect, rect);
    assert_eq!(
        &frame.wire_bytes[..12],
        &[16, 1, 2, 0, 0, 32, 0, 24, 0, 0, 0, 23]
    );
    assert_eq!(&frame.wire_bytes[12..14], &[255, 216]);
    assert!(frame.wire_bytes.ends_with(&[255, 217]));
    assert!(encode(&pixels[4..]).is_none());
}

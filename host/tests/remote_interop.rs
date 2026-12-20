//! Exercise the compiled Remote against a headless Host before and after restart.
mod support;
use lan_control_host::{
    capabilities::CapabilityRegistry,
    file_transfer::FileTransferStore,
    net_discovery::NicCandidate,
    pairing::PairingStore,
    screen_stream::ScreenStreamManager,
    server::{build_router, serve, AppState},
    transport::Transport,
};
use std::{
    fs,
    process::Command,
    sync::{Arc, Mutex},
};
use support::SharedRecordingSink;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_pairs_transfers_and_resumes_saved_session_after_host_restart() {
    exercise_remote("remote.mjs", &["pair", "resume"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn https_and_wss_verify_the_same_local_root_and_resume_after_restart() {
    exercise_remote("https.mjs", &["pair", "resume"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Playwright and Chromium on the test machine only"]
async fn chromium_checks_zero_install_pairing_over_plain_http() {
    exercise_remote("browser.cjs", &["browser"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright and Chromium on the test machine only"]
async fn tablet_long_press_and_drag_reach_the_host_once_without_accidental_clicks() {
    let events = exercise_screen("tablet", "--frame").await;
    assert_tablet_events(events);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn desktop_fullscreen_cursor_and_diagnostic_export() {
    let events = exercise_screen("desktop", "--png").await;
    for expected in [
        "absolute:0.250,0.500",
        "absolute:0.500,1.000",
        "tap:0.750,0.500:Right:1",
        "drag:Start:0.250,0.500",
        "absolute:0.375,0.500",
        "drag:End:0.500,0.500",
    ] {
        // An odd-height viewport has a half-pixel midpoint. WebKit truncates
        // the input event there. The actual bottom edge must still be 1.000.
        let truncated = expected.replace(",0.500", ",0.499");
        assert!(
            events.iter().any(|e| e == expected || e == &truncated),
            "{expected} in {events:?}"
        );
    }
    assert!(!events.iter().any(|e| e.starts_with("move:")), "{events:?}");
    let scrolls: Vec<_> = events.iter().filter(|s| s.starts_with("scroll:")).collect();
    assert_eq!(scrolls, ["scroll:0,-48"], "{events:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn native_keyboard_only_reaches_the_paired_focused_screen() {
    let events: Vec<_> = exercise_screen("native_keyboard", "--frame")
        .await
        .into_iter()
        .filter(|e| e.starts_with("ime:") || e.starts_with("combo:"))
        .collect();
    let mut expected = Vec::new();
    for first in ["ime:m", "ime:t"] {
        expected.extend([
            first,
            "ime:中文🙂",
            if cfg!(windows) {
                "combo:[ctrl]+c"
            } else {
                "combo:[meta]+c"
            },
            if cfg!(windows) {
                "combo:[ctrl]+v"
            } else {
                "combo:[meta]+v"
            },
            "combo:[ctrl+shift]+z",
            "combo:[shift]+Tab",
            "combo:[]+Return",
            "combo:[]+Backspace",
            "combo:[]+ArrowRight",
            "combo:[]+ArrowRight",
            "ime:测",
            "combo:[]+Backspace",
            "combo:[ctrl]+v",
            "combo:[]+Tab",
        ]);
    }
    assert_eq!(events, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn safari_worker_regions_fallback_and_encrypted_diagnostics() {
    exercise_screen("safari", "--regions").await;
    if std::env::var_os("LAN_CONTROL_FRAME_BENCH").is_some() {
        exercise_screen("frame_bench", "--bench").await;
    }
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn safari_worker_overlaps_large_indexed_frames() {
    exercise_screen("frame_bench", "--indexed").await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn zoom_keeps_native_strokes_and_pointer_coordinates_while_panning() {
    let events = exercise_screen("zoom", "--zoom").await;
    for event in ["absolute:0.250,0.500", "tap:0.250,0.500:Right:1"] {
        assert!(events.iter().any(|s| s == event), "{event} in {events:?}");
    }
    assert!(
        !events.iter().any(|s| s.starts_with("scroll:")),
        "{events:?}"
    );
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn matepad_desktop_mode_workers_zoom_and_keyboard_fit() {
    let events = exercise_screen("matepad", "--frame").await;
    assert!(
        !events
            .iter()
            .any(|e| e.starts_with("ime:") || e.starts_with("combo:")),
        "{events:?}"
    );
}

#[cfg(windows)]
fn synthetic_desktop(png: &[u8]) -> Vec<u8> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut data).unwrap();
    assert_eq!((info.width, info.height), (2800, 1575));
    assert!(matches!(
        info.color_type,
        png::ColorType::Rgba | png::ColorType::Rgb
    ));
    data[..info.buffer_size()]
        .chunks_exact(info.color_type.samples())
        .flat_map(|p| [p[2], p[1], p[0], 255])
        .collect()
}

fn screen_fixture(format: &str) -> Vec<u8> {
    #[cfg(windows)]
    if format == "--indexed" {
        let mut bytes = Vec::new();
        let mut png = png::Encoder::new(&mut bytes, 2800, 1575);
        png.set_color(png::ColorType::Indexed);
        png.set_palette([246, 247, 250, 32, 52, 86].as_slice());
        let mut writer = png.write_header().unwrap();
        let pixels: Vec<u8> = (0..2800 * 1575).map(|i| u8::from(i % 32 == 0)).collect();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        return bytes;
    }
    let image = Command::new("node")
        .args(["../web/tests/support/tablet.cjs", format])
        .output()
        .unwrap();
    assert!(
        image.status.success(),
        "{}",
        String::from_utf8_lossy(&image.stderr)
    );
    image.stdout
}

async fn exercise_screen(script: &str, format: &str) -> Vec<String> {
    let image = screen_fixture(format);
    let mut samples = Vec::new();
    if format == "--regions" {
        let mut bytes = image.as_slice();
        while !bytes.is_empty() {
            let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
            samples.push(bytes[4..4 + len].to_vec());
            bytes = &bytes[4 + len..];
        }
        assert_eq!(samples.len(), 4);
        assert!(samples.iter().all(|p| p.starts_with(b"\x89PNG\r\n\x1a\n")));
    } else {
        assert!(
            image.starts_with(if matches!(format, "--png" | "--zoom" | "--indexed") {
                &[0x89, 0x50]
            } else {
                &[0xff, 0xd8]
            })
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sink = SharedRecordingSink::default();
    let screen = Arc::new(ScreenStreamManager::new_headless_for_test(Arc::new(
        Mutex::new(None),
    )));
    let dir =
        std::env::temp_dir().join(format!("lan-tablet-{}-{}", std::process::id(), addr.port()));
    fs::create_dir(&dir).unwrap();
    let state = AppState::with_port_screen_and_files(
        PairingStore::new()
            .with_lan_discovery(|| vec![NicCandidate::new("tablet", [172, 20, 10, 2].into())]),
        CapabilityRegistry::with_defaults(),
        Box::new(sink.clone()),
        screen.clone(),
        FileTransferStore::new(dir.clone()),
        addr.port(),
    );
    let server = tokio::spawn(serve(listener, state));
    #[cfg(windows)]
    let desktop = match (script, format) {
        (_, "--zoom") => Some(synthetic_desktop(&image)),
        // Full JPEGs during motion, real Windows crop encoding after a pinch.
        ("matepad", _) => Some(synthetic_desktop(&screen_fixture("--zoom"))),
        _ => None,
    };
    let period = match format {
        _ if script == "matepad" => 100,
        "--bench" | "--indexed" => 16,
        "--regions" => 220,
        _ => 300,
    };
    let frames = tokio::spawn(async move {
        let mut idx = 0;
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(period));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if screen.subscriber_count() > 0 {
                #[cfg(windows)]
                if let Some(bgra) = &desktop {
                    screen.inject_test_desktop(&image, bgra, 2800, 1575);
                    continue;
                }
                if samples.is_empty() {
                    screen.inject_test_frame(&image, 2800, 1575);
                } else {
                    screen.inject_test_update(
                        &samples[idx],
                        2800,
                        1575,
                        Some(([1380, 768, 40, 40], &samples[idx + 1])),
                    );
                    idx = 2 - idx;
                }
            }
        }
    });
    let result = Command::new("node")
        .arg(format!("../web/tests/support/{script}.cjs"))
        .arg(format!("http://{addr}"))
        .arg(format)
        .output()
        .unwrap();
    frames.abort();
    server.abort();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    if format == "--bench" {
        println!("{}", String::from_utf8_lossy(&result.stdout));
    }
    sink.snapshot()
}

fn assert_tablet_events(events: Vec<String>) {
    assert_eq!(
        events,
        [
            "drag:Start:0.250,0.500",
            "drag:Move:0.300,0.500",
            "drag:Move:0.500,0.500",
            "drag:End:0.500,0.500",
            "tap:0.250,0.500:Right:1",
            "tap:0.750,0.500:Left:1",
            if cfg!(windows) {
                "tap:0.750,0.500:Left:1"
            } else {
                "tap:0.750,0.500:Left:2"
            },
            "drag:Start:0.250,0.500",
            "drag:Move:0.500,0.500",
            "drag:End:0.500,0.500",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright and Chromium on the test machine only"]
async fn direct_join_opens_the_approved_remote_in_a_browser() {
    let mut hosts = Vec::new();
    let mut test = Command::new("node");
    test.arg("../web/tests/support/lan_join.cjs");
    for _ in 0..2 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut state = AppState::new(
            PairingStore::new()
                .with_lan_discovery(|| vec![NicCandidate::new("test", [192, 168, 8, 40].into())]),
            CapabilityRegistry::with_defaults(),
            Box::new(SharedRecordingSink::default()),
        );
        Arc::get_mut(&mut state).unwrap().port = addr.port();
        let dir = state.files.root_dir().to_owned();
        hosts.push((tokio::spawn(serve(listener, state)), dir));
        test.arg(format!("http://{addr}"));
    }
    let result = test.output().unwrap();
    for (task, dir) in hosts {
        task.abort();
        if dir.exists() {
            fs::remove_dir_all(dir).unwrap();
        }
    }
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright and Chromium on the test machine only"]
async fn switching_between_two_computers_keeps_credentials_and_input_separate() {
    let mut hosts = Vec::new();
    let mut test = Command::new("node");
    test.arg("../web/tests/support/computers.cjs");
    for index in 0..2 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let lan: fn() -> Vec<NicCandidate> = match index {
            0 => || vec![NicCandidate::new("wifi", [172, 20, 10, 2].into())],
            _ => || vec![NicCandidate::new("wifi", [172, 20, 10, 3].into())],
        };
        let sink = SharedRecordingSink::default();
        let dir = std::env::temp_dir().join(format!("lan-multi-{}-{index}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let state = AppState::with_port_screen_and_files(
            PairingStore::new().with_lan_discovery(lan),
            CapabilityRegistry::with_defaults(),
            Box::new(sink.clone()),
            Arc::new(ScreenStreamManager::new_headless_for_test(Arc::new(
                Mutex::new(None),
            ))),
            FileTransferStore::new(dir.clone()),
            addr.port(),
        );
        hosts.push((tokio::spawn(serve(listener, state)), sink, dir));
        test.arg(format!("http://{addr}"));
    }
    let result = test.output().unwrap();
    for (task, _, dir) in &hosts {
        task.abort();
        fs::remove_dir_all(dir).unwrap();
    }
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        hosts[0].1.snapshot(),
        [
            "click:Left",
            "click:Left",
            "button:Left:true",
            "button:Left:false",
            "click:Right",
            "click:Middle",
            "scroll:0,-48",
            if cfg!(windows) {
                "combo:[ctrl]+c"
            } else {
                "combo:[meta]+c"
            },
            "ime:电脑间输入",
            "combo:[]+Return"
        ]
    );
    assert_eq!(hosts[1].1.snapshot(), ["click:Right"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "needs Playwright on the test machine only"]
async fn pasted_images_require_confirmation_and_copy_after_transfer() {
    exercise_remote("image_paste.cjs", &["paste"]).await;
}

async fn exercise_remote(script: &str, phases: &[&str]) {
    let dir = std::env::temp_dir().join(format!("lan-remote-{}-{script}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for phase in phases {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = SharedRecordingSink::default();
        let state = AppState::with_port_screen_and_files(
            PairingStore::load_with_persistence(dir.join("state.json"))
                .unwrap()
                .with_lan_discovery(|| {
                    vec![
                        NicCandidate::new("wired", [192, 168, 1, 90].into()),
                        NicCandidate::new("wifi", [172, 20, 10, 2].into()),
                    ]
                })
                .with_transport(Transport::load(dir.join("tls.json"), Default::default()).unwrap()),
            CapabilityRegistry::with_defaults(),
            Box::new(sink.clone()),
            Arc::new(ScreenStreamManager::new_headless_for_test(Arc::new(
                Mutex::new(None),
            ))),
            FileTransferStore::new(dir.join("files")),
            addr.port(),
        );
        let task = tokio::spawn(serve(listener, state));
        let result = Command::new("node")
            .env(
                "LAN_CONTROL_TEST_DIST",
                std::path::Path::new(env!("OUT_DIR")).join("remote"),
            )
            .arg(format!("../web/tests/support/{script}"))
            .arg(format!("http://{addr}"))
            .arg(phase)
            .arg(dir.join("test-sessions.json"))
            .output()
            .unwrap();
        task.abort();
        assert!(
            result.status.success(),
            "Remote {phase}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(sink.snapshot().is_empty());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn browser_crypto_is_served_by_the_host_for_offline_pairing() {
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;
    let app = build_router(AppState::new(
        PairingStore::new(),
        CapabilityRegistry::with_defaults(),
        Box::new(SharedRecordingSink::default()),
    ));
    for (name, mime) in [
        ("lan_crypto.js", "application/javascript"),
        ("lan_crypto_bg.wasm", "application/wasm"),
        ("lan_crypto_simd.wasm", "application/wasm"),
        ("LICENSES.txt", "text/plain"),
    ] {
        let req = Request::get(format!("/vendor/lan-crypto/{name}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with(mime));
        let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        assert!(body.as_ref() == fs::read(format!("../web/vendor/lan-crypto/{name}")).unwrap());
    }
}

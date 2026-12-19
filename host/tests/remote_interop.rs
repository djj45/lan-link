//! Exercise the compiled Remote against a headless Host before and after restart.
mod support;
use lan_control_host::{
    capabilities::CapabilityRegistry,
    file_transfer::FileTransferStore,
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
        ("LICENSES.txt", "text/plain"),
    ] {
        let req = Request::get(format!("/vendor/lan-crypto/{name}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with(mime));
        let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        assert!(body.as_ref() == fs::read(format!("../web/vendor/lan-crypto/{name}")).unwrap());
    }
}

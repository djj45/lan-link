use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use lan_control_host::capabilities::{
    CapabilityRegistry, InputSink, MouseButton, PointerFrame, PointerOp, SystemAction,
};
use lan_control_host::pairing::PairingStore;
use lan_control_host::server::{build_router, AppState};

#[derive(Clone, Default)]
struct SharedRecordingSink {
    events: Arc<Mutex<Vec<String>>>,
}

impl SharedRecordingSink {
    fn snapshot(&self) -> Vec<String> {
        self.events.lock().expect("events lock").clone()
    }
}

impl InputSink for SharedRecordingSink {
    fn move_pointer_rel(&mut self, dx: i32, dy: i32) {
        self.events.lock().unwrap().push(format!("move:{dx},{dy}"));
    }
    fn scroll_rel(&mut self, dx: i32, dy: i32) {
        self.events
            .lock()
            .unwrap()
            .push(format!("scroll:{dx},{dy}"));
    }
    fn mouse_click(&mut self, button: MouseButton) {
        self.events
            .lock()
            .unwrap()
            .push(format!("click:{button:?}"));
    }
    fn set_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        self.events
            .lock()
            .unwrap()
            .push(format!("button:{button:?}:{pressed}"));
    }
    fn insert_unicode_text(&mut self, text: &str) {
        self.events.lock().unwrap().push(format!("ime:{text}"));
    }
    fn press_key_combo(&mut self, modifiers: &[String], key: &str) {
        self.events
            .lock()
            .unwrap()
            .push(format!("combo:[{}]+{key}", modifiers.join("+")));
    }
    fn trigger_system_action(&mut self, action: SystemAction) {
        self.events.lock().unwrap().push(format!("sys:{action:?}"));
    }
}

async fn raw_http_request(addr: std::net::SocketAddr, raw_req: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream
        .write_all(raw_req.as_bytes())
        .await
        .expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("HTTP header separator");
    let status_line = head.lines().next().expect("status line");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric code");
    (code, body.to_string())
}

#[tokio::test]
async fn pairs_via_ticket_and_streams_dual_channel_ws_control_until_revoked() {
    let mut pairing = PairingStore::new();
    pairing.issue_ticket("tkt_slice1_demo", 1_000, 9_999_999_999);

    let recorder = SharedRecordingSink::default();
    let state = AppState::new(
        pairing,
        CapabilityRegistry::with_defaults(),
        Box::new(recorder.clone()),
    );
    let app = build_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("serve");
    });

    // 1. Serves embedded zero-install PWA index, compiled JS assets, and loopback /host console
    let (host_status, host_html) = raw_http_request(
        addr,
        "GET /host HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(host_status, 200);
    assert!(host_html.contains("LAN Control 电脑端控制台"));
    let (index_status, index_html) = raw_http_request(
        addr,
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(index_status, 200);
    assert!(index_html.contains("无线触控板"));

    let (js_status, js_body) = raw_http_request(
        addr,
        "GET /assets/app.js HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(js_status, 200);
    assert!(js_body.contains("LanControlApp"));

    // 2. Unauthenticated WebSocket connection is rejected
    let unauth_ws =
        tokio_tungstenite::connect_async(format!("ws://{addr}/ws?token=forged")).await;
    assert!(unauth_ws.is_err(), "forged token must be rejected");

    // 3. Redeem single-use Pairing Ticket
    let pair_json = r#"{"ticket":"tkt_slice1_demo","deviceId":"iphone-16","deviceLabel":"iPhone Safari"}"#;
    let pair_req = format!(
        "POST /api/pair HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        pair_json.len(),
        pair_json
    );
    let (pair_status, pair_body) = raw_http_request(addr, &pair_req).await;
    assert_eq!(pair_status, 200);
    let parsed: serde_json::Value = serde_json::from_str(&pair_body).expect("pair json");
    let token = parsed["sessionToken"].as_str().expect("sessionToken");

    // Replay of the same ticket must fail with 401
    let (replay_status, _) = raw_http_request(addr, &pair_req).await;
    assert_eq!(replay_status, 401);

    // 4. Open authenticated Dual-Channel WebSocket Control Session
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws?token={token}"))
        .await
        .expect("ws connect");

    // Fast binary path: 9-byte PointerFrame
    let frame = PointerFrame {
        op: PointerOp::Move,
        dx: 24,
        dy: -11,
        dt_ms: 8,
    }
    .encode();
    ws.send(WsMessage::Binary(frame.to_vec().into()))
        .await
        .expect("send binary frame");

    // Structured JSON Command path: Chinese IME commit
    let cmd = serde_json::json!({
        "id": "c1",
        "cap": "keyboard",
        "action": "ime_commit",
        "args": { "text": "洗澡回来就能用" }
    })
    .to_string();
    ws.send(WsMessage::Text(cmd.into()))
        .await
        .expect("send json command");

    // Connection open pushes initial online peers roster, followed by CommandAck for c1
    let mut got_ack = false;
    for _ in 0..3 {
        let msg = ws.next().await.expect("ws frame").expect("ws ok");
        if let WsMessage::Text(txt) = msg {
            let v: serde_json::Value = serde_json::from_str(&txt).expect("json");
            if v["id"] == "c1" {
                assert_eq!(v["ok"], true);
                got_ack = true;
                break;
            }
        }
    }
    assert!(got_ack, "expected ack for c1");

    assert_eq!(
        recorder.snapshot(),
        vec!["move:24,-11", "ime:洗澡回来就能用"]
    );

    // 5. Revoking the device immediately terminates subsequent messages on live session
    {
        let mut store = state.pairing.lock().unwrap();
        assert!(store.revoke_device("iphone-16"));
    }
    ws.send(WsMessage::Text(
        r#"{"id":"c2","cap":"deck","action":"lock_screen"}"#.into(),
    ))
    .await
    .expect("send after revoke");
    let close_or_end = ws.next().await;
    if let Some(Ok(msg)) = close_or_end {
        assert!(matches!(msg, WsMessage::Close(_)));
    }
    // Revoked command must NOT have executed
    assert_eq!(recorder.snapshot().len(), 2);
}

use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};

use lan_control_host::capabilities::CapabilityRegistry;
use lan_control_host::net_discovery::discover_system_lan_candidates;
use lan_control_host::os_input::{check_input_permissions, OsInputSink};
use lan_control_host::pairing::{unix_now_sec, PairingStore};
use lan_control_host::qr::render_terminal_qr;
use lan_control_host::server::{build_router, AppState};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let should_open_console = args.iter().any(|a| a == "--open");

    let port: u16 = std::env::var("LAN_CONTROL_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9845);

    let perms = check_input_permissions();
    let mut pairing =
        PairingStore::load_with_persistence(".lan-control-state.json").map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("Cannot load .lan-control-state.json: {e}"),
            )
        })?;
    let ticket = pairing.current_or_issue_ticket(unix_now_sec(), 1800);
    let host_fp = pairing.host_fingerprint();
    let sample_lan_urls: Vec<(String, std::net::Ipv4Addr, String)> =
        discover_system_lan_candidates()
            .into_iter()
            .map(|c| {
                let ip_str = c.ip.to_string();
                let url = pairing.build_pairing_url(&ip_str, port, &ticket.code);
                (c.interface_name, c.ip, url)
            })
            .collect();
    let fallback_local_url = pairing.build_pairing_url("127.0.0.1", port, &ticket.code);

    let registry = CapabilityRegistry::with_defaults();
    let shared_display_rect = Arc::new(Mutex::new(None));
    let sink = Box::new(OsInputSink::with_display_rect(shared_display_rect.clone()));
    let state = AppState::new_live(pairing, registry, shared_display_rect, sink, port);
    let files_dir_display = state.files.root_dir().display().to_string();
    let app = build_router(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind LAN Control port");

    let console_url = format!("http://127.0.0.1:{port}/host");
    println!("====================================================");
    println!("  LAN Control Host listening on 0.0.0.0:{port}");
    println!("  Phone ↔ Host encryption · X25519 + ChaCha20-Poly1305 · {host_fp}");
    println!("  Local Host Console: {console_url}");
    println!("  Shared Files Dir  : {files_dir_display}");
    println!("====================================================");
    if perms.accessibility_granted {
        println!(
            "[OK] Input control permission: GRANTED ({})",
            perms.platform
        );
    } else if let Some(guide) = perms.guidance {
        println!("[WARN] Input control permission NOT granted!");
        println!("       {guide}");
    }
    if perms.screen_capture_granted {
        println!("[OK] Screen capture permission: GRANTED (ScreenCaptureKit ready)");
    } else if let Some(sguide) = perms.screen_guidance {
        println!("[INFO] Screen capture permission not yet granted (needed only for 画面 tab):");
        println!("       {sguide}");
    }

    if let Some((iface, ip, pairing_url)) = sample_lan_urls.first() {
        println!("\nPrimary Wi-Fi/LAN Interface: {iface} ({ip})");
        println!("Use a trusted LAN. HTTP pages can be modified in transit.\nScan this code with your phone camera on the same Wi-Fi.\n");
        if let Ok(qr) = render_terminal_qr(pairing_url) {
            println!("{qr}");
        }
        println!("Pairing URL: {pairing_url}");
        if sample_lan_urls.len() > 1 {
            println!("\nAlternate LAN addresses:");
            for (alt_iface, _, alt_url) in sample_lan_urls.iter().skip(1) {
                println!("  - {alt_iface} -> {alt_url}");
            }
        }
    } else {
        println!("\nNo private LAN IPv4 detected. Local test URL: {fallback_local_url}");
    }

    if should_open_console {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("open").arg(&console_url).spawn();
        }
    }

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("server error");
    Ok(())
}

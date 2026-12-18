use std::net::SocketAddr;

use lan_control_host::capabilities::CapabilityRegistry;
use lan_control_host::net_discovery::discover_system_lan_candidates;
use lan_control_host::os_input::{check_input_permissions, OsInputSink};
use lan_control_host::pairing::{unix_now_sec, PairingStore};
use lan_control_host::qr::render_terminal_qr;
use lan_control_host::server::{build_router, AppState};

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("LAN_CONTROL_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9845);

    let perms = check_input_permissions();
    let mut pairing = PairingStore::new();
    let ticket = pairing.issue_random_ticket(unix_now_sec(), 1800);
    let registry = CapabilityRegistry::with_defaults();
    let state = AppState::new(pairing, registry, Box::new(OsInputSink::new()));
    let app = build_router(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind LAN Control port");

    let candidates = discover_system_lan_candidates();
    println!("====================================================");
    println!("  LAN Control Host listening on 0.0.0.0:{port}");
    println!("====================================================");
    if perms.accessibility_granted {
        println!("[OK] Input injection permission: GRANTED ({})", perms.platform);
    } else if let Some(guide) = perms.guidance {
        println!("[WARN] Input injection permission NOT granted!");
        println!("       {guide}");
    }

    if let Some(primary) = candidates.first() {
        let pairing_url = format!("http://{}:{port}/#ticket={}", primary.ip, ticket.code);
        println!(
            "\nPrimary Wi-Fi/LAN Interface: {} ({})",
            primary.interface_name, primary.ip
        );
        println!("Scan QR code with your phone camera (same Wi-Fi):\n");
        if let Ok(qr) = render_terminal_qr(&pairing_url) {
            println!("{qr}");
        }
        println!("Pairing URL: {pairing_url}");
        if candidates.len() > 1 {
            println!("\nAlternate LAN addresses:");
            for alt in candidates.iter().skip(1) {
                println!(
                    "  - {} -> http://{}:{port}/#ticket={}",
                    alt.interface_name, alt.ip, ticket.code
                );
            }
        }
    } else {
        println!(
            "\nNo private LAN IPv4 detected. Local test URL: http://127.0.0.1:{port}/#ticket={}",
            ticket.code
        );
    }

    axum::serve(listener, app).await.expect("server error");
}

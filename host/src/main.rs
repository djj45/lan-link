use std::net::SocketAddr;
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::{Arc, Mutex};

use lan_control_host::capabilities::CapabilityRegistry;
use lan_control_host::os_input::{check_input_permissions, OsInputSink};
use lan_control_host::pairing::{unix_now_sec, PairingStore};
use lan_control_host::qr::render_terminal_qr;
use lan_control_host::server::{serve, AppState};
use lan_control_host::transport::{LaunchOptions, Mode, Transport};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    let from_explorer = args.is_empty();
    let result = run(args).await;
    #[cfg(windows)]
    if from_explorer {
        if let Err(error) = &result {
            lan_control_host::windows_desktop::show_startup_error(error);
        }
    }
    result
}

async fn run(args: Vec<String>) -> std::io::Result<()> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("lan-control-host [--open] [--http | --https] [--local-cert | --tls-host NAME --tls-cert CHAIN.pem --tls-key KEY.pem]");
        #[cfg(windows)]
        println!("Double-click to open the console. Settings and pairings are saved under %LOCALAPPDATA%\\LAN Control.");
        #[cfg(windows)]
        println!("Use --check to verify private storage and desktop availability without starting the service.");
        #[cfg(not(windows))]
        println!("The console can switch modes live. The last successful selection is saved in this working directory.");
        return Ok(());
    }
    #[cfg(windows)]
    if args == ["--check"] {
        lan_control_host::windows_desktop::configure_dpi();
        let dir = lan_control_host::windows_desktop::prepare_data_directory()?;
        println!("Private Windows storage verified in {}", dir.display());
        let perms = check_input_permissions();
        println!(
            "Interactive desktop {}. Screen available {}.",
            perms.accessibility_granted, perms.screen_capture_granted
        );
        return Ok(());
    }
    let should_open_console =
        (cfg!(windows) && args.is_empty()) || args.iter().any(|a| a == "--open");

    let options = LaunchOptions::parse(args.into_iter().filter(|arg| arg != "--open"))?;

    #[cfg(windows)]
    let state_dir = {
        lan_control_host::windows_desktop::configure_dpi();
        lan_control_host::windows_desktop::prepare_data_directory()?
    };
    #[cfg(not(windows))]
    let state_dir = std::path::Path::new(".");

    let port: u16 = std::env::var("LAN_CONTROL_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9845);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let port = listener.local_addr()?.port();
    let pairing_path = state_dir.join(".lan-control-state.json");
    let pairing = PairingStore::load_with_persistence(&pairing_path).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("Cannot load {}. {e}", pairing_path.display()),
        )
    })?;
    let settings_path = state_dir.join(".lan-control-transport.json");
    let transport = Transport::load(&settings_path, options).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!(
                "Cannot start requested transport. Check {} and certificate files. {e}",
                settings_path.display()
            ),
        )
    })?;
    let mode = transport.mode();
    let mut pairing = pairing.with_transport(transport);
    let perms = check_input_permissions();
    let ticket = pairing.current_or_issue_ticket(unix_now_sec(), 1800);
    let host_fp = pairing.host_fingerprint();
    let sample_lan_urls = pairing.pairing_links(port, &ticket.code);

    let registry = CapabilityRegistry::with_defaults();
    let shared_display_rect = Arc::new(Mutex::new(None));
    let sink = Box::new(OsInputSink::with_display_rect(shared_display_rect.clone()));
    let state = AppState::new_live(pairing, registry, shared_display_rect, sink, port);
    let files_dir_display = state.files.root_dir().display().to_string();
    let console_url = format!("http://127.0.0.1:{port}/host");
    println!("====================================================");
    println!(
        "  LAN Control Host listening on {}://0.0.0.0:{port}",
        mode.scheme()
    );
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
        println!("[OK] Screen capture ready ({})", perms.platform);
    } else if let Some(sguide) = perms.screen_guidance {
        println!("[INFO] Screen capture permission not yet granted (needed only for 画面 tab):");
        println!("       {sguide}");
    }

    if let Some((iface, ip, pairing_url)) = sample_lan_urls
        .first()
        .filter(|(_, ip, _)| ip != "127.0.0.1")
    {
        println!("\nPrimary Wi-Fi/LAN Interface: {iface} ({ip})");
        match mode {
            Mode::Http => println!("Trusted networks only. Switch to HTTPS in the local console before using an untrusted network."),
            Mode::Https => println!("HTTPS + WSS. Check certificate setup in the local console. Never bypass a certificate warning."),
        }
        println!("Scan this code on the same network. Switching modes invalidates this QR.\n");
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
        println!("\nNo private LAN IPv4 detected. Check the network in the local console.");
    }

    if should_open_console {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("open").arg(&console_url).spawn();
        }
        #[cfg(windows)]
        if !lan_control_host::windows_desktop::open_console(port) {
            eprintln!("请在这台电脑的浏览器打开 {console_url}");
        }
    }

    lan_control_host::lan_join::spawn_discovery_responder(state.clone());
    serve(listener, state).await
}

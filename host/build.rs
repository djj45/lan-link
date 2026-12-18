use std::path::PathBuf;
use std::process::Command;

fn find_node_binary() -> &'static str {
    for candidate in ["/opt/homebrew/bin/node", "/usr/local/bin/node", "node"] {
        if Command::new(candidate).arg("--version").output().is_ok() {
            return candidate;
        }
    }
    "node"
}

fn main() {
    println!("cargo:rerun-if-changed=../web/index.html");
    println!("cargo:rerun-if-changed=../web/styles.css");
    println!("cargo:rerun-if-changed=../web/manifest.webmanifest");
    println!("cargo:rerun-if-changed=../web/src");
    println!("cargo:rerun-if-changed=../scripts/build-web.mjs");

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let script_path = manifest_dir.join("../scripts/build-web.mjs");

    let status = Command::new(find_node_binary())
        .arg(&script_path)
        .status()
        .expect("failed to execute scripts/build-web.mjs via node");

    assert!(status.success(), "scripts/build-web.mjs failed");
}

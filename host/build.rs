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

fn emit_rerun_recursive(dir: &std::path::Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                emit_rerun_recursive(&path);
            } else {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=../web/index.html");
    println!("cargo:rerun-if-changed=../web/styles.css");
    println!("cargo:rerun-if-changed=../web/manifest.webmanifest");
    println!("cargo:rerun-if-changed=../scripts/build-web.mjs");
    println!("cargo:rerun-if-changed=native/macos_screen_capture.h");
    println!("cargo:rerun-if-changed=native/macos_screen_capture.m");

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    emit_rerun_recursive(&manifest_dir.join("../web/src"));
    emit_rerun_recursive(&manifest_dir.join("../web/vendor/lan-crypto"));
    let script_path = manifest_dir.join("../scripts/build-web.mjs");

    let status = Command::new(find_node_binary())
        .arg(&script_path)
        .arg("--cargo")
        .status()
        .expect("failed to execute scripts/build-web.mjs via node");
    assert!(status.success(), "scripts/build-web.mjs failed");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
        let obj_path = out_dir.join("macos_screen_capture.o");
        let lib_path = out_dir.join("libmacos_screen_capture.a");
        let src_path = manifest_dir.join("native/macos_screen_capture.m");

        let clang_status = Command::new("clang")
            .args(["-fobjc-arc", "-O2", "-Wall", "-c"])
            .arg(&src_path)
            .arg("-o")
            .arg(&obj_path)
            .status()
            .expect("failed to invoke clang for macos_screen_capture.m");
        assert!(
            clang_status.success(),
            "clang failed compiling macos_screen_capture.m"
        );

        let _ = std::fs::remove_file(&lib_path);
        let ar_status = Command::new("ar")
            .arg("rcs")
            .arg(&lib_path)
            .arg(&obj_path)
            .status()
            .expect("failed to invoke ar for libmacos_screen_capture.a");
        assert!(
            ar_status.success(),
            "ar failed archiving libmacos_screen_capture.a"
        );

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=macos_screen_capture");
        println!("cargo:rustc-link-lib=framework=ScreenCaptureKit");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=CoreImage");
        println!("cargo:rustc-link-lib=framework=ImageIO");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
}

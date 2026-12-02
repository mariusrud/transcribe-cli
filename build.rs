//! Builds the system-audio helper (`tap/tap.swift`) with the Swift compiler and embeds it in the
//! binary, so `cargo install` stays one step. Without Xcode's command-line tools the app still
//! builds; recording computer audio then says the helper is missing.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=tap/tap.swift");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("transcribe-tap");
    let ok = Command::new("xcrun")
        .args(["swiftc", "-O", "tap/tap.swift", "-o"])
        .arg(&out)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        println!("cargo:warning=could not build tap/tap.swift; computer-audio recording is disabled");
        std::fs::write(&out, b"").unwrap();
    }
}

//! Builds the system-audio helper (`tap/tap.swift`) with the Swift compiler and embeds it in the
//! binary, so `cargo install` stays one step. Without Xcode's command-line tools the app still
//! builds; recording computer audio then says the helper is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok().filter(|out| out.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn name_commit() {
    // HEAD's log grows with a commit or a checkout here, and only its branch's log with one from another worktree.
    for name in ["HEAD".into()].into_iter().chain(git(&["symbolic-ref", "--quiet", "HEAD"])) {
        if let Some(log) = git(&["rev-parse", "--git-path", &format!("logs/{name}")]) {
            println!("cargo::rerun-if-changed={log}");
        }
    }
    // Sources that were only unpacked inside of a repo are none of its commits.
    let commit = git(&["ls-files", "--error-unmatch", "Cargo.toml"])
        .and_then(|_| git(&["rev-parse", "--short=12", "HEAD"]))
        .map(|commit| format!(" ({commit})"));
    println!("cargo::rustc-env=COMMIT={}", commit.unwrap_or_default());
}

fn newer(helper: &Path, sources: &[&str]) -> bool {
    let changed = |p: &Path| std::fs::metadata(p).ok().filter(|m| m.len() > 0)?.modified().ok();
    changed(helper).is_some_and(|built| sources.iter().all(|s| changed(Path::new(s)).is_some_and(|c| c < built)))
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=tap/tap.swift");
    name_commit();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("transcribe-tap");
    // A commit reruns this script too, and the helper takes seconds to compile.
    if newer(&out, &["build.rs", "tap/tap.swift"]) {
        return;
    }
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

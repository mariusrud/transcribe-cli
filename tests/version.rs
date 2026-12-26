use std::process::{Command, Stdio};

fn says(command: &mut Command) -> String {
    let out = command.current_dir(env!("CARGO_MANIFEST_DIR")).stdin(Stdio::null()).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn version_names_the_commit_without_a_terminal() {
    let home = tempfile::tempdir().unwrap();
    let commit = says(Command::new("git").args(["rev-parse", "--short=12", "HEAD"]));
    let version = says(Command::new(env!("CARGO_BIN_EXE_transcribe")).arg("--version").env("HOME", home.path()));
    assert_eq!(version, format!("transcribe {} ({commit})", env!("CARGO_PKG_VERSION")));
}

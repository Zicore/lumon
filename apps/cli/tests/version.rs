use std::process::Command;

#[test]
fn prints_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_mon"))
        .arg("--version")
        .output()
        .expect("mon starten");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("UTF-8-Ausgabe");
    assert_eq!(stdout.trim(), concat!("mon ", env!("CARGO_PKG_VERSION")));
}

#[test]
fn rejects_unknown_arguments() {
    let status = Command::new(env!("CARGO_BIN_EXE_mon"))
        .arg("--unbekannt")
        .stderr(std::process::Stdio::null())
        .status()
        .expect("mon starten");

    assert_eq!(status.code(), Some(2));
}

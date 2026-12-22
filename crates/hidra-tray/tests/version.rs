use std::process::Command;

#[test]
fn version_is_printed_without_starting() {
    let out = Command::new(env!("CARGO_BIN_EXE_hidra-tray"))
        .arg("--version")
        // Should it start all the same, it finds no bus and ends.
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .output()
        .unwrap();
    assert!(out.status.success());
    let want = format!("hidra-tray {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
}

use std::process::Command;

#[test]
fn recipients_can_read_embedded_notices_without_a_checkout_or_privileges() {
    let empty_directory = tempfile::tempdir().expect("temporary working directory");
    let output = Command::new(env!("CARGO_BIN_EXE_seeddeskctl"))
        .arg("licenses")
        .current_dir(empty_directory.path())
        .output()
        .expect("run the controller's public license command");
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).expect("readable license text");
    for required in [
        "MIT License",
        "Copyright (c) 2026 Brotcrunsher and SeedDesk contributors",
        "Copyright (c) 2015 Elinor Berger",
        "Copyright 2022 Google Inc.",
        "NotoColorEmoji-COLRv1.ttf",
        "SIL OPEN FONT LICENSE",
        "Third-party licenses",
        "Before distributing binaries",
    ] {
        assert!(
            text.contains(required),
            "missing recipient notice: {required}"
        );
    }
}

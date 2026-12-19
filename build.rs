fn main() {
    // Proc macros in src/protocol_servers.rs read protocols/ XMLs without telling Cargo.
    println!("cargo:rerun-if-changed=protocols");
    // seeddeskctl licenses embeds notices generated on demand from the notice cache or checked
    // archives by third_party_notices.py, which emits per-file rerun-if-changed lines.
    println!("cargo:rerun-if-changed=scripts/third_party_notices.py");
    // Only this package compiles in the Cargo.lock digest for the broker's startup record, so
    // lockfile changes avoid rebuilding underlying library crates.
    println!("cargo:rerun-if-changed=Cargo.lock");
    let lock_id = std::fs::read("Cargo.lock").map_or_else(
        |_| "missing".to_owned(),
        |contents| {
            use sha2::Digest;
            sha2::Sha256::digest(contents)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        },
    );
    println!("cargo:rustc-env=SEEDDESK_LOCK_ID={lock_id}");
    let out =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let output = out.join("third-party");
    let read = out.join("third-party-inputs.txt");
    let status = std::process::Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-B",
            "scripts/third_party_notices.py",
            "export",
            "--scope",
            ".",
            "--output",
        ])
        .arg(output)
        .arg("--dependencies")
        .arg(&read)
        .status()
        .expect("read the controller's embedded third-party notices");
    assert!(
        status.success(),
        "could not read the controller's third-party notices"
    );
    let read = std::fs::read_to_string(&read).expect("the files the notices were read from");
    for path in read.lines() {
        println!("cargo:rerun-if-changed={path}");
    }
}

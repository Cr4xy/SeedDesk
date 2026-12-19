use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/icu.c");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let flags = Command::new("pkg-config")
        .args(["--cflags", "icu-i18n"])
        .output()
        .expect("ICU needs native-library-discovery and locale-library; run python3 scripts/host_requirements.py check --tier install");
    assert!(
        flags.status.success(),
        "SeedDesk's locale support needs locale-library; run python3 scripts/host_requirements.py check --tier install"
    );
    assert!(Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O2", "-fPIC"])
        .args(
            String::from_utf8(flags.stdout)
                .expect("pkg-config flags")
                .split_whitespace()
        )
        .args(["-c", "src/icu.c", "-o"])
        .arg(output.join("icu.o"))
        .status()
        .expect("C compiler")
        .success());
    assert!(Command::new("ar")
        .arg("crs")
        .arg(output.join("libseeddesk_locale.a"))
        .arg(output.join("icu.o"))
        .status()
        .expect("static archiver")
        .success());
    println!("cargo:rustc-link-search=native={}", output.display());
    println!("cargo:rustc-link-lib=static=seeddesk_locale");
    println!("cargo:rustc-link-lib=icui18n");
    println!("cargo:rustc-link-lib=icuuc");
    println!("cargo:rustc-link-lib=icudata");
}

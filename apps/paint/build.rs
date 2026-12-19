use std::{env, path::PathBuf, process::Command};
mod native_inputs;

fn watch(path: impl AsRef<std::path::Path>) {
    let path = path.as_ref();
    println!("cargo:rerun-if-changed={}", path.display());
    // Keep package-relative paths relative for relocatable builds; only canonicalize absolute paths
    // (e.g. symlinked system headers).
    if path.is_absolute() {
        if let Ok(actual) = path.canonicalize() {
            println!("cargo:rerun-if-changed={}", actual.display());
        }
    }
}

/// When !compiled, tolerate a corrupt leftover depfile from an interrupted build; when compiled,
/// require it to be valid.
fn watch_headers(output: &std::path::Path, compiled: bool) {
    let path = output.join("qr_shim.d");
    if path.exists() {
        let text = std::fs::read_to_string(path).expect("read native header dependency paths");
        let headers = if compiled {
            native_inputs::dependencies(&text).expect("native header dependency paths")
        } else {
            native_inputs::leftover_dependencies(&text)
        };
        for header in headers {
            watch(header);
        }
    }
}

fn watch_package(name: &str, seen: &mut std::collections::BTreeSet<String>) {
    if !seen.insert(name.to_owned()) {
        return;
    }
    let file = pkg_config(&["--path", name]);
    for path in file.lines() {
        watch(path);
    }
    for option in ["--print-requires", "--print-requires-private"] {
        for requirement in pkg_config(&[option, name]).lines() {
            if let Some(package) = requirement.split_whitespace().next() {
                watch_package(package, seen);
            }
        }
    }
}

fn pkg_config(arguments: &[&str]) -> String {
    let answer = Command::new("pkg-config")
        .args(arguments)
        .output()
        .expect("Paint QR reading needs native-library-discovery (pkg-config)");
    assert!(answer.status.success(), "Paint QR reading needs qr-reader-library >= 2.2.1; run python3 scripts/host_requirements.py check --tier install: {}", String::from_utf8_lossy(&answer.stderr));
    String::from_utf8(answer.stdout).expect("pkg-config UTF-8 output")
}

fn main() {
    for variable in [
        "PATH",
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
    ] {
        println!("cargo:rerun-if-env-changed={variable}");
    }
    for program in ["c++", "ar", "pkg-config"] {
        use std::os::unix::fs::PermissionsExt;
        if let Some(path) = env::var_os("PATH").and_then(|paths| {
            env::split_paths(&paths)
                .map(|directory| directory.join(program))
                .find(|path| {
                    path.metadata().is_ok_and(|metadata| {
                        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                    })
                })
        }) {
            watch(path);
        }
    }
    println!("cargo:rerun-if-changed=native/qr_shim.cpp");
    println!("cargo:rerun-if-changed=native_inputs.rs");
    pkg_config(&["--atleast-version=2.2.1", "zxing"]);
    let version = pkg_config(&["--modversion", "zxing"]);
    println!("cargo:rustc-env=PAINT_ZXING_VERSION={}", version.trim());
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    watch_headers(&output, false);
    watch_package("zxing", &mut Default::default());
    let flags = pkg_config(&["--cflags", "zxing"]);
    let libraries = pkg_config(&["--libs", "zxing"]);
    seeddesk_atomic_file::write(
        output.join("qr-native-inputs.txt"),
        format!(
            "ZXing {}\ncflags: {}\nlibs: {}\n",
            version.trim(),
            flags.trim(),
            libraries.trim()
        ),
    )
    .expect("native input evidence");
    assert!(Command::new("c++")
        .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-O2", "-fPIC"])
        .args(flags.split_whitespace())
        .arg("-MD")
        .arg("-MF")
        .arg(output.join("qr_shim.d.partial"))
        .args(["-c", "native/qr_shim.cpp", "-o"])
        .arg(output.join("qr_shim.o"))
        .status()
        .expect("Paint QR reading needs cxx-compiler and cxx-library-headers")
        .success());
    // The compiler writes its dependency file in place, so it is written
    // aside and takes its name only once the compile that wrote it succeeded.
    std::fs::rename(output.join("qr_shim.d.partial"), output.join("qr_shim.d"))
        .expect("keep the native header dependency paths");
    watch_headers(&output, true);
    assert!(Command::new("ar")
        .arg("crs")
        .arg(output.join("libpaint_qr.a"))
        .arg(output.join("qr_shim.o"))
        .status()
        .expect("Paint QR reading needs binary-tools")
        .success());
    println!("cargo:rustc-link-search=native={}", output.display());
    println!("cargo:rustc-link-lib=static=paint_qr");
    for flag in libraries.split_whitespace() {
        if let Some(path) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={path}");
        } else if let Some(library) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={library}");
            watch_library(library, &libraries);
        } else {
            println!("cargo:rustc-link-arg={flag}");
        }
    }
    println!("cargo:rustc-link-lib=stdc++");
    watch_library("stdc++", &libraries);
    // Retain linker map in OUT_DIR for native payload inspection; not an app payload.
    println!(
        "cargo:rustc-link-arg-bin=paint=-Wl,-Map={}",
        output.join("paint-native.map").display()
    );
}

fn watch_library(name: &str, flags: &str) {
    let answer = Command::new("c++")
        .args(
            flags
                .split_whitespace()
                .filter(|flag| flag.starts_with("-L")),
        )
        .arg(format!("-print-file-name=lib{name}.so"))
        .output()
        .expect("native library path query");
    assert!(answer.status.success(), "native library path query failed");
    let path = String::from_utf8(answer.stdout).expect("native library path UTF-8");
    let path = std::path::Path::new(path.trim());
    assert!(
        path.is_file(),
        "native shared-library input does not exist: {}",
        path.display()
    );
    watch(path);
}

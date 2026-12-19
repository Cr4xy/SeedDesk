use std::ffi::OsStr;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // Keep level-2 DWARF for post-crash diagnosis without making the bundled
    // application mostly uncompressed debug data. Compression changes only
    // the ELF representation; debuggers still receive the complete sections.
    if std::env::var_os("PROFILE").as_deref() == Some(OsStr::new("release")) {
        println!("cargo:rustc-link-arg-bin=seeddesk-mutator=-Wl,--compress-debug-sections=zlib");
        println!(
            "cargo:rustc-link-arg-bin=seeddesk_vm_mutator_seed=-Wl,--compress-debug-sections=zlib"
        );
    }
}

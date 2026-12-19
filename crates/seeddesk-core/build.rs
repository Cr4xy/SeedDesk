#[path = "src/host_profile_source.rs"]
#[allow(dead_code)] // Shared runtime APIs are not all used by the generator.
mod host_profile_source;
#[path = "src/host_provider_source.rs"]
#[allow(dead_code)] // Shared runtime APIs are not all used by the generator.
mod host_provider_source;
#[path = "src/native_packages.rs"]
#[allow(dead_code)] // Shared runtime APIs are not all used by the generator.
mod native_packages;

#[path = "src/location_source.rs"]
mod location_source;
#[path = "src/authentication/pam_defaults_source.rs"]
mod pam_defaults_source;

use std::{fs, path::Path};

const REPOSITORY: &str = "../..";

/// Each entry must also have a literal cargo:rerun-if-changed line in main().
const UNLOCK_POLICIES: [&str; 3] = [
    "config/pam/seeddesk-unlock",
    "config/pam/seeddesk-unlock-arch",
    "config/pam/seeddesk-unlock-fedora",
];

/// Writes a generated file only when its bytes changed, preserving the existing mtime so unchanged
/// build-script reruns trigger no recompilation.
fn generate(out: &Path, name: &str, contents: impl AsRef<[u8]>, what: &str) {
    let contents = contents.as_ref();
    let path = out.join(name);
    if fs::read(&path).is_ok_and(|current| current == contents) {
        return;
    }
    // atomic-write: exempt OUT_DIR is private to this build.
    #[allow(clippy::disallowed_methods)]
    fs::write(&path, contents).unwrap_or_else(|error| panic!("write {what}: {error}"));
}

fn main() {
    println!("cargo:rerun-if-changed=src/native_packages.rs");
    println!("cargo:rerun-if-changed=src/host_profile_source.rs");
    println!("cargo:rerun-if-changed=src/host_provider_source.rs");
    println!("cargo:rerun-if-changed=../../config/host-requirements.json");

    // Do not watch Git HEAD or Cargo.lock; build identity is stamped post-build.
    println!("cargo:rerun-if-changed=../../src/locations.conf");
    println!("cargo:rerun-if-changed=src/location_source.rs");
    println!("cargo:rerun-if-changed=src/authentication/pam_defaults_source.rs");
    println!("cargo:rerun-if-changed=../../config/pam/seeddesk-unlock");
    println!("cargo:rerun-if-changed=../../config/pam/seeddesk-unlock-arch");
    println!("cargo:rerun-if-changed=../../config/pam/seeddesk-unlock-fedora");

    let repository = Path::new(REPOSITORY);
    let out = std::env::var_os("OUT_DIR").expect("Cargo names OUT_DIR for a build script");
    let out = Path::new(&out);
    let profiles = fs::read_to_string(repository.join("config/host-requirements.json"))
        .expect("read host profiles for compiled unlock policies");
    let replacements = host_provider_source::generate(&profiles)
        .expect("validate provider restoration declarations");
    generate(
        out,
        "provider_replacements.rs",
        replacements,
        "provider restoration declarations",
    );
    let policies = pam_defaults_source::generate(&profiles, |path| {
        if !UNLOCK_POLICIES
            .iter()
            .any(|declared| Path::new(declared) == path)
        {
            return Err(format!(
                "{} is not among this build script's declared unlock policies; add it to \
                 UNLOCK_POLICIES and to its rerun-if-changed lines",
                path.display()
            ));
        }
        let file = repository.join(path);
        fs::read_to_string(&file).map_err(|error| format!("read {}: {error}", file.display()))
    })
    .expect("validate compiled unlock policies");
    generate(out, "pam_defaults.rs", policies, "compiled unlock policies");
    let locations = fs::read_to_string(repository.join("src/locations.conf"))
        .expect("read the SeedDesk location table");
    let locations =
        location_source::rust(&locations).expect("validate the SeedDesk location table");
    generate(
        out,
        "seeddesk_locations.rs",
        locations,
        "compiled SeedDesk locations",
    );
}

#[path = "support/host_profile_source.rs"]
mod host_profile_source;
#[path = "support/host_provider_source.rs"]
mod host_provider_source;
// The generator compiles the backend registration for its type and name and
// version rules; the uninstaller's database and tool tables, which the
// executable compiles and checks in full, serve nothing here.
#[allow(dead_code)]
#[path = "support/native_packages.rs"]
mod native_packages;

use std::{env, fs, path::PathBuf};

#[path = "support/location_source.rs"]
mod location_source;

fn main() {
    println!("cargo:rerun-if-changed=controller/support/native_packages.rs");
    println!("cargo:rerun-if-changed=controller/support/host_profile_source.rs");
    println!("cargo:rerun-if-changed=controller/support/host_provider_source.rs");
    println!("cargo:rerun-if-changed=controller/support/package_paths.rs");
    println!("cargo:rerun-if-changed=config/host-requirements.json");

    println!("cargo:rerun-if-changed=config/locations.conf");
    let text = fs::read_to_string("config/locations.conf").expect("read location declarations");
    let entries = location_source::parse(&text).expect("parse location declarations");
    let mut source = String::from("#[macro_export]\nmacro_rules! seeddesk_location {\n");
    for (name, value) in &entries {
        source.push_str(&format!("({name}) => {{ {value:?} }};\n"));
    }
    source.push_str("}\npub mod locations {\n");
    for (name, value) in &entries {
        source.push_str(&format!("pub const {name}: &str = {value:?};\n"));
    }
    source.push_str("}\n");
    let destination = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let profiles = fs::read_to_string("config/host-requirements.json")
        .expect("read provider restoration declarations");
    let replacements = host_provider_source::generate(&profiles)
        .expect("validate provider restoration declarations");
    seeddesk_root_atomic_file::write(destination.join("provider_replacements.rs"), replacements)
        .expect("write provider restoration declarations");
    seeddesk_root_atomic_file::write(destination.join("locations.rs"), source)
        .expect("write generated location declarations");
}

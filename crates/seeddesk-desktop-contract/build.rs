//! Derives the desktop contract key of the checkout this package lies in and
//! compiles it in as `SEEDDESK_DESKTOP_CONTRACT_KEY`.
//!
//! Cargo runs this again when any input of the key changes: the walk names
//! exactly the files it read, the lockfile among them.

use std::{fs, path::Path};

/// The checkout this package lies in, from the package directory Cargo runs
/// this script in.
const REPOSITORY: &str = "../..";

struct Checkout;

impl seeddesk_contract_source::Source for Checkout {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        match fs::read(Path::new(REPOSITORY).join(path)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("read contract input {path}: {error}")),
        }
    }
}

fn main() {
    let contract = seeddesk_contract_source::derive(&Checkout)
        .expect("derive complete desktop contract identity");
    for input in &contract.inputs {
        println!("cargo:rerun-if-changed={REPOSITORY}/{input}");
    }
    let key = contract
        .key
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    println!("cargo:rustc-env=SEEDDESK_DESKTOP_CONTRACT_KEY={key}");
}

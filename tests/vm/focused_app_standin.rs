//! Stand-in binary for apps omitted from a focused VM build: the guest catalog must still list all
//! apps under apps/ (and the broker rejects catalog/artifact mismatches), so omitted apps carry the
//! current build identity slot and fail loudly on launch instead of running stale artifacts.

use std::sync::atomic::{AtomicU8, Ordering};
use std::{env, process};

/// Build revision for the stand-in's identity slot; must match manifest format even though
/// repository apps may differ from the generation's own revision.
const BUILD_ID: &str = env!("SEEDDESK_FOCUSED_APP_STANDIN_BUILD_ID");

/// AtomicU8 prevents constant-folding so reads reflect post-compile restamping by
/// scripts/build_identity.py.
#[used]
#[link_section = ".seeddesk_build_id"]
static BUILD_ID_SLOT: [AtomicU8; 160] = slot();

const fn slot() -> [AtomicU8; 160] {
    const MARKER: &[u8] = b"SEEDDESK_BUILD_ID_SLOT_V1";
    let identity = BUILD_ID.as_bytes();
    assert!(identity.len() <= 128, "the build identity does not fit its slot");
    let mut slot = [const { AtomicU8::new(0) }; 160];
    let mut index = 0;
    while index < MARKER.len() {
        slot[index] = AtomicU8::new(MARKER[index]);
        index += 1;
    }
    index = 0;
    while index < identity.len() {
        slot[32 + index] = AtomicU8::new(identity[index]);
        index += 1;
    }
    slot
}

fn carried_build_id() -> String {
    let field = BUILD_ID_SLOT[32..]
        .iter()
        .map(|byte| byte.load(Ordering::Relaxed))
        .take_while(|byte| *byte != 0)
        .collect::<Vec<u8>>();
    String::from_utf8_lossy(&field).into_owned()
}

fn main() {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if let [argument] = arguments.as_slice() {
        if argument == "--seeddesk-build-id" {
            println!("{}", carried_build_id());
            return;
        }
    }
    let name = env::args()
        .next()
        .unwrap_or_else(|| String::from("this application"));
    if std::path::Path::new(&name).file_name().is_some_and(|leaf| {
        leaf == "mutator" || leaf == "seeddesk-mutator" || leaf == "seeddesk-mutator-fault"
    }) {
        eprintln!(
            "This VM runtime omitted the unused fault Mutator. A case that runs it must \
             depend on build-runtime-fault-mutator and be declared in FAULT_MUTATOR_CASES \
             in scripts/runtime_snapshots.py."
        );
        process::exit(2);
    }
    eprintln!(
        "{name} is not declared by any selected VM case, so only its catalog \
         entry exists on this guest. Name the application in the \
         `applications` declaration of the case that uses it in \
         tests/vm/vm_acceptance/registry.py."
    );
    process::exit(2);
}

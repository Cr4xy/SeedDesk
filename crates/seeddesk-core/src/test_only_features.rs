//! Markers that say an executable was built with a test-only feature.
//!
//! Some Cargo features exist only for tests: this crate's `fault-injection`,
//! `harness-clock` and `lock-contention`, which the root package's, the
//! desktop generation's and the merge-manager daemon's features of those names
//! forward to, and the desktop generation's and the Mutator's own
//! `fault-injection`. Each crate that has one declares it with
//! [`test_only_feature_marker!`] under that feature's `cfg`, so every
//! executable that links code built with it carries one retained marker
//! naming `<crate>/<feature>`, in its own `.seeddesk_test_only` section.
//!
//! `scripts/release-builds.py` reads the linked release executables for those
//! markers: a production executable carrying any is refused, and a fault
//! executable must carry the ones its variant is built with, which proves the
//! check reads what the features actually put into a binary rather than the
//! Cargo invocation that asked for them. A Cargo invocation can carry a
//! feature in by unification, a forwarding feature or a dependency naming it
//! by mistake; the linked executable is where it would ship.
//!
//! The marker text is spelled only in the macro below and in the check, so no
//! other code puts it into an executable.

/// Declares that the invoking crate was built with test-only feature $name (<crate>/<feature>).
/// Invoke under that exact feature's cfg once in the crate, or once in each executable root not
/// linking a declaring library.
#[macro_export]
macro_rules! test_only_feature_marker {
    ($name:literal) => {
        const _: () = {
            const TEXT: &[u8] = concat!("SEEDDESK-TEST-ONLY-FEATURE:", $name, ";").as_bytes();
            // `#[used]` keeps the static through LTO and section garbage
            // collection in every executable that links this crate, even
            // though nothing reads it.
            #[used]
            #[link_section = ".seeddesk_test_only"]
            static MARKER: [u8; TEXT.len()] = {
                let mut bytes = [0; TEXT.len()];
                let mut index = 0;
                while index < TEXT.len() {
                    bytes[index] = TEXT[index];
                    index += 1;
                }
                bytes
            };
        };
    };
}

#[cfg(feature = "fault-injection")]
test_only_feature_marker!("seeddesk-core/fault-injection");
#[cfg(feature = "harness-clock")]
test_only_feature_marker!("seeddesk-core/harness-clock");
#[cfg(feature = "lock-contention")]
test_only_feature_marker!("seeddesk-core/lock-contention");

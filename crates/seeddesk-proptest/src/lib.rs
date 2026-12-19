//! Shared configuration for deterministic property tests. Every package's property tests must go
//! through [`proptest!`], which enforces [`proptest_config`] and nothing else.

use proptest::test_runner::{Config, RngAlgorithm, RngSeed};

/// The runner the expansion of [`proptest!`] calls; not for direct use.
#[doc(hidden)]
pub use proptest as runner;

pub const DEFAULT_CASES: u32 = 256;

// Disable failure persistence: sealed tests cannot write to the checkout and runs must stay
// deterministic.
pub fn proptest_config(cases: u32) -> Config {
    Config {
        cases,
        rng_seed: RngSeed::Fixed(0x5eed_de5c),
        rng_algorithm: RngAlgorithm::ChaCha,
        failure_persistence: None,
        ..Config::default()
    }
}

/// Run property tests under the shared deterministic config with an optional `#![cases(..)]` count.
/// Rejects any other config syntax so callers cannot substitute a random default.
#[macro_export]
macro_rules! proptest {
    (#![cases($cases:expr)] $(
        $(#[$meta:meta])*
        fn $name:ident($($args:tt)*) $body:block
    )*) => {
        $(
            $(#[$meta])*
            fn $name() {
                // Only this configured invocation is exempt from the macro ban.
                #[allow(clippy::disallowed_macros)]
                {
                    $crate::runner::proptest!(
                        $crate::proptest_config($cases),
                        |($($args)*)| $body
                    );
                }
            }
        )*
    };
    ($($tests:tt)*) => {
        $crate::proptest! {
            #![cases($crate::DEFAULT_CASES)]
            $($tests)*
        }
    };
}

#[cfg(test)]
mod tests {
    use super::{proptest_config, DEFAULT_CASES};

    #[test]
    fn a_fixed_seed_replays_the_generated_cases_and_minimal_failure() {
        use proptest::test_runner::{TestCaseError, TestError, TestRunner};
        use std::cell::RefCell;

        let run = || {
            let inputs = RefCell::new(Vec::new());
            let error = TestRunner::new(proptest_config(DEFAULT_CASES))
                .run(&(0u32..1_000_000), |input| {
                    inputs.borrow_mut().push(input);
                    if input >= 100 {
                        Err(TestCaseError::fail("deliberate failure to exercise replay"))
                    } else {
                        Ok(())
                    }
                })
                .unwrap_err();
            assert!(matches!(error, TestError::Fail(_, 100)), "{error}");
            let report = error.to_string();
            assert!(report.contains("minimal failing input: 100"), "{report}");
            (inputs.into_inner(), report)
        };

        let first = run();
        let replay = run();
        assert!(first.0.len() > 1, "the failure must exercise shrinking");
        assert_eq!(
            first, replay,
            "generation, shrinking and diagnostics must replay"
        );
    }
}

//! Watchdog cancellation and the scoped-thread unwind that used to hang X probes.
use super::*;
use std::time::Duration;

#[test]
fn an_operation_guard_cancels_and_joins_on_return_and_unwind() {
    crate::seal_test!();
    drop(hang_guard::StallGuard::start(
        "normal return",
        Duration::from_secs(120),
    ));
    assert!(std::panic::catch_unwind(|| {
        let _guard = hang_guard::StallGuard::start("unwind", Duration::from_secs(120));
        panic!("operation failed");
    })
    .is_err());
}

#[test]
fn an_expired_guard_aborts_a_scoped_copy_even_when_its_join_cannot_finish() {
    const NAME: &str =
        "hang_guard_tests::an_expired_guard_aborts_a_scoped_copy_even_when_its_join_cannot_finish";
    if is_sealed() {
        let (expiry, expired) = std::sync::mpsc::channel();
        let _guard = hang_guard::StallGuard::expire_when("blocked X reply", expired);
        struct ExpireOnUnwind(std::sync::mpsc::Sender<()>);
        impl Drop for ExpireOnUnwind {
            fn drop(&mut self) {
                assert!(std::thread::panicking());
                self.0.send(()).unwrap();
            }
        }
        std::thread::scope(|scope| {
            let _expire = ExpireOnUnwind(expiry);
            scope.spawn(|| loop {
                std::thread::park();
            });
            panic!("a request failed while its reply thread remained blocked");
        });
        unreachable!();
    }
    let failed =
        std::panic::catch_unwind(|| run_sealed(NAME, &[])).expect_err("the copy must abort");
    let text = failed.downcast_ref::<String>().unwrap();
    assert!(
        text.contains("exit status 134") || text.contains("signal 6"),
        "{text}"
    );
}

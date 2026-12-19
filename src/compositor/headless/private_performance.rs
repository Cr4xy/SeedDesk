//! The recorder's private-input mark across a lock-screen lock and unlock.

use super::*;

#[test]
fn lock_screen_raises_and_lowers_the_private_input_mark() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display());
    assert!(
        !performance::recorder().private_input(),
        "the private-input mark was already raised after an ordinary start"
    );

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the lock screen to appear", |session| session.locked());
    assert!(
        performance::recorder().private_input(),
        "the lock screen did not raise the private-input mark"
    );

    session.unlock();
    assert!(
        !performance::recorder().private_input(),
        "unlocking did not lower the private-input mark"
    );
    assert!(
        performance::recorder().take_private_interval(),
        "the unlock interval was not latched as private"
    );
    assert!(
        !performance::recorder().take_private_interval(),
        "the interval after unlock remained latched as private"
    );
}

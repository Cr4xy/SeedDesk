use super::*;
use seeddesk_root_wait::Bound;

#[test]
fn host_deadline_uses_only_the_supplied_monotonic_readings() {
    let anchor = Watchdog::named("deadline fixture anchor").now();
    let deadline = anchor + Duration::from_secs(33);
    assert_eq!(
        remaining_at(deadline, anchor),
        Some(Duration::from_secs(33))
    );
    assert_eq!(
        remaining_at(deadline, anchor + Duration::from_secs(32)),
        Some(Duration::from_secs(1))
    );
    assert_eq!(remaining_at(deadline, deadline), None);
    assert_eq!(
        remaining_at(deadline, deadline + Duration::from_secs(1)),
        None
    );
}

#[test]
fn expired_until_bound_ends_descriptor_waits_immediately() {
    let expired = Watchdog::named("expired root bound").within(Duration::ZERO);
    assert_eq!(expired.remaining(), None);
    let (reader, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
    use std::os::fd::AsFd;
    let fds = [(reader.as_fd(), seeddesk_root_wait::Interest::Readable)];
    assert_eq!(
        seeddesk_root_wait::first_ready(&fds, &expired).unwrap(),
        None
    );
}

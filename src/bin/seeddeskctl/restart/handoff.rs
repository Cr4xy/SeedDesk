//! Keep the frozen parser for old workers; refuse before any side effect.
use anyhow::Result;
use seeddesk::restart_handoff::{HandoffRequest, HANDOFF_LEFT_RUNNING_EXIT_CODE};
pub(crate) fn accept_restart_handoff(_request: Result<HandoffRequest>) -> i32 {
    eprintln!("SeedDesk runs as the login account. Sudo is only for the fixed host setup.");
    HANDOFF_LEFT_RUNNING_EXIT_CODE
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frozen_requests_are_always_refused_before_stop() {
        assert_eq!(
            accept_restart_handoff(Err(anyhow::anyhow!("malformed"))),
            75
        );
        let words = [
            "--seeddesk-restart-v1",
            "/protected",
            "/account/project",
            &"a".repeat(40),
            "1000",
        ]
        .map(std::ffi::OsString::from);
        if let Some(request) = HandoffRequest::parse(&words) {
            assert_eq!(accept_restart_handoff(Ok(request.unwrap())), 75);
        } else {
            panic!("frozen invocation was not recognized");
        }
    }
}

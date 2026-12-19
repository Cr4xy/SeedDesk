//! Account launch and account Restart.
#[path = "launch/account.rs"]
pub(crate) mod account;
#[path = "launch/restart_trial.rs"]
pub(crate) mod restart_trial;
pub(crate) enum LaunchLogin {
    Console,
}

//! Select the account launch context.
use anyhow::{bail, Result};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
enum Route {
    AccountRestart,
    /// Open a new SeedDesk login on VT9 beside the caller's desktop.
    Console,
}

#[derive(Debug)]
enum Caller {
    NoLogin,
    /// The caller's login, and whether logind or root's login record names
    /// it a SeedDesk login; an error when that could not be told.
    Login(Result<bool>),
}

/// Only callers outside any SeedDesk login open a parallel VT9 console login; callers inside one
/// whose supervisor fails to answer are refused early instead of failing misleadingly for want of a
/// parallel desktop.
fn route(verified: Result<()>, caller: Caller, active_seeddesk_login: bool) -> Result<Route> {
    let Err(verification) = verified else {
        return Ok(Route::AccountRestart);
    };
    match caller {
        Caller::NoLogin | Caller::Login(Ok(false)) if active_seeddesk_login => {
            Ok(Route::AccountRestart)
        }
        Caller::NoLogin | Caller::Login(Ok(false)) => Ok(Route::Console),
        Caller::Login(Ok(true)) => bail!(
            "This terminal is inside a SeedDesk login, but that login's session supervisor did not answer ({verification:#}). Nothing was built or replaced, and the running desktop keeps working. A login started by an older SeedDesk version cannot take this update in place; it takes effect when SeedDesk next starts."
        ),
        Caller::Login(Err(error)) => bail!(
            "SeedDesk could not tell whether this terminal is inside a SeedDesk login ({error:#}), and that login's session supervisor did not answer ({verification:#}). Nothing was built or replaced. Run make run-fast again, or run it from a terminal of your other desktop."
        ),
    }
}

fn caller() -> Caller {
    let Some(placement) = seeddesk::login_session::session_containing_process(std::process::id())
    else {
        return Caller::NoLogin;
    };
    if seeddesk::session_supervisor::recorded_login_scope()
        .is_ok_and(|recorded| recorded == placement.scope)
    {
        return Caller::Login(Ok(true));
    }
    Caller::Login(
        seeddesk::login_session::session_desktop(&placement.id)
            .map(|desktop| desktop.eq_ignore_ascii_case("SeedDesk")),
    )
}

pub(crate) fn launch_context(_project: &Path) -> Result<()> {
    crate::launch::account::require_account_mode()?;
    let verified = crate::launch::account::verify_calling_login();
    let caller = if verified.is_ok() {
        Caller::NoLogin
    } else {
        caller()
    };
    let active_seeddesk_login = match &caller {
        Caller::NoLogin | Caller::Login(Ok(false)) => {
            crate::launch::account::active_host_is_registered_seeddesk_login()?
        }
        Caller::Login(Ok(true)) | Caller::Login(Err(_)) => false,
    };
    println!(
        "{}",
        match route(verified, caller, active_seeddesk_login)? {
            Route::AccountRestart => "account-restart",
            Route::Console => "console",
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outside_caller_restarts_an_active_seeddesk_login_otherwise_opens_a_parallel_login() {
        let unanswered = || Err(anyhow::anyhow!("reach this login's session supervisor"));
        assert_eq!(
            route(Ok(()), Caller::NoLogin, false).unwrap(),
            Route::AccountRestart
        );
        assert_eq!(
            route(Ok(()), Caller::Login(Ok(true)), false).unwrap(),
            Route::AccountRestart
        );
        assert_eq!(
            route(unanswered(), Caller::NoLogin, false).unwrap(),
            Route::Console
        );
        assert_eq!(
            route(unanswered(), Caller::Login(Ok(false)), false).unwrap(),
            Route::Console
        );
        assert_eq!(
            route(unanswered(), Caller::NoLogin, true).unwrap(),
            Route::AccountRestart
        );
        assert_eq!(
            route(unanswered(), Caller::Login(Ok(false)), true).unwrap(),
            Route::AccountRestart
        );
        let inside = format!(
            "{:#}",
            route(unanswered(), Caller::Login(Ok(true)), true).unwrap_err()
        );
        assert!(inside.contains("inside a SeedDesk login"), "{inside}");
        assert!(inside.contains("reach this login's session supervisor"));
        assert!(inside.contains("Nothing was built or replaced"));
        assert!(!inside.contains("parallel graphical session"));
        let unknown = format!(
            "{:#}",
            route(
                unanswered(),
                Caller::Login(Err(anyhow::anyhow!("logind is unreachable"))),
                false
            )
            .unwrap_err()
        );
        assert!(unknown.contains("logind is unreachable"), "{unknown}");
        assert!(unknown.contains("Nothing was built or replaced"));
    }
}

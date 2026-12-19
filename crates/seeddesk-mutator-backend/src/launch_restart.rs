//! Terminal launches (`scripts/run.sh`) arm/withdraw restart notices via a store request answered
//! by the first running Mutator window (bypassed immediately if the windows' presence lock is
//! free). A newer session's window ignores withdrawals for requests it never answered.

pub const RESTART_NOTICE_DISARM_GRACE: Duration = Duration::from_secs(5);
use crate::portals::canonical_root_for_command_line_preparation;
use crate::{
    host_pressure, validate_launch_restart_request, ChatStore, REPOSITORY_COMMAND_LINE_CLIENT_NAME,
};
use anyhow::{bail, Context, Result};
use seeddesk_core::clock::Watchdog;
use std::time::Duration;

/// The repository command-line client's mode `scripts/run.sh` calls, with
/// `arm` or `withdraw` and the request identity the launch chose.
pub const LAUNCH_RESTART_CLI_ARGUMENT: &str = "--seeddesk-mutator-launch-restart";

const LAUNCH_RESTART_ANSWER: Watchdog = Watchdog::named("mutator.launch_restart_answer");
const LAUNCH_RESTART_WITHDRAWAL: Watchdog = Watchdog::named("mutator.launch_restart_withdrawal");
/// Windows poll the store several times a second, so 10s is ample for a healthy window and bounds
/// one that froze or closed right after its presence lock was seen.
const LAUNCH_RESTART_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

const LAUNCH_RESTART_WITHDRAWN: &str =
    "SeedDesk was not restarted, so the Mutator's working chats carry on as they are.";

const NO_MUTATOR_WINDOW_OPEN: &str =
    "The Mutator is not open, so no chats are asked to continue after the restart.";

/// The client's exit status when no window holds the request: none answered
/// `arm`, or none took the withdrawal. A launch then has nothing to take back.
pub const LAUNCH_RESTART_UNHELD_EXIT: i32 = 3;

/// Run one `arm` or `withdraw`: whether a window holds the request, which
/// `main` answers with exit status 0, and otherwise with
/// [`LAUNCH_RESTART_UNHELD_EXIT`].
pub fn run_launch_restart_cli(arguments: &[String]) -> Result<bool> {
    let [mode, request] = arguments else {
        bail!("{}", launch_restart_cli_usage());
    };
    validate_launch_restart_request(request)?;
    let directory = std::env::current_dir().context("read the working directory")?;
    let store = ChatStore::open(&canonical_root_for_command_line_preparation(&directory)?)?;
    let bound = |watchdog: Watchdog| {
        move || watchdog.within(host_pressure::dilated(LAUNCH_RESTART_ANSWER_TIMEOUT))
    };
    match mode.as_str() {
        "arm" => match arm_launch_restart(&store, request, bound(LAUNCH_RESTART_ANSWER))? {
            LaunchRestartAsk::NoWindowOpen => {
                println!("{NO_MUTATOR_WINDOW_OPEN}");
                Ok(false)
            }
            LaunchRestartAsk::Asked(armed) => {
                println!("{}", launch_restart_answer_text(armed));
                Ok(armed.is_some())
            }
        },
        "withdraw" => {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a launch that replaced this session ends its Mutator window a
            // moment after the launch command returns, and announces nothing before; only
            // a window that outlived this pause proves nothing was replaced
            seeddesk_wait::pause(&seeddesk_wait::Once::after(RESTART_NOTICE_DISARM_GRACE))?;
            let taken = withdraw_launch_restart(&store, request, bound(LAUNCH_RESTART_WITHDRAWAL))?;
            if taken {
                println!("{LAUNCH_RESTART_WITHDRAWN}");
            }
            Ok(taken)
        }
        _ => bail!("{}", launch_restart_cli_usage()),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchRestartAsk {
    NoWindowOpen,
    /// A window was running and was asked: how many chats it wrote down, or
    /// `None` when none answered in time.
    Asked(Option<usize>),
}

/// Prompts the next store-reading window to write restart notices and waits up to `bound` for the
/// written count (`None` on timeout). Skips if no window is open, and retracts an unclaimed request
/// so a later window cannot pick it up.
pub fn arm_launch_restart<B: seeddesk_wait::Bound>(
    store: &ChatStore,
    request: &str,
    bound: impl Fn() -> B,
) -> Result<LaunchRestartAsk> {
    if !store.mutator_window_is_running()? {
        return Ok(LaunchRestartAsk::NoWindowOpen);
    }
    // Watch before writing the request so an immediate answer is never missed.
    let answers = seeddesk_wait::Changes::of(&store.chat_change_notice_directory()?)
        .context("watch the chat store for the Mutator's answer")?;
    store.request_launch_restart(request)?;
    let mut armed = None;
    answers.wait_until(&bound(), || {
        armed = store.take_launch_restart_answer(request);
        armed.is_some()
    })?;
    if armed.is_none() && store.take_launch_restart_request(Some(request)).is_none() {
        // Request was claimed as the wait expired; wait for the in-flight answer.
        answers.wait_until(&bound(), || {
            armed = store.take_launch_restart_answer(request);
            armed.is_some()
        })?;
    }
    Ok(LaunchRestartAsk::Asked(armed))
}

/// Signals the answering window that the launch aborted without replacing the session, returning
/// whether it took the withdrawal within `bound`. Unclaimed withdrawals remain for that window to
/// process later, while newer-session windows ignore them.
pub fn withdraw_launch_restart<B: seeddesk_wait::Bound>(
    store: &ChatStore,
    request: &str,
    bound: impl Fn() -> B,
) -> Result<bool> {
    // A request no window claimed had nothing written for it.
    if store.take_launch_restart_request(Some(request)).is_some() {
        return Ok(false);
    }
    let taken = seeddesk_wait::Changes::of(&store.chat_change_notice_directory()?)
        .context("watch the chat store for the Mutator taking the withdrawal")?;
    store.withdraw_launch_restart(request)?;
    Ok(taken.wait_until(&bound(), || {
        !store.launch_restart_withdrawal_is_pending(request)
    })?)
}

pub fn launch_restart_answer_text(armed: Option<usize>) -> String {
    match armed {
        None => "No Mutator window answered, so chats working now will not continue by \
                 themselves after the restart. Write to each of them to continue it."
            .to_owned(),
        Some(0) => {
            "No Mutator chat is working, so none needs continuing after the restart.".to_owned()
        }
        Some(1) => "The Mutator will continue the chat that is working now once SeedDesk has \
                    restarted."
            .to_owned(),
        Some(chats) => format!(
            "The Mutator will continue the {chats} chats that are working now once SeedDesk \
             has restarted."
        ),
    }
}

fn launch_restart_cli_usage() -> String {
    format!(
        "Ask the running Mutator to continue its working chats after a launch replaces the \
         SeedDesk session.\n\
         \n\
         usage: .git/seeddesk/{REPOSITORY_COMMAND_LINE_CLIENT_NAME} {LAUNCH_RESTART_CLI_ARGUMENT} \
         arm|withdraw REQUEST\n\
         \n\
         scripts/run.sh runs `arm` just before it replaces the session and `withdraw` when the \
         launch came back without replacing it. REQUEST is 32 lowercase hexadecimal digits the \
         launch chose. The exit status is 0 when a Mutator window holds the request, \
         {LAUNCH_RESTART_UNHELD_EXIT} when none does, and 1 on an error.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tests_prelude::*, MutatorWindowPresence};
    use std::cell::Cell;

    const REQUEST: &str = "0000000000000000000000000000b001";

    fn running_window(store: &ChatStore) -> (ChatStore, MutatorWindowPresence) {
        let window = independently_reopened_chat_store(store);
        let presence = window.hold_mutator_window_presence().unwrap();
        (window, presence)
    }

    #[test]
    fn a_launch_with_no_window_open_asks_nobody_and_goes_straight_on() {
        let (_temporary, store) = test_chat_store();
        let window = independently_reopened_chat_store(&store);
        let armed = arm_launch_restart(&store, REQUEST, || -> seeddesk_wait::Now {
            panic!("a launch waited for an answer while no Mutator window was open")
        })
        .unwrap();
        assert_eq!(armed, LaunchRestartAsk::NoWindowOpen);
        assert_eq!(
            window.take_launch_restart_request(None),
            None,
            "a window opening later would answer a request nobody waits for"
        );
    }

    #[test]
    fn a_launch_goes_on_once_the_window_that_claimed_its_request_answered() {
        let (_temporary, store) = test_chat_store();
        let (window, _running) = running_window(&store);
        let armed = arm_launch_restart(&store, REQUEST, || {
            if let Some(request) = window.take_launch_restart_request(None) {
                window.answer_launch_restart(&request, 2).unwrap();
            }
            seeddesk_wait::Now
        })
        .unwrap();
        assert_eq!(armed, LaunchRestartAsk::Asked(Some(2)));
        assert_eq!(
            store.take_launch_restart_answer(REQUEST),
            None,
            "the answer was left behind for a later launch to read"
        );
    }

    #[test]
    fn a_launch_no_running_window_answers_takes_its_request_back() {
        let (_temporary, store) = test_chat_store();
        let (window, _running) = running_window(&store);
        let armed = arm_launch_restart(&store, REQUEST, || seeddesk_wait::Now).unwrap();
        assert_eq!(armed, LaunchRestartAsk::Asked(None));
        assert_eq!(
            window.take_launch_restart_request(None),
            None,
            "a window that opens after the launch went on would answer a request nobody waits for"
        );
        assert!(launch_restart_answer_text(None).contains("No Mutator window answered"));
    }

    #[test]
    fn a_launch_waits_for_a_window_that_claimed_its_request_as_the_wait_ran_out() {
        let (_temporary, store) = test_chat_store();
        let (window, _running) = running_window(&store);
        let waits = Cell::new(0);
        let armed = arm_launch_restart(&store, REQUEST, || {
            waits.set(waits.get() + 1);
            match waits.get() {
                // The first wait runs out with the request just claimed.
                1 => assert!(window.take_launch_restart_request(None).is_some()),
                _ => window.answer_launch_restart(REQUEST, 1).unwrap(),
            }
            seeddesk_wait::Now
        })
        .unwrap();
        assert_eq!(armed, LaunchRestartAsk::Asked(Some(1)));
    }

    #[test]
    fn a_withdrawal_reaches_only_the_window_that_answered() {
        let (_temporary, store) = test_chat_store();
        let window = independently_reopened_chat_store(&store);
        store.request_launch_restart(REQUEST).unwrap();
        assert!(window.take_launch_restart_request(None).is_some());

        let taken = withdraw_launch_restart(&store, REQUEST, || {
            assert!(window.take_launch_restart_withdrawal(REQUEST));
            seeddesk_wait::Now
        })
        .unwrap();
        assert!(taken);

        // A window that is gone, because the launch replaced its session,
        // leaves the withdrawal where no newer window acts on it.
        store.request_launch_restart(REQUEST).unwrap();
        assert!(window.take_launch_restart_request(None).is_some());
        assert!(!withdraw_launch_restart(&store, REQUEST, || seeddesk_wait::Now).unwrap());
        assert!(store.launch_restart_withdrawal_is_pending(REQUEST));
    }

    #[test]
    fn withdrawing_a_request_no_window_claimed_only_takes_it_back() {
        let (_temporary, store) = test_chat_store();
        let window = independently_reopened_chat_store(&store);
        store.request_launch_restart(REQUEST).unwrap();
        assert!(!withdraw_launch_restart(&store, REQUEST, || seeddesk_wait::Now).unwrap());
        assert_eq!(window.take_launch_restart_request(None), None);
        assert!(!store.launch_restart_withdrawal_is_pending(REQUEST));
    }

    #[test]
    fn the_launch_says_how_many_chats_will_continue() {
        assert!(launch_restart_answer_text(Some(0)).contains("none needs continuing"));
        assert!(launch_restart_answer_text(Some(1)).contains("the chat that is working now"));
        assert!(launch_restart_answer_text(Some(3)).contains("the 3 chats that are working now"));
    }
}

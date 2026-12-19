//! Native Bluetooth file exchange retained by Settings: leases live on the exchange worker/helper
//! (never a replaceable desktop generation), and public snapshots grant no authority to recreate
//! them.
//! Provider support remains unavailable until owned launch, file handoff, and receive containment
//! are established.

mod destination;
mod diagnostic;
mod helper;
mod owned_provider;
mod receive;
mod recovery;
mod source;
#[cfg(test)]
pub(crate) mod test_harness;
mod worker;

pub use seeddesk_app_bluetooth::model::ServiceBinding;
pub use worker::{Controller, Pending, PendingReceive, PendingRecovery, View};

pub use seeddesk_app_bluetooth::next_owner;

/// The helper dispatch runs before window arguments or private-bus startup.
/// Only the reserved exact mode is accepted, with no caller configuration.
pub fn helper_mode() -> Option<i32> {
    let mut arguments = std::env::args_os().skip(1);
    let argument = arguments.next()?;
    let argument = argument.to_str()?;
    if ![
        helper::ARGUMENT,
        diagnostic::ARGUMENT,
        diagnostic::WORKER_ARGUMENT,
    ]
    .contains(&argument)
    {
        return None;
    }
    if arguments.next().is_some() {
        eprintln!("settings: the file helper takes no additional arguments.");
        return Some(2);
    }
    let result = match argument {
        diagnostic::ARGUMENT => diagnostic::run_launcher(),
        diagnostic::WORKER_ARGUMENT => diagnostic::run_worker(),
        _ => helper::run(),
    };
    Some(match result {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("settings: {reason}");
            1
        }
    })
}

pub use seeddesk_locale::message_value as service_locale;

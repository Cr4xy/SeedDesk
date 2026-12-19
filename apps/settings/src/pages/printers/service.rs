use crate::service_locale::{self as loc, DeferredText};
use seeddesk_printing::{
    AdministrationError, AdministrationFailure, Client, Device, Error, Job, Options, Printer,
    Snapshot,
};
use std::{
    sync::mpsc::{self, Receiver},
    thread,
};

fn d(key: &'static str) -> DeferredText {
    loc::deferred(key, &[])
}

fn uncertain_or(error: Error, uncertain: &'static str) -> DeferredText {
    if error == Error::Uncertain {
        d(uncertain)
    } else {
        printing_error(&error)
    }
}

pub const UNCONFIRMED_PREFERENCES: &str = "Saving your preferences was not confirmed. Refresh and check your default before saving again.";

pub enum Task {
    InitialRead,
    Refresh,
    Select(String),
    Discover,
    Add {
        name: String,
        address: String,
    },
    Remove(Box<Printer>),
    TestPage {
        printer: Box<Printer>,
        options: Options,
    },
    Preferences {
        printer: Box<Printer>,
        options: Options,
        default: bool,
    },
    Cancel {
        destination: String,
        id: u32,
    },
    SetHeld {
        destination: String,
        id: u32,
        held: bool,
    },
}
pub enum Answer {
    InitialRead {
        zone: seeddesk_app_services::localtime::TimeZone,
        snapshot: Result<Snapshot, DeferredText>,
    },
    Snapshot(Snapshot),
    Printer(Printer),
    Discovery(Vec<Device>),
    Changed(DeferredText),
    Removed(String),
    TestPage(u32),
    JobChanged(Job),
}
pub fn start(task: Task, client: Client) -> Receiver<Result<Answer, DeferredText>> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let result = execute(task, &client);
        let _ = send.send(result);
        crate::wake::ring();
    });
    receive
}
fn execute(task: Task, client: &Client) -> Result<Answer, DeferredText> {
    match task {
        Task::InitialRead => Ok(Answer::InitialRead {
            zone: seeddesk_app_services::localtime::TimeZone::local(),
            snapshot: client.snapshot().map_err(|e| printing_error(&e)),
        }),
        Task::Refresh => client
            .snapshot()
            .map(Answer::Snapshot)
            .map_err(|e| printing_error(&e)),
        Task::Select(name) => client
            .printer(&name)
            .map(Answer::Printer)
            .map_err(|e| printing_error(&e)),
        Task::Discover => seeddesk_printing::discover(client)
            .map(Answer::Discovery)
            .map_err(|error| match error {
                Error::Unauthorized => d("This account may not ask the printing service to search for printers, and nothing answered on the network either. Ask the printer's administrator for access, or enter an ipp:// or ipps:// address."),
                _ => d("Searching for printers is unavailable. Check the network connection and that the CUPS printing service is running, then try again."),
            }),
        Task::Add { name, address } => {
            ensure_new_queue(client, &name)?;
            client.add_printer(&name, &address).map_err(|error| administration_error(error, false))?;
            Ok(Answer::Changed(d("Printer added to the system. It is available to other users too.")))
        }
        Task::Remove(printer) => {
            client.delete_printer(&printer).map_err(|error| administration_error(error, true))?;
            Ok(Answer::Removed(printer.name))
        }
        Task::TestPage { printer, options } => {
            let options = test_page_options(&printer, &options)
                .ok_or_else(|| d("This test page needs a printer that accepts PDF and reports the selected paper size."))?;
            let (width, height) = seeddesk_printing::media_size(&options.media)
                .ok_or_else(|| d("The selected paper size is unavailable."))?;
            let document = crate::pages::printers::test_page::render(width, height);
            client.submit(&printer, &options, &document, &std::sync::atomic::AtomicBool::new(false))
                .map(|id| {
                    // Acceptance is final even if the desktop cannot follow it.
                    // This runs on the existing service worker and never retries.
                    let _ = seeddesk_app_documents::printing::register_accepted_job(&printer.name, id);
                    Answer::TestPage(id)
                })
                .map_err(|error| uncertain_or(error, "The test page submission was not confirmed. Check Your jobs before trying again; another attempt could print a second copy."))
        }
        Task::Preferences {
            printer,
            options,
            default,
        } => {
            let current = client.printer(&printer.name).map_err(|e| printing_error(&e))?;
            seeddesk_printing::set_preferences(&current, &options, default)
                .map_err(|e| uncertain_or(e, UNCONFIRMED_PREFERENCES))?;
            Ok(Answer::Changed(d(if default {
                "Your default printer and preferences were saved."
            } else {
                "Your print preferences were saved."
            })))
        }
        Task::Cancel { destination, id } => {
            client.cancel(&destination, id).map_err(|e| uncertain_or(e, "Cancellation was not confirmed. Refresh the queue before trying again; the job may still be printing."))?;
            Ok(Answer::Changed(d("The printing service accepted the cancellation. Paper already printed cannot be recalled.")))
        }
        Task::SetHeld { destination, id, held } => {
            let result = if held { client.hold(&destination, id) } else { client.release(&destination, id) };
            result
                .map(Answer::JobChanged)
                .map_err(|error| uncertain_or(error, "The job change was not confirmed. Refresh the queue before trying again."))
        }
    }
}

pub fn test_page_options(printer: &Printer, options: &Options) -> Option<Options> {
    let mut options = options.clone();
    options.copies = 1;
    if printer.sides.iter().any(|s| s == "one-sided") {
        options.sides = "one-sided".into();
    }
    (printer.accepting
        && printer.supports(&options)
        && printer.formats.iter().any(|f| f == "application/pdf")
        && seeddesk_printing::media_size(&options.media).is_some())
    .then_some(options)
}

fn ensure_new_queue(client: &Client, name: &str) -> Result<(), DeferredText> {
    // The displayed inventory is bounded. CUPS's add operation can also modify
    // a queue, so check the exact destination even when it is absent from it.
    match client.printer(name) {
        Err(Error::Gone) => Ok(()),
        Ok(_) => Err(d("That queue name already exists. Choose another name; existing queues are left unchanged.")),
        Err(error) => Err(printing_error(&error)),
    }
}

fn administration_error(error: AdministrationError, removing: bool) -> DeferredText {
    use AdministrationFailure::*;
    let key = if error.created {
        "The queue was added, but its setup was not confirmed. Refresh its status before trying again."
    } else {
        match error.kind {
            Collision => "That queue name already exists. Choose another name; existing queues are left unchanged.",
            Unsupported | Unavailable => "Printer administration needs the current SeedDesk printer helper. Install the updated host package, then refresh.",
            Uncertain if removing => "Printer removal was not confirmed. Refresh the printer list before trying again.",
            Uncertain => "Printer setup was not confirmed. Refresh the queue before trying again.",
            _ if removing => "Could not remove the printer.",
            _ => "Could not add the printer.",
        }
    };
    d(key).with_raw_detail(error.detail)
}

fn printing_error(error: &Error) -> DeferredText {
    seeddesk_app_documents::printing::error_message(error).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_page_submits_one_copy_with_selected_paper_and_color_and_never_retries() {
        for lose_reply in [false, true] {
            let fixture = crate::pages::printers::printing_fixture::Fixture::new();
            let client = fixture.client();
            let printer = client.printer("Fixture").unwrap();
            let mut options = printer.defaults.clone();
            options.copies = 7;
            options.sides = "two-sided-long-edge".into();
            options.color = "color".into();
            if lose_reply {
                seeddesk_atomic_file::write(fixture.root.join("lose-reply"), b"").unwrap();
            }
            let result = execute(
                Task::TestPage {
                    printer: Box::new(printer),
                    options,
                },
                &client,
            );
            if lose_reply {
                let Err(message) = result else {
                    panic!("lost reply must be uncertain")
                };
                assert!(message.contains("not confirmed"));
                assert!(message.contains("Check Your jobs"));
            } else {
                assert!(matches!(result, Ok(Answer::TestPage(1))));
            }
            let jobs: serde_json::Value =
                serde_json::from_slice(&std::fs::read(fixture.root.join("jobs.json")).unwrap())
                    .unwrap();
            assert_eq!(jobs.as_array().unwrap().len(), 1);
            let settings = &jobs[0]["options"];
            assert_eq!(settings["copies"], 1);
            assert_eq!(settings["media"], "iso_a4_210x297mm");
            assert_eq!(settings["print-color-mode"], "color");
            assert_eq!(settings["sides"], "one-sided");
            assert_eq!(
                std::fs::read(fixture.root.join("document-1.pdf")).unwrap(),
                crate::pages::printers::test_page::render(210.0, 297.0)
            );
        }
    }

    #[test]
    fn administration_keeps_collision_partial_creation_and_lost_reply_distinct() {
        let error = |kind, created, detail: &str| AdministrationError {
            kind,
            created,
            detail: detail.into(),
        };
        let collision =
            administration_error(error(AdministrationFailure::Collision, false, ""), false);
        assert!(collision.contains("already exists"));
        let partial = administration_error(
            error(AdministrationFailure::Uncertain, true, "Driver unavailable"),
            false,
        );
        assert!(partial.contains("queue was added"));
        assert!(partial.contains("Driver unavailable"));
        let uncertain =
            administration_error(error(AdministrationFailure::Uncertain, false, ""), true);
        assert!(uncertain.contains("removal was not confirmed"));
        let refusal = administration_error(
            error(AdministrationFailure::Unauthorized, false, "Not authorized"),
            true,
        );
        assert!(refusal.contains("Could not remove"));
        assert!(refusal.contains("Not authorized"));
    }

    #[test]
    fn german_service_detail_is_opaque_and_survives_live_language_changes() {
        use seeddesk_locale::Language;
        let raw = "  Save {detail} é\n".repeat(700);
        let message = administration_error(
            AdministrationError {
                kind: AdministrationFailure::Refused,
                created: false,
                detail: raw.clone(),
            },
            false,
        );
        let german = message.for_language(Language::German);
        assert!(german.starts_with("Der Drucker konnte nicht hinzugefügt werden."));
        assert!(german.ends_with(&raw));
        assert!(message.for_language(Language::English).ends_with(&raw));
    }

    #[test]
    fn adding_checks_the_exact_queue_even_when_inventory_omits_it() {
        let fixture = crate::pages::printers::printing_fixture::Fixture::new();
        seeddesk_atomic_file::write(fixture.root.join("hide-inventory"), b"").unwrap();
        let client = fixture.client();
        assert!(client.snapshot().unwrap().printers.is_empty());
        assert!(ensure_new_queue(&client, "Fixture")
            .unwrap_err()
            .contains("already exists"));
        seeddesk_atomic_file::write(fixture.root.join("gone"), b"").unwrap();
        assert!(ensure_new_queue(&client, "Fixture").is_ok());
        std::fs::remove_file(fixture.root.join("cups.sock")).unwrap();
        assert!(ensure_new_queue(&client, "Fixture").is_err());
        assert!(ensure_new_queue(&client, "../invalid").is_err());
    }
}

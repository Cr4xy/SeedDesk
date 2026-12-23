//! File-manager intents executed via normal browser navigation (cancelling search), binding listing
//! ID before applying Selection. Manual selection/navigation retires pending selection; active
//! mutation/consent dialogs defer intents and are never dismissed here.

use crate::{desktop_service, file_properties};
pub use seeddesk_ui::file_manager::{Event, Intent, Kind, Reply, Request, SERVICE, VERSION};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Navigate {
        correlation: u64,
        directory: PathBuf,
        show_hidden: bool,
        startup_id: String,
    },
    Properties(file_properties::Request),
    Deferred,
    Ignored,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub correlation: u64,
    /// Indices in the exact, fully published row projection passed to listed.
    pub rows: Vec<usize>,
    /// Clear an automatic landing even when no requested target exists.
    pub clear_automatic_selection: bool,
    pub missing: Vec<PathBuf>,
    pub error: Option<String>,
}

/// The bounded protocol input for a worker to resolve against a complete view.
/// It contains requested paths, never a copy of that view's rows.
pub(crate) struct Targets {
    pub paths: Vec<PathBuf>,
    pub clear_automatic_selection: bool,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Controller {
    newest: u64,
    deferred: Option<Intent>,
    pending: Option<(Intent, Option<u64>)>,
}

impl Controller {
    /// Accept only a strictly newer valid intent. Duplicate relay events never
    /// repeat navigation, metadata reads or token redemption.
    pub fn receive(&mut self, intent: Intent, dialog_live: bool) -> Effect {
        if !intent.valid() || intent.correlation <= self.newest {
            return Effect::Ignored;
        }
        self.newest = intent.correlation;
        self.pending = None;
        self.deferred = None;
        if dialog_live {
            self.deferred = Some(intent);
            return Effect::Deferred;
        }
        self.begin(intent)
    }

    pub fn resume(&mut self, dialog_live: bool) -> Effect {
        if dialog_live {
            return Effect::Deferred;
        }
        self.deferred
            .take()
            .map_or(Effect::Ignored, |intent| self.begin(intent))
    }

    fn begin(&mut self, intent: Intent) -> Effect {
        if intent.kind == Kind::Properties {
            return Effect::Properties(file_properties::Request {
                lifetime: intent.correlation,
                paths: intent
                    .selection
                    .iter()
                    .filter_map(|p| seeddesk_ui::file_manager::path(p))
                    .collect(),
            });
        }
        let directory =
            seeddesk_ui::file_manager::path(&intent.directory).expect("valid directory");
        let show_hidden = intent.selection.iter().any(|path| {
            seeddesk_ui::file_manager::path(path)
                .and_then(|p| p.file_name().map(std::ffi::OsStr::to_os_string))
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
        });
        let effect = Effect::Navigate {
            correlation: intent.correlation,
            directory,
            show_hidden,
            startup_id: seeddesk_ui::file_manager::activation_token(&intent.startup_id)
                .unwrap_or_default()
                .into(),
        };
        self.pending = Some((intent, None));
        effect
    }

    /// Bind after normal navigation has assigned its new directory listing ID.
    pub fn bind_listing(&mut self, correlation: u64, listing: u64) -> bool {
        let Some((intent, epoch)) = self.pending.as_mut() else {
            return false;
        };
        if intent.correlation != correlation || listing == 0 {
            return false;
        }
        *epoch = Some(listing);
        true
    }

    fn take_matching_listing(
        &mut self,
        listing: u64,
        directory: &std::path::Path,
    ) -> Option<(Intent, Vec<PathBuf>)> {
        let (intent, epoch) = self.pending.as_ref()?;
        if *epoch != Some(listing) || directory.as_os_str().as_encoded_bytes() != intent.directory {
            return None;
        }
        let (intent, _) = self.pending.take().expect("matching listing");
        let targets = intent
            .selection
            .iter()
            .filter_map(|p| seeddesk_ui::file_manager::path(p))
            .collect();
        Some((intent, targets))
    }

    /// rows must be the published filtered projection; matching uses raw paths, never lossy display
    /// names.
    pub fn listed(
        &mut self,
        listing: u64,
        directory: &std::path::Path,
        rows: Result<&[PathBuf], &str>,
    ) -> Option<Selection> {
        let (intent, targets) = self.take_matching_listing(listing, directory)?;
        let mut selected = Vec::new();
        let mut missing = Vec::new();
        match rows {
            Ok(rows) => {
                for target in targets {
                    if let Some(index) = rows.iter().position(|p| p == &target) {
                        selected.push(index);
                    } else {
                        missing.push(target);
                    }
                }
                Some(Selection {
                    correlation: intent.correlation,
                    rows: selected,
                    clear_automatic_selection: intent.kind == Kind::Items,
                    missing,
                    error: None,
                })
            }
            Err(reason) => Some(Selection {
                correlation: intent.correlation,
                rows: Vec::new(),
                clear_automatic_selection: true,
                missing: targets,
                error: Some(reason.into()),
            }),
        }
    }

    /// Consume the matching navigation's input without materializing its view.
    /// The prepared-listing worker resolves these exact raw paths off-thread.
    pub(crate) fn listed_targets(
        &mut self,
        listing: u64,
        directory: &std::path::Path,
        outcome: Result<(), &str>,
    ) -> Option<Targets> {
        let (intent, paths) = self.take_matching_listing(listing, directory)?;
        Some(Targets {
            paths,
            clear_automatic_selection: intent.kind == Kind::Items || outcome.is_err(),
            error: outcome.err().map(str::to_owned),
        })
    }

    /// Call from explicit selection and navigation, including a new search.
    /// Refresh completions cannot later overrule the person's newer choice.
    pub fn manual_change(&mut self) {
        self.pending = None;
        self.deferred = None;
    }

    pub fn cancel(&mut self, correlation: u64) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(i, _)| i.correlation == correlation)
        {
            self.pending = None;
        }
        if self
            .deferred
            .as_ref()
            .is_some_and(|i| i.correlation == correlation)
        {
            self.deferred = None;
        }
    }
}

/// One subscription thread. Drop ends the actual socket, including any fork's
/// inherited copy. The host sends acknowledgments on a worker after accepting
/// each intent, and owns its GUI-loop callback; no GUI dependency is required.
pub struct Listener {
    state: Arc<Mutex<Listening>>,
}
#[derive(Default)]
struct Listening {
    stopped: bool,
    hang_up: Option<desktop_service::HangUp>,
}

impl Listener {
    pub fn start(
        ticket: Option<String>,
        send: impl Fn(Event) -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let state = Arc::new(Mutex::new(Listening::default()));
        let watching = state.clone();
        std::thread::Builder::new()
            .name("file-manager-intents".into())
            .spawn(move || {
                let unavailable = |reason| Event::Unavailable {
                    version: VERSION,
                    reason,
                };
                if let Some(ticket) = ticket {
                    let claim = Request::Claim {
                        service: SERVICE.into(),
                        version: VERSION,
                        ticket,
                    };
                    match call_service(&claim) {
                        Ok(Reply::Intent { version, intent })
                            if version == VERSION && intent.valid() =>
                        {
                            if !send(Event::Files { version, intent }) {
                                return;
                            }
                        }
                        Ok(Reply::Unavailable { reason, .. }) | Err(reason) => {
                            send(unavailable(reason));
                            return;
                        }
                        _ => {
                            send(unavailable(
                                crate::explorer_locale::text(
                                    "The desktop returned an invalid file-manager claim.",
                                )
                                .into(),
                            ));
                            return;
                        }
                    }
                }
                let request = Request::Subscribe {
                    service: SERVICE.into(),
                    version: VERSION,
                };
                let body = serde_json::to_vec(&request).expect("serialize bounded subscription");
                let mut subscription = match desktop_service::subscribe(&body) {
                    Ok(subscription) => subscription,
                    Err(reason) => {
                        send(unavailable(reason));
                        return;
                    }
                };
                {
                    let mut state = watching.lock().unwrap_or_else(|e| e.into_inner());
                    if state.stopped {
                        return;
                    }
                    let Ok(hang_up) = subscription.hang_up_handle() else {
                        return;
                    };
                    state.hang_up = Some(hang_up);
                }
                while let Ok(body) = subscription.next_message() {
                    let Ok(event) = serde_json::from_slice::<Event>(body) else {
                        break;
                    };
                    let valid = match &event {
                        Event::Ready { version }
                        | Event::Cancelled { version, .. }
                        | Event::Unavailable { version, .. } => *version == VERSION,
                        Event::Files { version, intent } => *version == VERSION && intent.valid(),
                    };
                    if !valid || !send(event) {
                        break;
                    }
                }
            })?;
        Ok(Self { state })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stopped = true;
        if let Some(hang_up) = state.hang_up.take() {
            hang_up.hang_up();
        }
    }
}

fn call_service(request: &Request) -> Result<Reply, String> {
    let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let reply = desktop_service::call(&body)?;
    serde_json::from_slice(&reply).map_err(|e| e.to_string())
}

/// Run on a worker. The reply confirms receipt by this authenticated instance,
/// not successful filesystem listing or properties presentation.
pub fn acknowledge(correlation: u64) -> Result<(), String> {
    match call_service(&Request::Acknowledge {
        service: SERVICE.into(),
        version: VERSION,
        correlation,
    })? {
        Reply::Finished { version } if version == VERSION => Ok(()),
        Reply::Unavailable { reason, .. } => Err(reason),
        _ => Err(crate::explorer_locale::text(
            "The desktop returned an invalid file-manager acknowledgment.",
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    fn intent(correlation: u64, paths: &[&[u8]]) -> Intent {
        let mut i = seeddesk_ui::file_manager::batches(
            Kind::Items,
            paths.iter().map(|p| p.to_vec()).collect(),
            "",
        )
        .unwrap()
        .remove(0);
        i.correlation = correlation;
        i
    }
    #[test]
    fn reveal_selects_exact_hidden_byte_paths_and_reports_missing_targets() {
        let mut controller = Controller::default();
        assert!(matches!(
            controller.receive(intent(1, &[b"/a/.\xff", b"/a/missing"]), false),
            Effect::Navigate {
                show_hidden: true,
                ..
            }
        ));
        assert!(controller.bind_listing(1, 7));
        let rows = [
            "/a/unrelated".into(),
            PathBuf::from(std::ffi::OsStr::from_bytes(b"/a/.\xff")),
        ];
        let selected = controller
            .listed(7, std::path::Path::new("/a"), Ok(&rows))
            .unwrap();
        assert_eq!(selected.rows, [1]);
        assert_eq!(selected.missing, [PathBuf::from("/a/missing")]);
        assert!(selected.clear_automatic_selection);
    }
    #[test]
    fn stale_listings_intents_and_manual_choices_cannot_redirect_a_reveal() {
        let mut c = Controller::default();
        c.receive(intent(1, &[b"/a/first"]), false);
        c.bind_listing(1, 7);
        c.receive(intent(2, &[b"/a/second"]), false);
        c.bind_listing(2, 8);
        assert!(c.listed(7, std::path::Path::new("/a"), Ok(&[])).is_none());
        assert_eq!(c.receive(intent(1, &[b"/a/first"]), false), Effect::Ignored);
        c.manual_change();
        assert!(c.listed(8, std::path::Path::new("/a"), Ok(&[])).is_none());
    }
    #[test]
    fn dialogs_defer_intents_and_only_latest_request_resumes() {
        let mut c = Controller::default();
        assert_eq!(c.receive(intent(1, &[b"/a/one"]), true), Effect::Deferred);
        assert_eq!(c.receive(intent(2, &[b"/b/two"]), true), Effect::Deferred);
        assert_eq!(c.resume(true), Effect::Deferred);
        assert!(
            matches!(c.resume(false), Effect::Navigate { correlation: 2, directory, .. } if directory == std::path::Path::new("/b"))
        );
    }
    #[test]
    fn unreadable_listing_clears_landing_and_properties_are_a_backend_handoff() {
        let mut c = Controller::default();
        c.receive(intent(1, &[b"/a/one"]), false);
        c.bind_listing(1, 5);
        let selection = c
            .listed(5, std::path::Path::new("/a"), Err("unreadable"))
            .unwrap();
        assert!(selection.rows.is_empty());
        assert!(selection.clear_automatic_selection);
        assert_eq!(selection.error.as_deref(), Some("unreadable"));
        let mut properties = intent(2, &[b"/a/one"]);
        properties.kind = Kind::Properties;
        assert!(matches!(
            c.receive(properties, false),
            Effect::Properties(file_properties::Request { lifetime: 2, .. })
        ));
    }
}

mod browser;
pub use browser::{Host, Update};

/// Bounded acknowledgments run independently of filesystem work and input.
/// One thread owns its request socket; dropping the host closes admission.
pub struct Acknowledgments {
    send: std::sync::mpsc::SyncSender<u64>,
}
impl Acknowledgments {
    pub fn spawn(done: impl Fn(u64, Result<(), String>) + Send + 'static) -> std::io::Result<Self> {
        let (send, incoming) = std::sync::mpsc::sync_channel(32);
        std::thread::Builder::new()
            .name("file-manager-ack".into())
            .spawn(move || {
                while let Ok(correlation) = incoming.recv() {
                    done(correlation, acknowledge(correlation));
                }
            })?;
        Ok(Self { send })
    }
    pub fn submit(&self, correlation: u64) -> Result<(), String> {
        self.send
            .try_send(correlation)
            .map_err(|_| "The file-manager acknowledgments are unavailable or full.".into())
    }
}

pub fn ticket_in(value: &str) -> Option<&str> {
    let suffix = value.strip_prefix(seeddesk_ui::file_manager::TICKET_PREFIX)?;
    (suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())).then_some(value)
}

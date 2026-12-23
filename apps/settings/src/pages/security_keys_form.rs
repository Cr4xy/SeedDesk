//! The Security Keys page: the security keys the person's account has
//! registered for the lock screen, registering another and removing one or
//! all of them, as a form over the key file pam_u2f reads
//! (`security_keys::file`).
//!
//! The page reads the file once it is shown and again after everything it
//! does. Registering runs `pamu2fcfg` on a worker (`security_keys::register`)
//! and the form looks at it every tenth of a second, so the page shows at
//! once when the key was touched; idle, the page asks nothing of anybody.

use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use seeddesk_control_ui::{Action, Model, Row, View};

use super::security_keys::file::{self, Key, Refusal, Registered};
use super::security_keys::register::{self, Answer};

use crate::service_locale::{format, plural, text};

/// Starts the name of the button that removes the one key the rest of it identifies.
const REMOVE_KEY: &str = "remove-key:";

/// What the page works on: the key file, the account whose line it changes,
/// and the program that registers a key. Tests name places of their own.
#[derive(Clone, Debug)]
pub(super) struct Places {
    pub file: Option<PathBuf>,
    pub user: Option<String>,
    pub program: PathBuf,
}

impl Places {
    fn of_session() -> Self {
        Self {
            file: file::session_path(),
            user: file::session_user(),
            program: PathBuf::from(register::PROGRAM),
        }
    }
}

pub(super) trait Job: Send {
    fn is_finished(&self) -> bool;
    fn join(self: Box<Self>) -> Answer;
}

impl Job for JoinHandle<Answer> {
    fn is_finished(&self) -> bool {
        JoinHandle::is_finished(self)
    }
    fn join(self: Box<Self>) -> Answer {
        (*self).join().unwrap_or(Answer::Failed(String::new()))
    }
}

/// Starts a registration with this program, stopping once the flag is raised.
pub(super) type Start = Box<dyn Fn(PathBuf, Arc<AtomicBool>) -> Option<Box<dyn Job>> + Send>;

struct Running {
    cancelled: Arc<AtomicBool>,
    job: Box<dyn Job>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Keys {
    Unread,
    Known(Vec<Key>),
    /// The file could not be read; the notice says why.
    Unknown,
}

impl Keys {
    fn known(&self) -> &[Key] {
        match self {
            Self::Known(keys) => keys,
            Self::Unread | Self::Unknown => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Notice {
    NoAccount,
    NoFolder,
    File(Refusal),
    Missing,
    /// With what `pamu2fcfg` said about it, or nothing.
    Failed(String),
    TimedOut,
    Unexpected,
    AlreadyRegistered,
    Attached(usize),
    Unchecked,
}

pub struct SecurityKeys {
    places: Places,
    start: Start,
    keys: Keys,
    running: Option<Running>,
    notice: Option<Notice>,
    /// **Remove all security keys** was pressed and waits for its second press.
    confirming: bool,
}

impl SecurityKeys {
    pub fn new() -> Self {
        Self::with(
            Places::of_session(),
            Box::new(|program, cancelled| {
                thread::Builder::new()
                    .name("settings-security-key".into())
                    .spawn(move || register::ask(&program, &cancelled))
                    .ok()
                    .map(|job| Box::new(job) as Box<dyn Job>)
            }),
        )
    }

    pub(super) fn with(places: Places, start: Start) -> Self {
        Self {
            places,
            start,
            keys: Keys::Unread,
            running: None,
            notice: None,
            confirming: false,
        }
    }

    fn target(&self) -> Option<(&std::path::Path, &str)> {
        Some((self.places.file.as_deref()?, self.places.user.as_deref()?))
    }

    /// Read which keys the account has. A failure stands in the notice;
    /// any other notice stays.
    fn read(&mut self) {
        let failure = match self.target() {
            None if self.places.user.is_none() => Err(Notice::NoAccount),
            None => Err(Notice::NoFolder),
            Some((path, user)) => file::keys(path, user).map_err(Notice::File),
        };
        match failure {
            Ok(keys) => self.keys = Keys::Known(keys),
            Err(notice) => {
                self.keys = Keys::Unknown;
                self.notice = Some(notice);
            }
        }
    }

    fn idle(&self) -> bool {
        self.running.is_none()
    }

    fn register(&mut self) {
        if !self.idle() || !matches!(self.keys, Keys::Known(_)) {
            return;
        }
        self.notice = None;
        let cancelled = Arc::new(AtomicBool::new(false));
        match (self.start)(self.places.program.clone(), Arc::clone(&cancelled)) {
            Some(job) => self.running = Some(Running { cancelled, job }),
            None => self.notice = Some(Notice::Failed(String::new())),
        }
    }

    /// Remove the one key `identity` names, or every key of the account. A button pressed for a
    /// key the page no longer lists removes nothing.
    fn remove(&mut self, identity: Option<&str>) {
        let listed = self
            .keys
            .known()
            .iter()
            .any(|key| identity.is_none_or(|identity| key.identity() == identity));
        if !self.idle() || !listed {
            return;
        }
        let removed = self.target().map(|(path, user)| match identity {
            Some(identity) => file::remove_key(path, user, identity),
            None => file::remove(path, user),
        });
        self.notice = match removed {
            Some(Err(refusal)) => Some(Notice::File(refusal)),
            _ => None,
        };
    }

    fn cancel(&mut self) {
        if let Some(running) = &self.running {
            running.cancelled.store(true, Ordering::Release);
        }
    }

    fn poll(&mut self) {
        if !self
            .running
            .as_ref()
            .is_some_and(|running| running.job.is_finished())
        {
            return;
        }
        let Some(running) = self.running.take() else {
            return;
        };
        let answer = running.job.join();
        // A cancellation the person asked for shows in the page itself and
        // says nothing; its key, if one was touched after all, is not added.
        if running.cancelled.load(Ordering::Acquire) {
            return;
        }
        self.notice = match answer {
            Answer::Credential(credential) => match self.target() {
                Some((path, user)) => match file::register(path, user, &credential) {
                    Ok(Registered::Added) => None,
                    Ok(Registered::AlreadyRegistered) => Some(Notice::AlreadyRegistered),
                    Err(refusal) => Some(Notice::File(refusal)),
                },
                None => Some(Notice::NoFolder),
            },
            Answer::Cancelled => None,
            Answer::Missing => Some(Notice::Missing),
            Answer::Failed(said) => Some(Notice::Failed(said)),
            Answer::TimedOut => Some(Notice::TimedOut),
            Answer::Unexpected => Some(Notice::Unexpected),
            Answer::Attached(count) => Some(Notice::Attached(count)),
            Answer::Unchecked => Some(Notice::Unchecked),
        };
    }
}

impl Default for SecurityKeys {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SecurityKeys {
    /// Closing the page stops a registration under way and waits the tenth
    /// of a second its worker takes to end `pamu2fcfg`. The form drops its
    /// model on its own worker, never on the window's thread.
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.cancelled.store(true, Ordering::Release);
            let _ = running.job.join();
        }
    }
}

fn notice_text(notice: &Notice) -> String {
    let text = match notice {
        Notice::NoAccount => text("Settings cannot tell which account it is running for."),
        Notice::NoFolder => text("Settings cannot find your configuration folder."),
        Notice::File(Refusal::Link) => text(
            "The security key file is a link to another file, so Settings leaves it as it is.",
        ),
        Notice::File(Refusal::NotRegular) => text(
            "The security key file is not an ordinary file, so Settings leaves it as it is.",
        ),
        Notice::File(Refusal::NotKeys) => text(
            "The security key file does not look like a list of security keys, so Settings leaves it as it is.",
        ),
        Notice::File(Refusal::Unreadable) => text("Settings could not read the security key file."),
        Notice::File(Refusal::Unwritable) => {
            text("Settings could not save the security key file.")
        }
        Notice::Missing => text(
            "Registering a security key needs the pamu2fcfg program. Install it from your system's packages.",
        ),
        Notice::Failed(said) => {
            let heading = text("The security key could not be registered. Press Register a security key, plug in your key right away, then touch it. You have 60 seconds in all.");
            if said.is_empty() {
                return heading.to_owned();
            }
            let said = format("pamu2fcfg said: {detail}", &[("detail", said)]);
            return [heading, &said].join("\n");
        }
        Notice::TimedOut => text("No security key was touched within 60 seconds. Try again."),
        Notice::Unexpected => text("pamu2fcfg answered in a way SeedDesk does not understand."),
        Notice::AlreadyRegistered => text("This security key is already registered."),
        Notice::Attached(count) => {
            return plural(
                "security.key.attached",
                *count as u64,
                &[("count", &count.to_string())],
            )
        }
        Notice::Unchecked => text("Settings could not check which plugged-in devices are security keys, so nothing was registered. Press Register a security key again. If this message comes back, Settings cannot register security keys on this computer."),
    };
    text.to_owned()
}

fn count_line(keys: &Keys) -> String {
    match keys {
        Keys::Unread => text("Reading the registered security keys…").to_owned(),
        Keys::Known(keys) if keys.is_empty() => text("No security key is registered.").to_owned(),
        Keys::Known(keys) => plural(
            "security.key.count",
            keys.len() as u64,
            &[("count", &keys.len().to_string())],
        ),
        Keys::Unknown => {
            text("Settings cannot tell which security keys are registered.").to_owned()
        }
    }
}

impl Model for SecurityKeys {
    fn view(&self) -> View {
        let idle = self.idle();
        let cancelled = self
            .running
            .as_ref()
            .is_some_and(|running| running.cancelled.load(Ordering::Acquire));
        let mut rows = vec![
            Row::text(
                "about",
                text("Registered security keys unlock the lock screen beside your password. They are kept for your account in ~/.config/Yubico/u2f_keys."),
            ),
            Row::heading("keys", text("Keys")),
            Row::text("keys:count", count_line(&self.keys)),
            Row::text(
                "unplug",
                text("Before you press Register a security key, unplug every security key, including ones already registered. Then plug in only the key you want to register."),
            ),
            Row::button(
                "register",
                text("Register a security key"),
                idle && matches!(self.keys, Keys::Known(_)),
            ),
            Row::button("cancel", text("Cancel"), !idle && !cancelled),
            Row::button("read-again", text("Read again"), idle),
            Row::button(
                "remove",
                text("Remove all security keys"),
                idle && !self.confirming && !self.keys.known().is_empty(),
            ),
            // Both stand here from the start, so asking moves nothing.
            Row::button(
                "remove:confirm",
                text("Yes, remove every security key"),
                idle && self.confirming,
            )
            .indented(),
            Row::button(
                "remove:keep",
                text("Keep the security keys"),
                idle && self.confirming,
            )
            .indented(),
        ];
        // The keys stand below the page's own buttons, so one that was registered or removed moves
        // none of those.
        for (index, key) in self.keys.known().iter().enumerate() {
            let named = |label| {
                format(
                    label,
                    &[("number", &(index + 1).to_string()), ("code", &key.code())],
                )
            };
            rows.push(Row::button(
                format!("{REMOVE_KEY}{}", key.identity()),
                named("Remove security key {number} ({code})"),
                idle,
            ));
        }
        // What is under way, below every control, so a line that comes or
        // goes moves none of them.
        if !idle {
            rows.push(Row::text(
                "progress",
                if cancelled {
                    text("Stopping…")
                } else {
                    text("Plug in your security key now, then touch it…")
                },
            ));
        }
        View {
            title: crate::localization::text("Security Keys").into(),
            rows,
            notice: self.notice.as_ref().map(notice_text),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        let confirmed = std::mem::take(&mut self.confirming);
        match id.as_str() {
            "register" => self.register(),
            "remove" => self.confirming = self.idle() && !self.keys.known().is_empty(),
            "remove:confirm" if confirmed => self.remove(None),
            "cancel" => self.cancel(),
            // Reading says anew whatever still stands in the way.
            "read-again" if self.idle() => self.notice = None,
            other => {
                if let Some(identity) = other.strip_prefix(REMOVE_KEY) {
                    self.remove(Some(identity));
                }
            }
        }
        self.poll();
        if self.idle() {
            self.read();
        }
    }

    fn refresh(&mut self) {
        self.poll();
        if self.idle() {
            self.read();
        }
    }

    fn refresh_within(&self) -> Option<Duration> {
        self.running.as_ref().map(|_| Duration::from_millis(100))
    }
}

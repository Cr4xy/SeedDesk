//! Shared OAuth CLI sign-in driver and account-reading helpers for providers
//! whose CLIs emit a browser OAuth URL and read an authorization code back on
//! stdin (Claude and Gemini).

use super::sign_in_network::SignInNetwork;
use super::*;
use crate::events::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use crate::terminate_process_tree;
use std::{
    marker::PhantomData,
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    thread,
    time::Duration,
};

const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);
/// How long the CLI is given to print the address to sign in at. It prints it
/// as soon as it has started, so this bound only decides how long a CLI that
/// never does is believed.
const SIGN_IN_ADDRESS_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a sign-in looks at its cancellation and the codes a person
/// typed, which are set in memory and announce nothing.
const SIGN_IN_LOOK_INTERVAL: Duration = Duration::from_millis(100);
const MAX_SIGN_IN_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_SIGN_IN_LINE_BYTES: usize = 8 * 1024;

/// Provider-specific hooks for an interactive OAuth CLI sign-in flow.
/// Sealed inside the private `oauth_login` module.
#[doc(hidden)]
pub trait OAuthCliLoginDriver: 'static {
    /// Kept alive until after the child process tree terminates.
    type ProcessGuard;

    const PROVIDER: AccountProvider;
    const ADDRESS_OFFER_WATCHDOG: seeddesk_core::clock::Watchdog;
    const SIGN_IN_WATCHDOG: seeddesk_core::clock::Watchdog;
    const DRAIN_WATCHDOG: seeddesk_core::clock::Watchdog;
    const ACCEPT_ADDRESS_ON_STDERR: bool;
    const REFUSAL_PREFIXES: &'static [&'static str];
    const CANCELLED_CLEANUP_FAIL: &'static str;
    const MISMATCH_CLEANUP_FAIL: &'static str;

    fn prepare_command(executable: &Path, home: &Path) -> Result<(Command, Self::ProcessGuard)>;
    fn validate_address(address: &str) -> Result<String>;
    fn validate_code(text: &str) -> Result<String>;
    fn redact_submitted_code(line: &mut String, code: &str);
    fn read_default_identity(store: &AccountsStore) -> Result<(String, Option<String>)>;
    fn read_profile_identity(home: &Path) -> Result<(String, Option<String>)>;
    fn read_connected_identity(home: &Path) -> Result<(String, String)>;
    fn read_profile_usage(
        store: &AccountsStore,
        executable: &Path,
        home: &Path,
    ) -> Result<(u64, Vec<UsageWindow>)>;
    fn clear_mismatched_sign_in(
        store: &AccountsStore,
        executable: &Path,
        home: &Path,
    ) -> Result<()>;
}

/// Refresh the stored identity of the default CLI login for duplicate-sign-in detection (falls back
/// to address if stale). Only reads the login, leaves the default account unchanged on error, and
/// no-ops if removed from the list.
pub(super) fn refresh_default_account(
    store: &AccountsStore,
    diagnostic_event: &str,
    read_default: impl FnOnce() -> Result<(String, Option<String>)>,
) {
    if store.read().is_ok_and(|accounts| !accounts.lists_default()) {
        return;
    }
    let refreshed = read_default().and_then(|(label, identity)| {
        store.update_account(DEFAULT_ACCOUNT, |account| {
            account.label = label;
            if identity.is_some() {
                account.identity = identity;
            }
        })
    });
    if let Err(error) = refreshed {
        let _ = crate::diagnostic_line(format!(
            "{diagnostic_event} detail={}\n",
            sanitize_usage_text(&format!("{error:#}"))
        ));
    }
}

fn basic_account_reading(
    probe_unix_ms: u64,
    label: String,
    identity: Option<String>,
    windows: Vec<UsageWindow>,
) -> AccountReading {
    AccountReading {
        probe_unix_ms,
        label,
        identity,
        windows,
        limit_resets_available: None,
        credits_balance: None,
        model_access: None,
        codex_capacity: None,
    }
}

/// Verify an added account's recorded identity after a usage probe and assemble
/// the resulting [`AccountReading`], falling back to the previously known label
/// and identity when the profile record could not be read.
pub(super) fn finish_account_reading(
    account: &ProviderAccount,
    is_added: bool,
    probe_unix_ms: u64,
    windows: Vec<UsageWindow>,
    recorded: Result<(String, Option<String>)>,
) -> Result<AccountReading> {
    if is_added {
        if let (Some(known), Ok((label, Some(signed_in)))) = (&account.identity, &recorded) {
            ensure!(
                known == signed_in,
                "This account's profile is signed in as {label} now · press Sign in again in Settings"
            );
        }
    }
    let (label, identity) = recorded.map_or_else(
        |_| (account.label.clone(), account.identity.clone()),
        |(label, identity)| (label, identity.or_else(|| account.identity.clone())),
    );
    Ok(basic_account_reading(
        probe_unix_ms,
        label,
        identity,
        windows,
    ))
}

/// Extract the sign-in `https://` URL from a CLI output line. Expects terminal control sequences
/// stripped first because terminal hyperlinks emit the URL twice wrapped in escape sequences.
pub(super) fn sign_in_address_in(line: &str) -> Option<&str> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    Some(
        rest.split(|c: char| c.is_whitespace() || c.is_control())
            .next()
            .unwrap_or(rest),
    )
}

pub(super) fn plain_terminal_text(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            if !character.is_control() {
                plain.push(character);
            }
            continue;
        }
        match characters.next() {
            // An operating-system command, such as a link, runs to its
            // terminator: BEL, or ESC followed by a backslash.
            Some(']') => {
                while let Some(next) = characters.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' && characters.peek() == Some(&'\\') {
                        characters.next();
                        break;
                    }
                }
            }
            // A control sequence, such as a colour, runs to its final byte.
            Some('[') => {
                for next in characters.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    plain
}

struct SignInLine {
    error: bool,
    text: String,
}

/// Drop::drop ends the process tree before fields drop in order (guard, then proxy/dir); must drop
/// on the worker thread so proxy workers never join on the UI thread.
struct SignInProcess<G = ()> {
    provider: &'static str,
    child: Child,
    input: ChildStdin,
    output: Option<Receiver<SignInLine>>,
    readers: Vec<thread::JoinHandle<()>>,
    _guard: G,
    _network: SignInNetwork,
}

impl<G> Drop for SignInProcess<G> {
    fn drop(&mut self) {
        drop(self.output.take());
        terminate_process_tree(&mut self.child);
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

impl<G> SignInProcess<G> {
    fn start<D: OAuthCliLoginDriver<ProcessGuard = G>>(
        executable: &Path,
        home: &Path,
    ) -> Result<Self> {
        let name = D::PROVIDER.label();
        let reader_name = format!("{}-sign-in-reader", D::PROVIDER.diagnostic_name());
        crate::verify_provider_executable(D::PROVIDER.backend(), executable)?;
        let (command, guard) = D::prepare_command(executable, home)?;
        // Every sign-in program runs in a network namespace of its own, so
        // the loopback it listens on is shared with no other account.
        let network = SignInNetwork::start()
            .with_context(|| format!("{name} could not start its sign-in"))?;
        let mut sandboxed = network
            .command(&command)
            .with_context(|| format!("{name} could not start its sign-in"))?;
        sandboxed
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = sandboxed
            .spawn_supervised()
            .with_context(|| format!("{name} could not start its sign-in"))?;
        let (sender, output) = mpsc::sync_channel(64);
        let mut readers = Vec::new();
        let mut started = || -> Result<ChildStdin> {
            for (error, stream) in [
                (
                    false,
                    Box::new(
                        child
                            .stdout
                            .take()
                            .with_context(|| format!("{name} sign-in has no output"))?,
                    ) as Box<dyn io::Read + Send>,
                ),
                (
                    true,
                    Box::new(
                        child
                            .stderr
                            .take()
                            .with_context(|| format!("{name} sign-in has no errors"))?,
                    ) as Box<dyn io::Read + Send>,
                ),
            ] {
                let sender = sender.clone();
                readers.push(
                    thread::Builder::new()
                        .name(reader_name.clone())
                        .spawn(move || read_sign_in_lines(stream, error, &sender))?,
                );
            }
            child
                .stdin
                .take()
                .with_context(|| format!("{name} sign-in has no input"))
        };
        match started() {
            Ok(input) => Ok(Self {
                provider: name,
                child,
                input,
                output: Some(output),
                readers,
                _guard: guard,
                _network: network,
            }),
            Err(error) => {
                drop(output);
                terminate_process_tree(&mut child);
                for reader in readers {
                    let _ = reader.join();
                }
                Err(error)
            }
        }
    }

    fn output(&self) -> &Receiver<SignInLine> {
        self.output
            .as_ref()
            .expect("a running sign-in retains its output")
    }

    fn submit(&mut self, code: &str) -> Result<()> {
        self.input
            .write_all(format!("{code}\n").as_bytes())
            .and_then(|()| self.input.flush())
            .with_context(|| {
                format!(
                    "{}'s sign-in stopped before it could take the code",
                    self.provider
                )
            })
    }

    fn exited(&mut self) -> Result<Option<ExitStatus>> {
        self.child
            .try_wait()
            .with_context(|| format!("{}'s sign-in could not be observed", self.provider))
    }

    /// Once both output streams closed only the exit is left to observe:
    /// wait for it, for as long as the sign-in looks at its cancellation and
    /// codes, which nothing announces.
    fn await_exit(&self) -> Result<()> {
        seeddesk_wait::Process::of_child(&self.child)
            .and_then(|process| process.wait(&seeddesk_wait::Once::after(SIGN_IN_LOOK_INTERVAL)))
            .map(drop)
            .with_context(|| format!("{}'s sign-in could not be observed", self.provider))
    }
}

/// Drains past byte limits so the child never blocks on a full pipe, and flushes trailing prompt
/// bytes without a newline at EOF.
fn read_sign_in_lines(
    stream: Box<dyn io::Read + Send>,
    error: bool,
    sender: &SyncSender<SignInLine>,
) {
    read_sign_in_output(stream, |line| {
        sender
            .send(SignInLine {
                error,
                text: String::from_utf8_lossy(line).into_owned(),
            })
            .is_ok()
    });
}

fn read_sign_in_output(mut stream: impl io::Read, mut send: impl FnMut(&[u8]) -> bool) {
    let mut pending = Vec::new();
    let mut remaining = MAX_SIGN_IN_OUTPUT_BYTES;
    let mut buffer = [0_u8; 4096];
    let mut emit = |pending: &mut Vec<u8>| {
        while pending.last() == Some(&b'\r') {
            pending.pop();
        }
        let connected = pending.is_empty() || send(pending);
        pending.clear();
        connected
    };
    loop {
        let read = match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for byte in &buffer[..read] {
            if remaining == 0 {
                continue;
            }
            remaining -= 1;
            if *byte == b'\n' {
                if !emit(&mut pending) {
                    return;
                }
            } else if pending.len() < MAX_SIGN_IN_LINE_BYTES {
                pending.push(*byte);
            }
            // Every raw byte counts, including delimiters and the discarded
            // suffix of a long line. Retire the last prefix exactly once.
            if remaining == 0 && !emit(&mut pending) {
                return;
            }
        }
    }
    emit(&mut pending);
}

fn append_sign_in_diagnostic(errors: &mut Vec<String>, text: &str) {
    let text = plain_terminal_text(text);
    if !text.trim().is_empty() {
        errors.push(text);
    }
}

/// Kept in private oauth_login so wildcard re-exports from provider modules do not expose them.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum ClaudeLoginDriver {}

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum GeminiLoginDriver {}

/// One OAuth CLI sign-in running for the Settings panel: into a new private
/// profile for an account being added, or into the profile of a listed
/// account being signed in again.
#[derive(Clone, Debug)]
pub struct OAuthCliLogin<D> {
    progress: Arc<seeddesk_wait::Shared<LoginProgress>>,
    cancel: Arc<LoginCancellation>,
    codes: SyncSender<String>,
    repairing: Option<String>,
    _driver: PhantomData<D>,
}

impl<D: OAuthCliLoginDriver> OAuthCliLogin<D> {
    /// Start signing in (`repairing = None` adds a new account in a fresh profile, kept only if not
    /// already listed; `Some(id)` re-authenticates in that account's own profile). Only the CLI
    /// writes or moves credentials inside a profile.
    pub fn start(
        store: AccountsStore,
        executable: PathBuf,
        repairing: Option<String>,
    ) -> Result<Self> {
        let name = D::PROVIDER.label();
        ensure!(
            store.provider == D::PROVIDER,
            "A {name} sign-in needs the {name} account list"
        );
        let (id, home) = match &repairing {
            Some(id) => {
                ensure!(
                    id != DEFAULT_ACCOUNT && store.read()?.account(id).is_some(),
                    "That {name} account is no longer present"
                );
                (id.clone(), store.profile(id)?)
            }
            None => store.prepare_profile()?,
        };
        let progress = Arc::new(seeddesk_wait::Shared::new(LoginProgress::Starting));
        let cancel = Arc::new(LoginCancellation(Arc::new(AtomicBool::new(false))));
        let (codes, received) = mpsc::sync_channel(4);
        let published = Arc::clone(&progress);
        let cancelled = Arc::clone(&cancel.0);
        let cleanup_home = repairing.is_none().then(|| home.clone());
        let repaired = repairing.clone();
        let spawned = thread::Builder::new()
            .name(format!("{}-sign-in", D::PROVIDER.diagnostic_name()))
            .spawn(move || {
                let attempt = SignInAttempt::<D> {
                    store: &store,
                    executable: &executable,
                    home: &home,
                    id: &id,
                    repairing: repaired.as_deref(),
                    published: &published,
                    cancelled: &cancelled,
                    codes: &received,
                    _driver: PhantomData,
                };
                let result = attempt.run();
                // A profile made for an account being added is removed
                // unless it became that listed account. A listed account's
                // own profile is never removed here.
                if repaired.is_none() && !matches!(&result, Ok(true)) {
                    let _ = fs::remove_dir_all(&home);
                }
                published.update(|progress| {
                    *progress = match result {
                        Ok(true) => LoginProgress::Connected,
                        Ok(false) => LoginProgress::Cancelled,
                        Err(error) => {
                            LoginProgress::Failed(sanitize_sign_in_failure(&error.to_string()))
                        }
                    }
                });
            });
        if let Err(error) = spawned {
            if let Some(home) = cleanup_home {
                let _ = fs::remove_dir_all(home);
            }
            return Err(error).with_context(|| format!("Start {name} sign-in"));
        }
        Ok(Self {
            progress,
            cancel,
            codes,
            repairing,
            _driver: PhantomData,
        })
    }

    /// A sign-in handle with no sign-in behind it, for the tests of what the
    /// panel offers while one runs.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test() -> Self {
        let (codes, _) = mpsc::sync_channel(4);
        Self {
            progress: Arc::new(seeddesk_wait::Shared::new(LoginProgress::Starting)),
            cancel: Arc::new(LoginCancellation(Arc::new(AtomicBool::new(false)))),
            codes,
            repairing: None,
            _driver: PhantomData,
        }
    }

    pub fn progress(&self) -> LoginProgress {
        self.progress.lock().clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn await_progress(
        &self,
        bound: &impl seeddesk_wait::Bound,
        condition: impl FnMut(&LoginProgress) -> bool,
    ) -> Option<LoginProgress> {
        self.progress
            .wait_until(bound, condition)
            .map(|progress| progress.clone())
    }

    pub fn cancel(&self) {
        self.cancel.0.store(true, Ordering::Release);
    }

    pub fn repairing(&self) -> Option<&str> {
        self.repairing.as_deref()
    }

    /// Hand the code the sign-in page showed to the waiting CLI. The code is
    /// a live credential: it goes to the CLI's input and nowhere else.
    pub fn submit_code(&self, text: &str) -> Result<()> {
        ensure!(
            matches!(self.progress(), LoginProgress::Waiting { .. }),
            "This sign-in is not waiting for a code."
        );
        let code = D::validate_code(text)?;
        match self.codes.try_send(code) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => bail!("The sign-in is still checking the last code."),
            Err(TrySendError::Disconnected(_)) => bail!("This sign-in has already ended."),
        }
    }
}

struct SignInAttempt<'a, D: OAuthCliLoginDriver> {
    store: &'a AccountsStore,
    executable: &'a Path,
    home: &'a Path,
    id: &'a str,
    repairing: Option<&'a str>,
    published: &'a seeddesk_wait::Shared<LoginProgress>,
    cancelled: &'a AtomicBool,
    codes: &'a Receiver<String>,
    _driver: PhantomData<D>,
}

impl<D: OAuthCliLoginDriver> SignInAttempt<'_, D> {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn retry_hint(&self) -> &'static str {
        if self.repairing.is_some() {
            "Press Sign in again to retry."
        } else {
            "Add the account again to retry."
        }
    }

    /// Sign in, and answer whether an account was connected or repaired.
    /// `Ok(false)` means the sign-in was cancelled.
    fn run(&self) -> Result<bool> {
        if self.cancelled() {
            return Ok(false);
        }
        let mut process = SignInProcess::start::<D>(self.executable, self.home)?;
        let result = self.run_process(&mut process);
        // Process must drop (terminate) before settle_identity so it cannot overwrite credentials
        // after inspection.
        drop(process);
        if let Some(repaired) = self.repairing {
            let completed = matches!(&result, Ok(true));
            let (label, identity) = self.settle_identity(repaired, completed)?;
            if completed {
                return self.read_repaired_usage(repaired, label, identity);
            }
        } else if matches!(&result, Ok(true)) {
            return self.connect();
        }
        result
    }

    fn run_process(&self, process: &mut SignInProcess<D::ProcessGuard>) -> Result<bool> {
        let mut submitted: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let address_deadline = D::ADDRESS_OFFER_WATCHDOG
            .deadline(crate::host_pressure::dilated(SIGN_IN_ADDRESS_TIMEOUT));
        let address = loop {
            if self.cancelled() {
                return Ok(false);
            }
            ensure!(
                !D::ADDRESS_OFFER_WATCHDOG.expired(address_deadline),
                "{} did not offer a sign-in address. {}",
                D::PROVIDER.label(),
                self.retry_hint()
            );
            if let Some(status) = process.exited()? {
                self.drain(process, &mut errors, &submitted);
                bail!(self.refusal(status, &errors));
            }
            match process.output().recv_timeout(SIGN_IN_LOOK_INTERVAL) {
                Ok(SignInLine { error, text }) => {
                    let text = plain_terminal_text(&text);
                    if !error || D::ACCEPT_ADDRESS_ON_STDERR {
                        if let Some(address) = sign_in_address_in(&text) {
                            break D::validate_address(address)?;
                        }
                    }
                    if error {
                        append_sign_in_diagnostic(&mut errors, &text);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => process.await_exit()?,
            }
        };
        self.published.update(|progress| {
            *progress = LoginProgress::Waiting {
                url: address,
                code: None,
            }
        });
        let deadline = D::SIGN_IN_WATCHDOG.deadline(SIGN_IN_TIMEOUT);
        let status = loop {
            if self.cancelled() {
                return Ok(false);
            }
            ensure!(
                !D::SIGN_IN_WATCHDOG.expired(deadline),
                "The sign-in timed out. {}",
                self.retry_hint()
            );
            if let Ok(code) = self.codes.try_recv() {
                process.submit(&code)?;
                submitted.push(code);
                self.published
                    .update(|progress| *progress = LoginProgress::Finishing);
            }
            if let Some(status) = process.exited()? {
                break status;
            }
            match process.output().recv_timeout(SIGN_IN_LOOK_INTERVAL) {
                Ok(SignInLine { error: true, text }) => {
                    append_sign_in_diagnostic(&mut errors, &text)
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => process.await_exit()?,
            }
        };
        self.drain(process, &mut errors, &submitted);
        ensure!(status.success(), "{}", self.refusal(status, &errors));
        self.published
            .update(|progress| *progress = LoginProgress::Finishing);
        Ok(true)
    }

    /// Keep the rest of what the CLI said, with every code it was given taken
    /// out: its failure text is what the person reads, and a code must not
    /// reach the panel or the journal through it.
    fn drain(
        &self,
        process: &SignInProcess<D::ProcessGuard>,
        errors: &mut Vec<String>,
        submitted: &[String],
    ) {
        let deadline = D::DRAIN_WATCHDOG.deadline(Duration::from_millis(500));
        loop {
            // The wait's own timeout only ends it early; the watchdog decides.
            let SignInLine { error, text } = match process
                .output()
                .recv_timeout(D::DRAIN_WATCHDOG.remaining(deadline))
            {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) if !D::DRAIN_WATCHDOG.expired(deadline) => continue,
                Err(_) => break,
            };
            if error {
                append_sign_in_diagnostic(errors, &text);
            }
        }
        for line in errors.iter_mut() {
            for code in submitted {
                *line = line.replace(code.as_str(), "…");
                D::redact_submitted_code(line, code);
            }
        }
    }

    fn refusal(&self, status: ExitStatus, errors: &[String]) -> String {
        let reason = errors
            .iter()
            .rev()
            .map(|line| line.trim())
            .find_map(|line| {
                D::REFUSAL_PREFIXES
                    .iter()
                    .find_map(|prefix| line.strip_prefix(prefix))
            })
            .or_else(|| {
                errors
                    .iter()
                    .rev()
                    .map(|line| line.trim())
                    .find(|line| !line.is_empty())
            })
            .map(|reason| sanitize_usage_text(reason.trim()))
            .filter(|reason| !reason.is_empty())
            .unwrap_or_else(|| format!("it ended with {status}"));
        format!(
            "{} sign-in did not complete ({reason}). {}",
            D::PROVIDER.label(),
            self.retry_hint()
        )
    }

    fn connect(&self) -> Result<bool> {
        let (label, identity) = D::read_connected_identity(self.home)?;
        if self.cancelled() {
            return Ok(false);
        }
        // Usage is advisory. A failed or empty meter must not discard a
        // successful sign-in; the ordinary usage poller can refresh it later.
        let usage = D::read_profile_usage(self.store, self.executable, self.home);
        if self.cancelled() {
            return Ok(false);
        }
        // The duplicate check below compares this sign-in against what the
        // default account is known to be, which is one small file read.
        refresh_default_account(
            self.store,
            &format!(
                "mutator_{}_default_account_unrefreshed",
                D::PROVIDER.diagnostic_name()
            ),
            || D::read_default_identity(self.store),
        );
        let mut account = ProviderAccount {
            id: self.id.to_owned(),
            label,
            identity: Some(identity),
            ..ProviderAccount::default_account(D::PROVIDER.label())
        };
        match usage {
            Ok((probe_unix_ms, windows)) => account.usage.record_reading(windows, probe_unix_ms),
            Err(error) => account
                .usage
                .record_failure(sanitize_usage_text(&error.to_string()), now_unix_ms()),
        }
        if self.cancelled() {
            return Ok(false);
        }
        self.store.register(account)?;
        Ok(true)
    }

    /// Check the listed identity after the sign-in process has been reaped.
    /// An interrupted matching attempt is not proof that its sign-in works.
    fn settle_identity(&self, repaired: &str, completed: bool) -> Result<(String, Option<String>)> {
        let name = D::PROVIDER.label();
        let accounts = self.store.read()?;
        let account = accounts
            .account(repaired)
            .with_context(|| format!("That {name} account is no longer present"))?;
        let recorded = D::read_profile_identity(self.home);
        let (label, identity) = match recorded {
            Ok((label, Some(identity))) => (label, Some(identity)),
            _ => {
                self.store.note_signed_out(repaired, now_unix_ms())?;
                bail!(
                    "Mutator could not confirm which {name} account {} is signed in to after the last sign-in stopped. Use Sign in again on it in Mutator Settings.",
                    account.display_name()
                );
            }
        };
        if account.identity.is_some() && account.identity != identity {
            let cleared = D::clear_mismatched_sign_in(self.store, self.executable, self.home);
            self.store.note_signed_out(repaired, now_unix_ms())?;
            if let Err(error) = cleared {
                if self.cancelled() {
                    bail!(
                        "Sign-in cancelled. {} was left signed in to another {name} account, and {}: {error}. It will not be used until you sign it in again.",
                        account.display_name(),
                        D::CANCELLED_CLEANUP_FAIL
                    );
                }
                bail!(
                    "This sign-in is {label}, not {}, and {}: {error}. Use Sign in again on it in Mutator Settings.",
                    account.display_name(),
                    D::MISMATCH_CLEANUP_FAIL
                );
            }
            bail!(
                "This sign-in is {label}, not {}. Press Sign in again and sign in as {} instead.",
                account.display_name(),
                account.display_name()
            );
        }
        if completed {
            self.store.update_account(repaired, |account| {
                account.signed_out = None;
                account.model_refusals.clear();
            })?;
        }
        Ok((label, identity))
    }

    fn read_repaired_usage(
        &self,
        repaired: &str,
        label: String,
        identity: Option<String>,
    ) -> Result<bool> {
        if self.cancelled() {
            return Ok(false);
        }
        let usage = D::read_profile_usage(self.store, self.executable, self.home);
        if self.cancelled() {
            return Ok(false);
        }
        self.store.record_reading(
            repaired,
            usage.map(|(probe_unix_ms, windows)| {
                basic_account_reading(probe_unix_ms, label, identity, windows)
            }),
        )?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn sign_in_accounts_for_raw_bytes_and_emits_the_last_prefix_once() {
        for prefix in [
            vec![b'\n'; MAX_SIGN_IN_OUTPUT_BYTES],
            vec![b'\r'; MAX_SIGN_IN_OUTPUT_BYTES],
        ] {
            let mut bytes = prefix;
            bytes.extend_from_slice(b"must not be sent\n");
            let mut records = Vec::new();
            let mut input = io::Cursor::new(bytes);
            read_sign_in_output(&mut input, |line| {
                records.push(line.to_vec());
                true
            });
            assert!(records.is_empty());
            assert_eq!(
                input.position(),
                input.get_ref().len() as u64,
                "always drain"
            );
        }
        let mut bytes = vec![b'x'; MAX_SIGN_IN_OUTPUT_BYTES + 100];
        bytes.extend_from_slice(b"\nmore\n");
        let mut records = Vec::new();
        read_sign_in_output(io::Cursor::new(bytes), |line| {
            records.push(line.to_vec());
            true
        });
        assert_eq!(records, vec![vec![b'x'; MAX_SIGN_IN_LINE_BYTES]]);
        let mut records = Vec::new();
        read_sign_in_output(io::Cursor::new(b"\n\r\nfirst\r\nlast"), |line| {
            records.push(line.to_vec());
            true
        });
        assert_eq!(records, [b"first".to_vec(), b"last".to_vec()]);
        let mut errors = Vec::new();
        for line in ["", "\r", "\x1b[31m\x1b[0m", "reason"] {
            append_sign_in_diagnostic(&mut errors, line);
        }
        assert_eq!(errors, ["reason"]);
    }

    #[test]
    fn dropping_sign_in_disconnects_a_saturated_channel_before_joining_readers() {
        let mut child = Command::new("/usr/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let (sender, output) = mpsc::sync_channel(64);
        for _ in 0..64 {
            assert!(sender
                .try_send(SignInLine {
                    error: false,
                    text: "queued".to_owned()
                })
                .is_ok());
        }
        let finished = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&finished);
        let reader = thread::spawn(move || {
            read_sign_in_lines(
                Box::new(io::Cursor::new(b"one more line\n")),
                false,
                &sender,
            );
            observed.store(true, Ordering::Release);
        });
        let process = SignInProcess {
            provider: "Claude",
            child,
            input,
            output: Some(output),
            readers: vec![reader],
            _guard: (),
            _network: SignInNetwork::start().unwrap(),
        };
        drop(process);
        assert!(finished.load(Ordering::Acquire));
    }

    #[test]
    fn a_disconnected_sign_in_reader_stops_at_the_first_failed_send() {
        struct OneLine(bool);
        impl io::Read for OneLine {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                assert!(!self.0, "a disconnected reader must not read again");
                self.0 = true;
                buffer[..2].copy_from_slice(b"x\n");
                Ok(2)
            }
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        read_sign_in_lines(Box::new(OneLine(false)), false, &sender);
    }
}

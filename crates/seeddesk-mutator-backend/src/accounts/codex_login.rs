use super::*;
use crate::events::mpsc::{self, Receiver, RecvTimeoutError};
use crate::{
    codex_usage_reading, isolated_auxiliary_command, read_bounded_agent_line, response_error,
    send_json_line, spawn_parent_fenced_sandbox_child, terminate_process_tree, CodexUsageReading,
    MAX_USAGE_PROTOCOL_MESSAGE_BYTES,
};
use serde_json::{json, Value};
use std::{
    io::BufReader,
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const ACCOUNT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a completed sign-in is given to become a readable account. The
/// observed gap is milliseconds; this bound only decides how long an
/// app-server that never installs the credentials is believed.
const ACCOUNT_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
const CODEX_ACCOUNT_READ: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.codex_account_read");
const CODEX_ACCOUNT_SETTLE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.codex_account_settle");
const CODEX_SIGN_IN: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.codex_sign_in");
const ACCOUNT_SETTLE_INTERVAL: Duration = Duration::from_millis(20);
/// How long a cancelled sign-in may take to stop: it notices within one
/// receive interval, then asks its app-server once which account it holds.
const SIGN_IN_END_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ACCOUNT_DIAGNOSTIC_BYTES: usize = 64 * 1024;
pub const CODEX_SIGN_IN_URL: &str = "https://auth.openai.com/codex/device";

/// One account-only app-server connection. It never starts a model thread.
struct AccountClient {
    child: Child,
    input: ChildStdin,
    lines: Receiver<Result<String, String>>,
    reader: Option<thread::JoinHandle<()>>,
    diagnostics: Option<crate::workspace::BoundedCommandReader>,
    stop_diagnostics: Arc<seeddesk_wait::Flag>,
    next: u64,
    pending: Vec<Value>,
}

impl Drop for AccountClient {
    fn drop(&mut self) {
        terminate_process_tree(&mut self.child);
        self.stop_diagnostics.raise();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(diagnostics) = self.diagnostics.take() {
            let _ = diagnostics.join();
        }
    }
}

impl AccountClient {
    fn start(executable: &Path, home: &Path, managed: bool) -> Result<Self> {
        crate::verify_provider_executable(crate::Backend::Codex, executable)?;
        let stop_diagnostics = Arc::new(seeddesk_wait::Flag::new()?);
        let mut command = Command::new(executable);
        if managed {
            command.args(CODEX_FILE_CREDENTIALS);
        }
        command
            .arg("app-server")
            // Avoid inheriting a removed or foreign-mount cwd from the Mutator.
            .current_dir("/")
            .env("CODEX_HOME", home)
            .env("PATH", crate::provider_search_path(executable)?);
        let mut isolated = isolated_auxiliary_command(&command)?;
        isolated
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = spawn_parent_fenced_sandbox_child(&mut isolated)
            .context("Codex could not start the account connection")?;
        let input = child
            .stdin
            .take()
            .context("Codex has no account request pipe")?;
        let output = child
            .stdout
            .take()
            .context("Codex has no account response pipe")?;
        let diagnostics = match crate::spawn_bounded_command_reader(
            child
                .stderr
                .take()
                .context("Codex has no account diagnostic pipe")?,
            MAX_ACCOUNT_DIAGNOSTIC_BYTES,
            "codex-account",
            Arc::clone(&stop_diagnostics),
        ) {
            Ok(diagnostics) => diagnostics,
            Err(error) => {
                terminate_process_tree(&mut child);
                return Err(error);
            }
        };
        let (sender, lines) = mpsc::sync_channel(16);
        let reader = thread::Builder::new()
            .name("codex-account-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                let mut bytes = Vec::new();
                loop {
                    let result = match read_bounded_agent_line(
                        &mut reader,
                        &mut bytes,
                        MAX_USAGE_PROTOCOL_MESSAGE_BYTES,
                    ) {
                        Ok(0) => return,
                        Ok(_) => {
                            String::from_utf8(bytes.clone()).map_err(|error| error.to_string())
                        }
                        Err(error) => Err(error.to_string()),
                    };
                    let failed = result.is_err();
                    if sender.try_send(result).is_err() || failed {
                        return;
                    }
                }
            });
        let reader = match reader {
            Ok(reader) => reader,
            Err(error) => {
                terminate_process_tree(&mut child);
                stop_diagnostics.raise();
                let _ = diagnostics.join();
                return Err(error.into());
            }
        };
        let mut client = Self {
            child,
            input,
            lines,
            reader: Some(reader),
            diagnostics: Some(diagnostics),
            stop_diagnostics,
            next: 0,
            pending: Vec::new(),
        };
        client.call("initialize", json!({"clientInfo": {"name": "seeddesk_mutator", "version": env!("CARGO_PKG_VERSION")}, "capabilities": {"experimentalApi": true}}))?;
        send_json_line(
            &mut client.input,
            &json!({"method": "initialized", "params": {}}),
        )?;
        Ok(client)
    }

    fn receive(&mut self, duration: Duration) -> Result<Option<Value>> {
        match self.lines.recv_timeout(duration) {
            Ok(Ok(line)) => Ok(Some(
                serde_json::from_str(&line).context("Codex sent an unreadable account response")?,
            )),
            Ok(Err(error)) => bail!("Could not read the Codex account response: {error}"),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                // Use the bounded stderr prefix already drained even if a descendant keeps the pipe
                // open.
                self.stop_diagnostics.raise();
                let detail = self
                    .diagnostics
                    .take()
                    .and_then(|reader| reader.join().ok())
                    .and_then(Result::ok)
                    .map(|(bytes, _overflow)| {
                        sanitize_usage_text(String::from_utf8_lossy(&bytes).trim())
                    })
                    .filter(|detail| !detail.is_empty())
                    .map_or_else(String::new, |detail| format!(": {detail}"));
                bail!("Codex closed the account connection{detail}")
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        send_json_line(
            &mut self.input,
            &json!({"method": method, "id": self.next, "params": params}),
        )?;
        let deadline = CODEX_ACCOUNT_READ.deadline(ACCOUNT_READ_TIMEOUT);
        loop {
            let Some(message) = self.receive(CODEX_ACCOUNT_READ.remaining(deadline))? else {
                // The wait's own timeout only ends it early; the watchdog decides.
                if !CODEX_ACCOUNT_READ.expired(deadline) {
                    continue;
                }
                bail!("Codex did not answer the account request in time");
            };
            if message.get("method").is_none()
                && message.get("id").and_then(Value::as_u64) == Some(self.next)
            {
                if let Some(error) = response_error(&message) {
                    bail!("{error}");
                }
                return message
                    .get("result")
                    .cloned()
                    .context("Codex omitted the account result");
            }
            ensure!(
                self.pending.len() < 64,
                "Codex sent too many unrelated account messages"
            );
            self.pending.push(message);
        }
    }

    /// Returns the profile's signed-in account, or `None` when unsigned. `account` is nullable
    /// rather than optional in the protocol, so JSON `null` means signed-out and must not be
    /// treated as an unknown account type.
    fn account(&mut self) -> Result<Option<Value>> {
        Ok(self
            .call("account/read", json!({"refreshToken": false}))?
            .get("account")
            .filter(|account| !account.is_null())
            .cloned())
    }

    /// account/login/completed arrives before credentials are installed (account/read returns null
    /// until account/updated); Ok(None) means cancelled.
    fn settled_account(&mut self, cancelled: &AtomicBool) -> Result<Option<Value>> {
        let deadline = CODEX_ACCOUNT_SETTLE.deadline(ACCOUNT_SETTLE_TIMEOUT);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            if let Some(account) = self.account()? {
                return Ok(Some(account));
            }
            ensure!(
                !CODEX_ACCOUNT_SETTLE.expired(deadline),
                "Codex completed the sign-in but never reported the account it signed in"
            );
            // The app-server says when it installed the credentials, with
            // `account/updated`: read the account again once it did.
            self.await_account_update(deadline, cancelled)?;
        }
    }

    /// Waits until the app-server announces `account/updated`, the sign-in
    /// is cancelled, or `deadline` passes. Cancellation is a flag in memory,
    /// looked at between messages and at least every settle interval.
    fn await_account_update(&mut self, deadline: Instant, cancelled: &AtomicBool) -> Result<()> {
        loop {
            if let Some(index) = self.pending.iter().position(is_account_update) {
                self.pending.remove(index);
                return Ok(());
            }
            if cancelled.load(Ordering::Acquire) || CODEX_ACCOUNT_SETTLE.expired(deadline) {
                return Ok(());
            }
            let wait = CODEX_ACCOUNT_SETTLE
                .remaining(deadline)
                .min(ACCOUNT_SETTLE_INTERVAL);
            if let Some(message) = self.receive(wait)? {
                ensure!(
                    self.pending.len() < 64,
                    "Codex sent too many unrelated account messages"
                );
                self.pending.push(message);
            }
        }
    }

    fn identity(&mut self, home: &Path) -> Result<(String, Option<String>)> {
        let account = self
            .account()?
            .context("Codex has no account signed in on this profile")?;
        account_label_and_identity(home, &account)
    }

    fn usage(&mut self) -> Result<CodexUsageReading> {
        codex_usage_reading(&self.call("account/rateLimits/read", Value::Null)?)
    }

    /// Spends one banked limit reset using `key` for idempotency: Codex replays the prior outcome
    /// for a repeated key instead of spending another reset, so lost-response retries must reuse
    /// `key`.
    fn consume_limit_reset(&mut self, home: &Path, key: &str) -> Result<LimitResetOutcome> {
        refuse_limit_reset_outside_a_test_profile(home)?;
        let result = self.call(
            "account/rateLimitResetCredit/consume",
            json!({"idempotencyKey": key}),
        )?;
        match result.get("outcome").and_then(Value::as_str) {
            Some("reset") => Ok(LimitResetOutcome::Reset),
            Some("nothingToReset") => Ok(LimitResetOutcome::NothingToReset),
            Some("noCredit") => Ok(LimitResetOutcome::NoCredit),
            Some("alreadyRedeemed") => Ok(LimitResetOutcome::AlreadyRedeemed),
            _ => bail!("Codex answered the reset with an outcome this Mutator does not know"),
        }
    }

    fn model_access(&mut self) -> seeddesk_workflow::provider_accounts::ModelAccess {
        let read_unix_ms = now_unix_ms();
        let mut models = std::collections::BTreeMap::new();
        let result = (|| -> Result<()> {
            let mut cursor = None;
            let mut seen = std::collections::BTreeSet::new();
            loop {
                let page = self.call(
                    "model/list",
                    json!({"includeHidden": true, "limit": 100, "cursor": cursor}),
                )?;
                cursor = read_codex_model_access_page(&page, &mut models)?;
                let Some(next) = &cursor else {
                    return Ok(());
                };
                ensure!(
                    seen.len() < 32 && seen.insert(next.clone()),
                    "Codex repeated or exceeded its model catalog pages"
                );
            }
        })();
        // A partial catalog proves no entitlement and should never inflate
        // the saved account list after a malformed or oversized response.
        if result.is_err() {
            models.clear();
        }
        seeddesk_workflow::provider_accounts::ModelAccess {
            read_unix_ms,
            models,
            error: result
                .err()
                .map(|error| sanitize_usage_text(&error.to_string())),
        }
    }

    fn reading(&mut self, home: &Path) -> Result<AccountReading> {
        let probe_unix_ms = now_unix_ms();
        let (label, identity) = self.identity(home)?;
        let usage = self.usage()?;
        Ok(AccountReading {
            probe_unix_ms,
            label,
            identity,
            windows: usage.windows,
            limit_resets_available: usage.limit_resets_available,
            credits_balance: usage.credits_balance,
            codex_capacity: Some(usage.capacity),
            model_access: Some(self.model_access()),
        })
    }
}

/// Decode a complete catalog page. Null access metadata remains unknown;
/// malformed or conflicting data never becomes an entitlement.
pub fn read_codex_model_access_page(
    page: &Value,
    models: &mut std::collections::BTreeMap<String, Option<Vec<String>>>,
) -> Result<Option<String>> {
    let data = page
        .get("data")
        .and_then(Value::as_array)
        .context("Codex did not report its model catalog")?;
    for entry in data {
        ensure!(models.len() < 512, "Codex reported too many models");
        let model = entry
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty() && model.len() <= 256)
            .context("Codex reported an invalid model name")?;
        let programs = match entry
            .get("availableAccessPrograms")
            .filter(|v| !v.is_null())
        {
            None => None,
            Some(access) => {
                let values = access
                    .get("cyber")
                    .and_then(Value::as_array)
                    .context("Codex reported unreadable model access")?;
                ensure!(
                    values.len() <= 16,
                    "Codex reported too many access programs"
                );
                Some(
                    values
                        .iter()
                        .map(|value| {
                            value
                                .as_str()
                                .filter(|value| value.len() <= 120)
                                .map(str::to_owned)
                                .context("Codex reported an invalid access program")
                        })
                        .collect::<Result<Vec<_>>>()?,
                )
            }
        };
        if let Some(previous) = models.insert(model.to_owned(), programs.clone()) {
            ensure!(
                previous == programs,
                "Codex reported conflicting model access"
            );
        }
    }
    ensure!(
        serde_json::to_vec(&models)?.len() <= 16 * 1024,
        "Codex reported too much model access metadata"
    );
    match page.get("nextCursor") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(cursor)) if !cursor.is_empty() && cursor.len() <= 1024 => {
            Ok(Some(cursor.clone()))
        }
        _ => bail!("Codex reported an invalid model catalog page"),
    }
}

/// Extracts display label and identity for a signed-in account. Non-subscription account kinds are
/// refused distinctly from missing-subscription errors because each requires a different repair.
fn account_label_and_identity(home: &Path, account: &Value) -> Result<(String, Option<String>)> {
    let kind = account
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unrecognised");
    ensure!(
        kind == "chatgpt",
        "This is a \"{}\" account. Sign in with a Codex subscription to use it here.",
        sanitize_usage_text(kind)
    );
    let email = account
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or("Codex account");
    Ok((sanitize_usage_text(email), account_identity(home, email)))
}

pub fn read_codex_account(executable: &Path, home: &Path, managed: bool) -> Result<AccountReading> {
    AccountClient::start(executable, home, managed)?.reading(home)
}

/// Ask Codex's app-server to refresh the sign-in token on `home` if due,
/// without starting a model thread. Used before a Quarantine start when the
/// saved access token is near expiry.
pub fn refresh_codex_account_token(executable: &Path, home: &Path, managed: bool) -> Result<()> {
    let mut client = AccountClient::start(executable, home, managed)?;
    let _ = client.call("account/read", json!({"refreshToken": true}))?;
    Ok(())
}

/// Guards real banked limit resets (unrecoverable subscription credits) so test builds can only
/// invoke resets against temporary test profiles, never the operator's real account.
fn refuse_limit_reset_outside_a_test_profile(home: &Path) -> Result<()> {
    if cfg!(any(test, feature = "test-support")) {
        ensure!(
            home.starts_with(std::env::temp_dir()),
            "A test may not spend a limit reset of the profile at {}",
            home.display()
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitResetOutcome {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
}

impl LimitResetOutcome {
    pub fn text(self, account: &str) -> String {
        match self {
            Self::Reset | Self::AlreadyRedeemed => {
                format!("Used a reset. {account}'s limits have started over.")
            }
            Self::NothingToReset => format!(
                "{account} has not reached a limit, so no reset was used. Use one once a limit is reached."
            ),
            Self::NoCredit => format!("{account} has no reset left to use."),
        }
    }

    /// What the outcome is called in the journal.
    fn name(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::NothingToReset => "nothing_to_reset",
            Self::NoCredit => "no_credit",
            Self::AlreadyRedeemed => "already_redeemed",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CodexLimitReset {
    pub account: String,
    /// The attempt's idempotency key. A retry after an unanswered attempt
    /// reuses it, so the retry can never spend a second reset.
    pub key: String,
    result: Arc<seeddesk_wait::Shared<Option<Result<LimitResetOutcome, String>>>>,
}

impl CodexLimitReset {
    pub fn start(
        store: AccountsStore,
        executable: PathBuf,
        account: String,
        key: String,
    ) -> Result<Self> {
        let home = store.profile(&account)?;
        refuse_limit_reset_outside_a_test_profile(&home)?;
        let managed = account != DEFAULT_ACCOUNT;
        let result = Arc::new(seeddesk_wait::Shared::new(None));
        let published = Arc::clone(&result);
        let (id, attempt) = (account.clone(), key.clone());
        thread::Builder::new()
            .name("codex-limit-reset".into())
            .spawn(move || {
                let outcome = (|| -> Result<LimitResetOutcome> {
                    let mut client = AccountClient::start(&executable, &home, managed)?;
                    let outcome = client.consume_limit_reset(&home, &attempt)?;
                    // Recording the default login before accounts are configured would create the
                    // account list; leave it to the usage poller.
                    if id == DEFAULT_ACCOUNT && !store.is_configured() {
                        return Ok(outcome);
                    }
                    let reading = client.reading(&home);
                    if let Err(error) = store.record_reading(&id, reading) {
                        let _ = crate::diagnostic_line(format!(
                            "mutator_codex_limit_reset_unrecorded detail={}\n",
                            sanitize_usage_text(&format!("{error:#}"))
                        ));
                    }
                    Ok(outcome)
                })();
                let _ = crate::diagnostic_line(format!(
                    "mutator_codex_limit_reset outcome={}\n",
                    match &outcome {
                        Ok(outcome) => outcome.name().to_owned(),
                        Err(error) => format!(
                            "failed detail={}",
                            sanitize_usage_text(&format!("{error:#}"))
                        ),
                    }
                ));
                published.update(|result| {
                    *result =
                        Some(outcome.map_err(|error| sanitize_usage_text(&format!("{error:#}"))))
                });
            })
            .context("Start the Codex limit reset")?;
        Ok(Self {
            account,
            key,
            result,
        })
    }

    /// A reset still waiting on Codex, which never finishes and contacts
    /// nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(account: &str, key: &str) -> Self {
        Self {
            account: account.to_owned(),
            key: key.to_owned(),
            result: Arc::new(seeddesk_wait::Shared::new(None)),
        }
    }

    pub fn take_result(&self) -> Option<Result<LimitResetOutcome, String>> {
        self.result.lock().take()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn await_finished(&self, bound: &impl seeddesk_wait::Bound) -> bool {
        self.result.wait_until(bound, Option::is_some).is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn await_result(
        &self,
        bound: &impl seeddesk_wait::Bound,
    ) -> Option<Result<LimitResetOutcome, String>> {
        self.result.wait_until(bound, Option::is_some)?.take()
    }
}

/// Refreshes the ordinary Codex login off the sign-in path (skipping if unlisted) and logs failures
/// instead of aborting sign-in: worst case, a duplicate sign-in is matched by address rather than
/// account identity.
fn refresh_default_account(
    store: &AccountsStore,
    executable: &Path,
) -> Option<thread::JoinHandle<()>> {
    if store.read().is_ok_and(|accounts| !accounts.lists_default()) {
        return None;
    }
    let store = store.clone();
    let executable = executable.to_path_buf();
    thread::Builder::new()
        .name("codex-account-refresh".into())
        .spawn(move || {
            if let Err(error) = read_codex_account(&executable, &store.default_home, false)
                .and_then(|reading| store.record_reading(DEFAULT_ACCOUNT, Ok(reading)))
            {
                let _ = crate::diagnostic_line(format!(
                    "mutator_codex_default_account_unrefreshed detail={}\n",
                    sanitize_usage_text(&format!("{error:#}"))
                ));
            }
        })
        .ok()
}

fn retry_hint(repairing: bool) -> &'static str {
    if repairing {
        "Press Sign in again to retry."
    } else {
        "Add the account again to retry."
    }
}

fn device_sign_in(
    client: &mut AccountClient,
    published: &seeddesk_wait::Shared<LoginProgress>,
    cancelled: &AtomicBool,
    repairing: bool,
) -> Result<bool> {
    let login = client.call("account/login/start", json!({"type": "chatgptDeviceCode"}))?;
    let offered = login.get("verificationUrl").and_then(Value::as_str);
    ensure!(
        offered == Some(CODEX_SIGN_IN_URL),
        "Codex offered a sign-in page Mutator does not recognise, so it was not shown: got {}, expected {CODEX_SIGN_IN_URL}",
        offered.map_or_else(|| "no address".to_owned(), sign_in_address_destination)
    );
    let code = login
        .get("userCode")
        .and_then(Value::as_str)
        .context("Codex omitted the sign-in code")?;
    ensure!(
        !code.is_empty()
            && code.len() <= 64
            && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Codex returned an unreadable sign-in code"
    );
    let login_id = login
        .get("loginId")
        .and_then(Value::as_str)
        .context("Codex omitted the sign-in attempt")?
        .to_owned();
    published.update(|progress| {
        *progress = LoginProgress::Waiting {
            url: CODEX_SIGN_IN_URL.into(),
            code: Some(code.into()),
        }
    });
    let deadline = CODEX_SIGN_IN.deadline(SIGN_IN_TIMEOUT);
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        ensure!(
            !CODEX_SIGN_IN.expired(deadline),
            "The sign-in timed out. {} to get a new code.",
            if repairing {
                "Press Sign in again"
            } else {
                "Add the account again"
            }
        );
        let event = if client.pending.is_empty() {
            client.receive(Duration::from_millis(200))?
        } else {
            Some(client.pending.remove(0))
        };
        let Some(event) = event else {
            continue;
        };
        if event.get("method").and_then(Value::as_str) != Some("account/login/completed")
            || event.pointer("/params/loginId").and_then(Value::as_str) != Some(&login_id)
        {
            continue;
        }
        if event.pointer("/params/success").and_then(Value::as_bool) != Some(true) {
            // Codex names the reason it refused a sign-in in the same
            // notification. Discarding it left the person with nothing to
            // act on.
            let reason = event
                .pointer("/params/error")
                .and_then(Value::as_str)
                .map(sanitize_usage_text)
                .filter(|reason| !reason.is_empty())
                .map_or_else(String::new, |reason| format!(" ({reason})"));
            bail!(
                "Codex sign-in did not complete{reason}. {}",
                retry_hint(repairing)
            );
        }
        published.update(|progress| *progress = LoginProgress::Finishing);
        return Ok(true);
    }
}

fn add_account(
    store: &AccountsStore,
    executable: &Path,
    home: &Path,
    id: &str,
    published: &seeddesk_wait::Shared<LoginProgress>,
    cancelled: &AtomicBool,
) -> Result<bool> {
    // Refresh default account concurrently so a slow or failed check never blocks or aborts the
    // sign-in.
    let mut refresh = refresh_default_account(store, executable);
    if cancelled.load(Ordering::Acquire) {
        return Ok(false);
    }
    let mut client = AccountClient::start(executable, home, true)?;
    if !device_sign_in(&mut client, published, cancelled, false)? {
        return Ok(false);
    }
    // The duplicate check below compares this sign-in against what the
    // default account is known to be, so the refresh started beside it is
    // awaited here and nowhere earlier.
    if let Some(refresh) = refresh.take() {
        let _ = refresh.join();
    }
    let Some(account) = client.settled_account(cancelled)? else {
        return Ok(false);
    };
    let (label, identity) = account_label_and_identity(home, &account)?;
    let mut account = ProviderAccount {
        id: id.to_owned(),
        label,
        identity,
        ..ProviderAccount::default_account(AccountProvider::Codex.label())
    };
    // Usage is advisory. A failed or empty meter must not discard a
    // successful sign-in and its credentials; the ordinary usage poller can
    // refresh it later.
    match client.usage() {
        Ok(reading) => {
            account.usage.record_reading(reading.windows, now_unix_ms());
            account.usage.codex_capacity = Some(reading.capacity);
            account.limit_resets_available = reading.limit_resets_available;
            account.credits_balance = reading.credits_balance;
        }
        Err(error) => account
            .usage
            .record_failure(sanitize_usage_text(&error.to_string()), now_unix_ms()),
    }
    if cancelled.load(Ordering::Acquire) {
        return Ok(false);
    }
    account.model_access = Some(client.model_access());
    store.register(account)?;
    Ok(true)
}

/// Check the profile after any attempt ends because a cancelled sign-in can race its own completion
/// and overwrite credentials.
fn sign_in_again(
    store: &AccountsStore,
    executable: &Path,
    home: &Path,
    id: &str,
    published: &seeddesk_wait::Shared<LoginProgress>,
    cancelled: &AtomicBool,
) -> Result<bool> {
    if cancelled.load(Ordering::Acquire) {
        return Ok(false);
    }
    let mut client = AccountClient::start(executable, home, true)?;
    let attempt = device_sign_in(&mut client, published, cancelled, true);
    let listed = store
        .read()?
        .account(id)
        .cloned()
        .context("That Codex account is no longer present")?;
    let name = listed.display_name().to_owned();
    let signed_in = match &attempt {
        // A completed sign-in is checked whatever happens meanwhile: its
        // credentials have already replaced the ones the profile held.
        Ok(true) => match client.settled_account(&AtomicBool::new(false)) {
            Ok(Some(account)) => Some(account),
            _ => {
                store.note_signed_out(id, now_unix_ms())?;
                bail!("Mutator could not confirm which Codex account {name} is signed in to after the sign-in. Press Sign in again on it.");
            }
        },
        // An attempt that did not complete normally left the profile as it
        // was, so only an account that answers is compared.
        _ => client.account().ok().flatten(),
    };
    if let Some(account) = signed_in {
        let checked = account_label_and_identity(home, &account);
        let same = checked
            .as_ref()
            .is_ok_and(|(label, identity)| match &listed.identity {
                Some(_) => &listed.identity == identity,
                None => listed.label.eq_ignore_ascii_case(label),
            });
        if !same {
            let signed_out = client.call("account/logout", Value::Null);
            store.note_signed_out(id, now_unix_ms())?;
            let other = match &checked {
                Ok((label, _)) => format!("This sign-in is {label}, not {name}"),
                Err(error) => sanitize_usage_text(&error.to_string())
                    .trim_end_matches('.')
                    .to_owned(),
            };
            if let Err(error) = signed_out {
                bail!("{other}, and Codex could not sign it out of this account again: {}. It will not be used until you press Sign in again and sign in as {name}.", sanitize_usage_text(&error.to_string()));
            }
            bail!("{other}. Press Sign in again and sign in as {name} instead.");
        }
    }
    if !attempt? {
        return Ok(false);
    }
    store.update_account(id, |account| {
        account.signed_out = None;
        account.model_refusals.clear();
    })?;
    store.record_reading(id, client.reading(home))?;
    Ok(true)
}

#[derive(Clone, Debug)]
pub struct CodexLogin {
    progress: Arc<seeddesk_wait::Shared<LoginProgress>>,
    cancel: Arc<LoginCancellation>,
    repairing: Option<String>,
}

impl CodexLogin {
    /// Starts device sign-in: `None` uses a temporary profile promoted only if the account isn't
    /// already listed (otherwise deleted); `Some(id)` repairs that account in its existing profile,
    /// keeping conversations/settings only if the same account signs in.
    pub fn start(
        store: AccountsStore,
        executable: PathBuf,
        repairing: Option<String>,
    ) -> Result<Self> {
        ensure!(
            store.provider == AccountProvider::Codex,
            "A Codex sign-in needs the Codex account list"
        );
        let (id, home) = match &repairing {
            Some(id) => {
                ensure!(
                    id != DEFAULT_ACCOUNT && store.read()?.account(id).is_some(),
                    "That Codex account is no longer present"
                );
                (id.clone(), store.profile(id)?)
            }
            None => store.prepare_profile()?,
        };
        let progress = Arc::new(seeddesk_wait::Shared::new(LoginProgress::Starting));
        let cancel = Arc::new(LoginCancellation(Arc::new(AtomicBool::new(false))));
        let published = Arc::clone(&progress);
        let cancelled = Arc::clone(&cancel.0);
        let cleanup_home = repairing.is_none().then(|| home.clone());
        let repaired = repairing.clone();
        let spawned = thread::Builder::new()
            .name("codex-sign-in".into())
            .spawn(move || {
                let result = match &repaired {
                    Some(repaired) => {
                        sign_in_again(&store, &executable, &home, repaired, &published, &cancelled)
                    }
                    None => add_account(&store, &executable, &home, &id, &published, &cancelled),
                };
                // Remove failed/cancelled new-account profiles so no usable credentials remain in
                // unlisted directories; never delete a listed account's existing profile here.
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
            return Err(error).context("Start Codex sign-in");
        }
        Ok(Self {
            progress,
            cancel,
            repairing,
        })
    }

    pub fn repairing(&self) -> Option<&str> {
        self.repairing.as_deref()
    }

    /// A sign-in of `repairing`, or of a new account, waiting for its code
    /// to be typed; it has no worker and contacts nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(repairing: Option<&str>) -> Self {
        Self {
            progress: Arc::new(seeddesk_wait::Shared::new(LoginProgress::Waiting {
                url: CODEX_SIGN_IN_URL.to_owned(),
                code: Some("TEST-CODE".to_owned()),
            })),
            cancel: Arc::new(LoginCancellation(Arc::new(AtomicBool::new(false)))),
            repairing: repairing.map(str::to_owned),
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

    /// Cancel this sign-in and wait, within the sign-in's own bound, until
    /// its worker has stopped touching the profile it signs in to.
    fn end(&self) -> Result<()> {
        self.cancel();
        let ended =
            self.progress
                .wait_until(&CODEX_SIGN_IN.within(SIGN_IN_END_TIMEOUT), |progress| {
                    matches!(
                        progress,
                        LoginProgress::Connected
                            | LoginProgress::Failed(_)
                            | LoginProgress::Cancelled
                    )
                });
        ensure!(
            ended.is_some(),
            "The sign-in that was running did not stop. Press Cancel, then Use CLI login again."
        );
        Ok(())
    }
}

/// Switches listed account `id` to the Codex CLI's login after verifying it matches the same
/// account, ending any active `signing_in` first so nothing writes to the profile being deleted; a
/// refusal leaves everything unchanged.
pub fn use_cli_login(
    store: &AccountsStore,
    executable: &Path,
    id: &str,
    signing_in: Option<&CodexLogin>,
) -> Result<()> {
    ensure!(
        store.provider == AccountProvider::Codex,
        "Only a Codex account can use the Codex CLI's login"
    );
    let reading = read_codex_account(executable, &store.default_home, false).map_err(|error| {
        anyhow::anyhow!(
            "Mutator could not read the Codex CLI's sign-in ({}). Run codex login in a terminal, then press Use CLI login again.",
            sanitize_usage_text(&format!("{error:#}")).trim_end_matches('.')
        )
    })?;
    let listed = store
        .read()?
        .account(id)
        .cloned()
        .context("That Codex account is no longer present")?;
    crate::cli_login_matches(&listed, &reading)?;
    if let Some(login) = signing_in {
        login.end()?;
    }
    store.use_cli_login(id, reading)
}

fn is_account_update(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("account/updated")
}

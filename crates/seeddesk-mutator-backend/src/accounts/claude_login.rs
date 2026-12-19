use super::oauth_login::{
    finish_account_reading, ClaudeLoginDriver, OAuthCliLogin, OAuthCliLoginDriver,
};
use super::*;
use crate::{read_claude_usage_in_turn, run_quiet_command_with_timeout};
use std::{process::Command, time::Duration};

const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(30);
/// Allowed Claude OAuth authorize endpoints (current short URL first, legacy URL second). Only
/// origin and path are matched because query challenge and state parameters change per login.
pub const CLAUDE_SIGN_IN_ADDRESSES: [&str; 2] = [
    "https://claude.ai/oauth/authorize",
    "https://claude.com/cai/oauth/authorize",
];
/// The longest code a Claude sign-in page is believed to show.
pub const MAX_SIGN_IN_CODE_BYTES: usize = 1024;
/// The largest per-user Claude record this reads the signed-in account from.
/// The CLI keeps per-project state in the same file, so it is bounded
/// generously rather than to the size of the one entry read from it.
const MAX_CLAUDE_ACCOUNT_RECORD_BYTES: u64 = 8 * 1024 * 1024;

/// What one Claude profile is signed in as: the address the person reads it
/// by, and the digest of the account's own identifier it is recognised by.
pub fn claude_signed_in_account(record: &Path) -> Result<(String, Option<String>)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(record)
        .context("Claude has not recorded which account is signed in")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.len() <= MAX_CLAUDE_ACCOUNT_RECORD_BYTES,
        "The Claude account record is not a bounded private file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_CLAUDE_ACCOUNT_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_CLAUDE_ACCOUNT_RECORD_BYTES,
        "The Claude account record is too large"
    );
    #[derive(Deserialize)]
    struct Record {
        #[serde(default, rename = "oauthAccount")]
        account: Option<SignedIn>,
    }
    #[derive(Deserialize)]
    struct SignedIn {
        #[serde(default, rename = "emailAddress")]
        email: Option<String>,
        #[serde(default, rename = "accountUuid")]
        uuid: Option<String>,
    }
    let record: Record =
        serde_json::from_slice(&bytes).context("The Claude account record is unreadable")?;
    let account = record
        .account
        .context("Claude has no account signed in on this profile")?;
    let label = account
        .email
        .as_deref()
        .map(sanitize_usage_text)
        .filter(|email| !email.is_empty())
        .unwrap_or_else(|| "Claude account".to_owned());
    Ok((label, account.uuid.as_deref().and_then(identity_digest)))
}

pub(super) fn claude_account_record(store: &AccountsStore, id: &str) -> Result<PathBuf> {
    Ok(if id == DEFAULT_ACCOUNT {
        store.default_account_record.clone()
    } else {
        store.profile(id)?.join(".claude.json")
    })
}

/// Probe usage via the Claude CLI (which refreshes expired tokens) and read the profile record
/// afterwards so identity matches the answering login. Fails added profiles switched to another
/// account, but falls back to last-known identity while the CLI rewrites the record.
pub fn read_claude_account(
    store: &AccountsStore,
    account: &ProviderAccount,
    executable: &Path,
) -> Result<AccountReading> {
    let profile = (account.id != DEFAULT_ACCOUNT)
        .then(|| store.profile(&account.id))
        .transpose()?;
    let turn = store.claude_usage_read_lock()?;
    let probe_unix_ms = now_unix_ms();
    let windows = read_claude_usage_in_turn(&turn, executable, profile.as_deref())?;
    let recorded = claude_account_record(store, &account.id)
        .and_then(|record| claude_signed_in_account(&record));
    drop(turn);
    finish_account_reading(account, profile.is_some(), probe_unix_ms, windows, recorded)
}

fn sign_out_claude_profile(executable: &Path, home: &Path) -> Result<()> {
    crate::verify_provider_executable(Backend::Claude, executable)?;
    let mut command = Command::new(executable);
    command
        .args(["auth", "logout"])
        .env("CLAUDE_CONFIG_DIR", home)
        .env("PATH", crate::provider_search_path(executable)?)
        .current_dir(home);
    run_quiet_command_with_timeout(&mut command, "sign out of Claude", SIGN_OUT_TIMEOUT)
}

pub fn validated_claude_sign_in_address(address: &str) -> Result<String> {
    validated_sign_in_address("Claude", address, &CLAUDE_SIGN_IN_ADDRESSES)
}

/// Validate both #-joined parts early; the Claude CLI waits silently on a truncated code.
pub fn validated_claude_sign_in_code(text: &str) -> Result<String> {
    let code = text.trim();
    ensure!(!code.is_empty(), "Paste the code the sign-in page shows.");
    ensure!(
        code.len() <= MAX_SIGN_IN_CODE_BYTES && code.chars().all(|c| c.is_ascii_graphic()),
        "That is not a sign-in code. Copy the code from the sign-in page and paste it again."
    );
    ensure!(
        code.split_once('#')
            .is_some_and(|(code, state)| !code.is_empty() && !state.is_empty() && !state.contains('#')),
        "That is only part of the code. Copy the whole code from the sign-in page and paste it again."
    );
    Ok(code.to_owned())
}

pub type ClaudeLogin = OAuthCliLogin<ClaudeLoginDriver>;

impl OAuthCliLoginDriver for ClaudeLoginDriver {
    type ProcessGuard = ();

    const PROVIDER: AccountProvider = AccountProvider::Claude;
    const ADDRESS_OFFER_WATCHDOG: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("mutator.claude_sign_in_address");
    const SIGN_IN_WATCHDOG: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("mutator.claude_sign_in");
    /// The CLI's last output is read from pipes it may keep open.
    const DRAIN_WATCHDOG: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("mutator.claude_sign_in_drain");
    const ACCEPT_ADDRESS_ON_STDERR: bool = false;
    const REFUSAL_PREFIXES: &'static [&'static str] = &["Login failed:", "OAuth login failed:"];
    const CANCELLED_CLEANUP_FAIL: &'static str = "signing it out failed";
    const MISMATCH_CLEANUP_FAIL: &'static str =
        "Claude Code could not sign it out of this account again";

    fn prepare_command(executable: &Path, home: &Path) -> Result<(Command, ())> {
        let mut command = Command::new(executable);
        command
            .args(["auth", "login", "--claudeai"])
            .env("CLAUDE_CONFIG_DIR", home)
            // Prevent CLI from auto-opening the default browser, which would sign in the
            // already-active account.
            .env("BROWSER", "/usr/bin/true")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        Ok((command, ()))
    }

    fn validate_address(address: &str) -> Result<String> {
        validated_claude_sign_in_address(address)
    }

    fn validate_code(text: &str) -> Result<String> {
        validated_claude_sign_in_code(text)
    }

    fn redact_submitted_code(line: &mut String, code: &str) {
        if let Some((authorization, _)) = code.split_once('#') {
            *line = line.replace(authorization, "…");
        }
    }

    fn read_default_identity(store: &AccountsStore) -> Result<(String, Option<String>)> {
        claude_signed_in_account(&store.default_account_record)
    }

    fn read_profile_identity(home: &Path) -> Result<(String, Option<String>)> {
        claude_signed_in_account(&home.join(".claude.json"))
    }

    fn read_connected_identity(home: &Path) -> Result<(String, String)> {
        let (label, identity) = claude_signed_in_account(&home.join(".claude.json"))
            .context("Claude completed the sign-in but did not record the account it signed in")?;
        let identity = identity
            .context("Claude completed the sign-in but did not record the account it signed in")?;
        Ok((label, identity))
    }

    fn read_profile_usage(
        store: &AccountsStore,
        executable: &Path,
        home: &Path,
    ) -> Result<(u64, Vec<UsageWindow>)> {
        let turn = store.claude_usage_read_lock()?;
        let probe_unix_ms = now_unix_ms();
        let windows = read_claude_usage_in_turn(&turn, executable, Some(home))?;
        Ok((probe_unix_ms, windows))
    }

    fn clear_mismatched_sign_in(
        store: &AccountsStore,
        executable: &Path,
        home: &Path,
    ) -> Result<()> {
        store
            .claude_usage_read_lock()
            .and_then(|_turn| sign_out_claude_profile(executable, home))
    }
}

/// Whether what one Claude sign-in page answer names is an address the
/// Settings panel may offer, for the tests that hold the parser to it.
#[cfg(any(test, feature = "test-support"))]
pub fn sign_in_address_from_output(line: &str) -> Option<Result<String>> {
    let text = super::oauth_login::plain_terminal_text(line);
    super::oauth_login::sign_in_address_in(&text).map(validated_claude_sign_in_address)
}

//! Private Antigravity (`agy`) account sign-in and per-account usage reading.

use super::gemini_keyring::{
    default_gemini_token_file, gemini_token_identity, read_default_gemini_token,
    read_gemini_token_file, write_default_gemini_token, write_gemini_token_file,
    GEMINI_TOKEN_RELATIVE_PATH,
};
use super::oauth_login::{
    finish_account_reading, refresh_default_account, GeminiLoginDriver, OAuthCliLogin,
    OAuthCliLoginDriver,
};
use super::*;
use crate::read_gemini_usage_in_turn;
use seeddesk_core::authentication::PrivateBytes;
use std::{ffi::OsString, os::unix::fs::PermissionsExt, process::Command};

pub const GEMINI_SIGN_IN_ADDRESS: &str = "https://accounts.google.com/o/oauth2/auth";
/// `agy acp --login` accepts either the raw authorization code or the full
/// landing URL (`https://antigravity.google/oauth-callback?...`).
pub const MAX_GEMINI_SIGN_IN_CODE_BYTES: usize = 4096;

pub fn gemini_home_directory() -> Result<PathBuf> {
    if let Some(declared) = std::env::var_os("ANTIGRAVITY_GEMINI_DIR") {
        let path = PathBuf::from(declared);
        ensure!(
            path.is_absolute(),
            "ANTIGRAVITY_GEMINI_DIR must be absolute when set"
        );
        return Ok(path);
    }
    Ok(agent_home_directory()?.join(".gemini"))
}

pub fn gemini_profile_state_dir(profile_home: &Path) -> PathBuf {
    profile_home.join(".gemini")
}

pub fn gemini_profile_app_data_dir(profile_home: &Path) -> PathBuf {
    profile_home.join(".gemini/antigravity-cli")
}

pub fn gemini_profile_token_path(profile_home: &Path) -> PathBuf {
    gemini_profile_state_dir(profile_home).join(GEMINI_TOKEN_RELATIVE_PATH)
}

/// Browser-opening helpers shadowed in every host-side `agy` subprocess so
/// `agy` can never launch the user's real browser inside Mutator's environment
/// (where missing D-Bus/keyring access would break browser sessions).
const GEMINI_BLOCKED_BROWSER_OPENERS: &[&str] = &[
    "xdg-open",
    "gio",
    "sensible-browser",
    "x-www-browser",
    "gnome-open",
    "kde-open",
    "open",
];

/// agy calls xdg-open on PATH even when display/BROWSER env vars are unset, so stub openers,
/// isolated XDG_RUNTIME_DIR, and file token storage are required.
pub struct GeminiCommandSandbox {
    _temp: tempfile::TempDir,
    profile_home: PathBuf,
    runtime_dir: PathBuf,
    stub_bin: PathBuf,
    search_path: OsString,
    default_sync: Option<(PathBuf, PrivateBytes)>,
}

impl GeminiCommandSandbox {
    fn create_base(executable: &Path) -> Result<(tempfile::TempDir, PathBuf, PathBuf, OsString)> {
        let temp = tempfile::Builder::new()
            .prefix("seeddesk-gemini-cmd-")
            .tempdir()
            .context("create isolated Gemini command directory")?;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))?;
        let runtime_dir = temp.path().join("runtime");
        fs::create_dir(&runtime_dir).context("create isolated Gemini runtime directory")?;
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700))?;
        let stub_bin = temp.path().join("bin");
        fs::create_dir(&stub_bin).context("create isolated Gemini browser-blocker directory")?;
        fs::set_permissions(&stub_bin, fs::Permissions::from_mode(0o700))?;
        for name in GEMINI_BLOCKED_BROWSER_OPENERS {
            let stub = stub_bin.join(name);
            seeddesk_atomic_file::write(&stub, b"#!/bin/sh\nexit 1\n")
                .context("write isolated Gemini browser-blocker stub")?;
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
        }
        let base_path = crate::provider_search_path(executable)?;
        let mut entries = vec![stub_bin.clone()];
        entries.extend(std::env::split_paths(&base_path));
        let search_path =
            std::env::join_paths(entries).context("prepare isolated Gemini search path")?;
        Ok((temp, runtime_dir, stub_bin, search_path))
    }

    pub fn for_managed_profile(executable: &Path, profile_home: &Path) -> Result<Self> {
        let (temp, runtime_dir, stub_bin, search_path) = Self::create_base(executable)?;
        Ok(Self {
            _temp: temp,
            profile_home: profile_home.to_path_buf(),
            runtime_dir,
            stub_bin,
            search_path,
            default_sync: None,
        })
    }

    /// Isolate an `agy` subprocess for the host's default CLI login. When `mirror_token` is true,
    /// copies the default token (from file or Secret Service) at mode `0600` into a private temp
    /// profile so `agy` runs without `DBUS_SESSION_BUS_ADDRESS` or touching host `$HOME`.
    pub fn for_default_account(
        executable: &Path,
        default_home: Option<&Path>,
        mirror_token: bool,
    ) -> Result<Self> {
        let token = match default_home {
            Some(host_default_home) if mirror_token => {
                read_default_gemini_token(host_default_home)?
            }
            _ => None,
        };
        Self::for_default_account_token(executable, default_home, token)
    }

    /// Like [`Self::for_default_account`] for callers that already read the default token, avoiding
    /// a second keyring read. `token` is mirrored into the private profile when `default_home` is
    /// given so refreshed tokens sync back there.
    pub fn for_default_account_token(
        executable: &Path,
        default_home: Option<&Path>,
        token: Option<PrivateBytes>,
    ) -> Result<Self> {
        let (temp, runtime_dir, stub_bin, search_path) = Self::create_base(executable)?;
        let profile_home = temp.path().join("profile");
        let state_dir = gemini_profile_state_dir(&profile_home);
        let app_data_dir = gemini_profile_app_data_dir(&profile_home);
        let config_dir = profile_home.join(".config");
        fs::create_dir_all(&app_data_dir).context("create isolated Gemini profile directory")?;
        fs::create_dir_all(&config_dir).context("create isolated Gemini config directory")?;
        fs::set_permissions(&profile_home, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&app_data_dir, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700))?;
        let mut default_sync = None;
        if let (Some(host_default_home), Some(token)) = (default_home, token) {
            write_gemini_token_file(&gemini_profile_token_path(&profile_home), &token)?;
            default_sync = Some((host_default_home.to_path_buf(), token));
        }
        Ok(Self {
            _temp: temp,
            profile_home,
            runtime_dir,
            stub_bin,
            search_path,
            default_sync,
        })
    }

    pub fn apply(&self, command: &mut Command) {
        configure_managed_gemini_command(command, &self.profile_home);
        command
            .env("PATH", &self.search_path)
            .env("LANG", "C.UTF-8")
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("BROWSER", self.stub_bin.join("xdg-open"));
    }

    /// Write back a refreshed OAuth token to the default account's host storage
    /// (file or keyring) when `agy` updated its temporary file copy.
    pub fn sync_refreshed_token(&self) {
        let Some((host_default_home, initial)) = &self.default_sync else {
            return;
        };
        let Ok(Some(updated)) =
            read_gemini_token_file(&gemini_profile_token_path(&self.profile_home))
        else {
            return;
        };
        if updated.as_slice() != initial.as_slice() && gemini_token_identity(&updated).is_ok() {
            if let Err(error) = write_default_gemini_token(host_default_home, &updated) {
                let _ = crate::diagnostic_line(format!(
                    "mutator_gemini_default_token_sync_failed detail={}\n",
                    sanitize_usage_text(&format!("{error:#}"))
                ));
            }
        }
    }
}

/// Configure an `agy` command to run strictly against an isolated profile
/// without ever touching the host keyring or display session.
pub fn configure_managed_gemini_command(command: &mut Command, profile_home: &Path) {
    command
        .env("HOME", profile_home)
        .env("XDG_CONFIG_HOME", profile_home.join(".config"))
        .env(
            "ANTIGRAVITY_GEMINI_DIR",
            gemini_profile_state_dir(profile_home),
        )
        .env(
            "ANTIGRAVITY_APP_DATA_DIR",
            gemini_profile_app_data_dir(profile_home),
        )
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
        .env("ANTIGRAVITY_BROWSER_TOOLS_ENABLED", "0")
        .env("BROWSER", "/usr/bin/false")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("XAUTHORITY");
}

pub fn gemini_signed_in_account(
    store: &AccountsStore,
    id: &str,
) -> Result<(String, Option<String>)> {
    let bytes = if id == DEFAULT_ACCOUNT {
        read_default_gemini_token(&store.default_home)?
            .context("Gemini is not signed in on the default CLI login")?
    } else {
        let profile = store.profile(id)?;
        read_gemini_token_file(&gemini_profile_token_path(&profile))?
            .context("Gemini has no stored sign-in on this profile")?
    };
    gemini_token_identity(&bytes)
}

/// Check whether `account` currently has a stored OAuth token, without
/// invoking `agy` (preventing unauthenticated `agy` commands from trying to
/// open a browser).
pub fn gemini_account_has_token(store: &AccountsStore, id: &str) -> Result<bool> {
    if id == DEFAULT_ACCOUNT {
        Ok(read_default_gemini_token(&store.default_home)?.is_some())
    } else {
        let profile = store.profile(id)?;
        Ok(read_gemini_token_file(&gemini_profile_token_path(&profile))?.is_some())
    }
}

/// Refresh what the person's own CLI login is signed in as, so a repeat
/// sign-in of that same Google account is recognized by its identity.
pub fn refresh_default_gemini_account(store: &AccountsStore) {
    refresh_default_account(store, "mutator_gemini_default_account_unrefreshed", || {
        gemini_signed_in_account(store, DEFAULT_ACCOUNT)
    });
}

/// One reading of a listed Gemini account: who it is signed in as, and the
/// usage windows `agy --print /usage --output-format json` reports.
pub fn read_gemini_account(
    store: &AccountsStore,
    account: &ProviderAccount,
    executable: &Path,
) -> Result<AccountReading> {
    let profile = (account.id != DEFAULT_ACCOUNT)
        .then(|| store.profile(&account.id))
        .transpose()?;
    let turn = store.gemini_usage_read_lock()?;
    // The default login's token is read once and handed to the CLI's
    // sandbox, rather than asked of the keyring again a moment later.
    let default_token = if account.id == DEFAULT_ACCOUNT {
        let token = read_default_gemini_token(&store.default_home)?;
        if token.is_none() {
            bail!("Gemini CLI is not signed in · run agy acp --login");
        }
        token
    } else {
        if !gemini_account_has_token(store, &account.id)? {
            bail!("This Gemini account is not signed in · press Sign in again in Settings");
        }
        None
    };
    let probe_unix_ms = now_unix_ms();
    let windows = match profile.as_deref() {
        Some(profile) => {
            read_gemini_usage_in_turn(&turn, executable, Some(profile), Some(&store.default_home))?
        }
        None => crate::read_default_gemini_usage_with_token(
            &turn,
            executable,
            &store.default_home,
            default_token,
        )?,
    };
    let recorded = gemini_signed_in_account(store, &account.id);
    drop(turn);
    finish_account_reading(account, profile.is_some(), probe_unix_ms, windows, recorded)
}

/// Refuse any address that is not Google's OAuth sign-in page before a browser
/// is ever asked to open it.
pub fn validated_gemini_sign_in_address(address: &str) -> Result<String> {
    validated_sign_in_address("Gemini", address, &[GEMINI_SIGN_IN_ADDRESS])
}

/// Validate either a pasted Google OAuth authorization code or the full
/// callback landing URL before handing it to `agy acp --login`.
pub fn validated_gemini_sign_in_code(text: &str) -> Result<String> {
    let code = text.trim();
    ensure!(
        !code.is_empty(),
        "Paste the authorization code or landing URL the sign-in page shows."
    );
    ensure!(
        code.len() <= MAX_GEMINI_SIGN_IN_CODE_BYTES && code.chars().all(|c| c.is_ascii_graphic()),
        "That is not a sign-in code or URL. Copy the code or full landing URL from the sign-in page and paste it again."
    );
    if code.starts_with("http://") || code.starts_with("https://") {
        ensure!(
            code.contains("code="),
            "That URL does not contain an authorization code. Copy the full landing URL or code from the sign-in page and paste it again."
        );
    }
    Ok(code.to_owned())
}

/// Minimum agy release that routes OAuth code exchange through the sign-in proxy.
pub const GEMINI_SIGN_IN_MINIMUM_VERSION: [u32; 3] = [1, 5, 21];

/// 1.5.27 enforces PreToolUse hook refusals on all tools; 1.5.30 honors permissions deny rules in
/// agy acp.
pub const GEMINI_QUARANTINE_MINIMUM_VERSION: [u32; 3] = [1, 5, 30];

/// The release an `agy --version` answer names, read as Settings' setup
/// check reads it: an optional `agy ` prefix, then three numbers, with any
/// pre-release or build suffix after `-` or `+` ignored.
fn gemini_cli_release(text: &str) -> Option<[u32; 3]> {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_prefix("agy ").unwrap_or(trimmed);
    if trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let core = trimmed
        .split_once(['-', '+'])
        .map_or(trimmed, |(core, _)| core);
    let mut parts = core.split('.');
    let mut release = [0; 3];
    for part in &mut release {
        let text = parts.next()?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *part = text.parse().ok()?;
    }
    parts.next().is_none().then_some(release)
}

fn installed_gemini_release(executable: &Path, sandbox: &GeminiCommandSandbox) -> Result<[u32; 3]> {
    let mut command = Command::new(executable);
    command.arg("--version");
    sandbox.apply(&mut command);
    let output = crate::bounded_command_output(
        &mut command,
        "check the Antigravity CLI release",
        crate::agents::setup::SETUP_PROBE_TIMEOUT,
        64 * 1024,
    )?;
    let release = output
        .status
        .success()
        .then(|| gemini_cli_release(&String::from_utf8_lossy(&output.stdout)))
        .flatten();
    release.ok_or_else(|| {
        anyhow::anyhow!(
            "{} has an unsupported CLI. {}",
            crate::Backend::Gemini.label(),
            crate::provider_setup_instructions(crate::Backend::Gemini)
        )
    })
}

/// Refuse Gemini sign-in if the CLI is older than [`GEMINI_SIGN_IN_MINIMUM_VERSION`], reporting
/// both versions and the update command. Queries `--version` inside the sign-in's own containment,
/// matching Settings' setup check.
fn refuse_gemini_release_too_old_to_sign_in(
    executable: &Path,
    sandbox: &GeminiCommandSandbox,
) -> Result<()> {
    let release = installed_gemini_release(executable, sandbox)?;
    if release < GEMINI_SIGN_IN_MINIMUM_VERSION {
        let [major, minor, patch] = GEMINI_SIGN_IN_MINIMUM_VERSION;
        bail!(crate::localization::format_message(
            "setup.gemini_too_old_to_sign_in",
            &[
                ("minimum", &format!("{major}.{minor}.{patch}")),
                (
                    "version",
                    &format!("{}.{}.{}", release[0], release[1], release[2]),
                ),
            ],
        ));
    }
    Ok(())
}

/// Refuse to start a Quarantine Gemini review through a CLI release older than
/// [`GEMINI_QUARANTINE_MINIMUM_VERSION`], naming both releases and the command
/// that updates it. Runs `--version` in a sign-in-free sandbox.
pub fn refuse_gemini_release_too_old_for_quarantine(executable: &Path) -> Result<()> {
    let sandbox = GeminiCommandSandbox::for_default_account(executable, None, false)?;
    let release = installed_gemini_release(executable, &sandbox)?;
    if release < GEMINI_QUARANTINE_MINIMUM_VERSION {
        let [major, minor, patch] = GEMINI_QUARANTINE_MINIMUM_VERSION;
        bail!(crate::localization::format_message(
            "setup.gemini_too_old_for_quarantine",
            &[
                ("minimum", &format!("{major}.{minor}.{patch}")),
                (
                    "version",
                    &format!("{}.{}.{}", release[0], release[1], release[2]),
                ),
            ],
        ));
    }
    Ok(())
}

pub type GeminiLogin = OAuthCliLogin<GeminiLoginDriver>;

impl OAuthCliLoginDriver for GeminiLoginDriver {
    type ProcessGuard = GeminiCommandSandbox;

    const PROVIDER: AccountProvider = AccountProvider::Gemini;
    const ADDRESS_OFFER_WATCHDOG: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("mutator.gemini_sign_in_address");
    const SIGN_IN_WATCHDOG: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("mutator.gemini_sign_in");
    const DRAIN_WATCHDOG: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("mutator.gemini_sign_in_drain");
    const ACCEPT_ADDRESS_ON_STDERR: bool = true;
    const REFUSAL_PREFIXES: &'static [&'static str] = &["Login failed:", "Error:"];
    const CANCELLED_CLEANUP_FAIL: &'static str = "removing its token failed";
    const MISMATCH_CLEANUP_FAIL: &'static str = "removing the token from this account failed";

    fn prepare_command(executable: &Path, home: &Path) -> Result<(Command, GeminiCommandSandbox)> {
        let sandbox = GeminiCommandSandbox::for_managed_profile(executable, home)?;
        refuse_gemini_release_too_old_to_sign_in(executable, &sandbox)?;
        let mut command = Command::new(executable);
        command.args(["acp", "--login"]);
        sandbox.apply(&mut command);
        Ok((command, sandbox))
    }

    fn validate_address(address: &str) -> Result<String> {
        validated_gemini_sign_in_address(address)
    }

    fn validate_code(text: &str) -> Result<String> {
        validated_gemini_sign_in_code(text)
    }

    fn redact_submitted_code(line: &mut String, code: &str) {
        if let Some((_, query)) = code.split_once('?') {
            for pair in query.split('&') {
                if let Some((_, value)) = pair.split_once('=') {
                    if !value.is_empty() {
                        *line = line.replace(value, "…");
                    }
                }
            }
        }
    }

    fn read_default_identity(store: &AccountsStore) -> Result<(String, Option<String>)> {
        gemini_signed_in_account(store, DEFAULT_ACCOUNT)
    }

    fn read_profile_identity(home: &Path) -> Result<(String, Option<String>)> {
        let token = read_gemini_token_file(&gemini_profile_token_path(home))?
            .context("Gemini completed the sign-in but did not store an OAuth token")?;
        gemini_token_identity(&token)
    }

    fn read_connected_identity(home: &Path) -> Result<(String, String)> {
        let (label, identity) = Self::read_profile_identity(home)?;
        let identity = identity
            .context("Gemini completed the sign-in but did not record the account email")?;
        Ok((label, identity))
    }

    fn read_profile_usage(
        store: &AccountsStore,
        executable: &Path,
        home: &Path,
    ) -> Result<(u64, Vec<UsageWindow>)> {
        let turn = store.gemini_usage_read_lock()?;
        let probe_unix_ms = now_unix_ms();
        let windows =
            read_gemini_usage_in_turn(&turn, executable, Some(home), Some(&store.default_home))?;
        Ok((probe_unix_ms, windows))
    }

    fn clear_mismatched_sign_in(
        _store: &AccountsStore,
        _executable: &Path,
        home: &Path,
    ) -> Result<()> {
        let token_path = gemini_profile_token_path(home);
        match fs::remove_file(&token_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// Expose default token path for tests and diagnostics.
pub fn gemini_default_token_path(default_home: &Path) -> PathBuf {
    default_gemini_token_file(default_home)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn validates_google_oauth_sign_in_address_and_code_or_callback_url() {
        assert!(validated_gemini_sign_in_address(
            "https://accounts.google.com/o/oauth2/auth?client_id=abc&response_type=code"
        )
        .is_ok());
        assert_eq!(
            validated_gemini_sign_in_address("https://evil.example/oauth?a=1")
                .unwrap_err()
                .to_string(),
            "Gemini offered a sign-in page Mutator does not recognise, so it was not opened: \
             got https://evil.example/oauth?…, expected https://accounts.google.com/o/oauth2/auth?…"
        );
        let long = format!("{GEMINI_SIGN_IN_ADDRESS}?state={}", "x".repeat(5000));
        assert_eq!(
            validated_gemini_sign_in_address(&long)
                .unwrap_err()
                .to_string(),
            format!(
                "Gemini offered a sign-in address for {GEMINI_SIGN_IN_ADDRESS}?… that is {} bytes \
                 long, more than the 4096 Mutator accepts, so it was not opened",
                long.len()
            )
        );
        let refusal =
            validated_gemini_sign_in_address(&format!("{GEMINI_SIGN_IN_ADDRESS}?state=a<b"))
                .unwrap_err()
                .to_string();
        assert!(
            refusal.starts_with(&format!(
                "Gemini offered a sign-in address for {GEMINI_SIGN_IN_ADDRESS}?… containing characters"
            )) && !refusal.contains("a<b"),
            "{refusal}"
        );
        assert!(
            validated_gemini_sign_in_address("https://accounts.google.com/o/oauth2/auth").is_err()
        );

        assert_eq!(
            validated_gemini_sign_in_code("  4/0AeanS0_test-code  ").unwrap(),
            "4/0AeanS0_test-code"
        );
        assert_eq!(
            validated_gemini_sign_in_code(
                "https://antigravity.google/oauth-callback?state=xyz&code=4/0AeanS0_url"
            )
            .unwrap(),
            "https://antigravity.google/oauth-callback?state=xyz&code=4/0AeanS0_url"
        );
        assert!(validated_gemini_sign_in_code("").is_err());
        assert!(
            validated_gemini_sign_in_code("https://antigravity.google/oauth-callback").is_err()
        );
        assert!(validated_gemini_sign_in_code("code with space").is_err());
    }

    #[test]
    fn managed_gemini_command_strips_display_dbus_and_forces_file_storage() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("acct-1");
        let mut command = Command::new("/usr/bin/true");
        configure_managed_gemini_command(&mut command, &profile);
        let envs: std::collections::BTreeMap<_, _> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            envs.get("HOME").and_then(Option::as_deref),
            Some(profile.to_str().unwrap())
        );
        assert_eq!(
            envs.get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
                .and_then(Option::as_deref),
            Some("1")
        );
        assert_eq!(
            envs.get("BROWSER").and_then(Option::as_deref),
            Some("/usr/bin/false")
        );
        assert_eq!(envs.get("DISPLAY"), Some(&None));
        assert_eq!(envs.get("WAYLAND_DISPLAY"), Some(&None));
        assert_eq!(envs.get("WAYLAND_SOCKET"), Some(&None));
        assert_eq!(envs.get("DBUS_SESSION_BUS_ADDRESS"), Some(&None));
        assert_eq!(envs.get("XAUTHORITY"), Some(&None));
    }

    #[test]
    fn gemini_command_sandbox_blocks_openers_isolates_runtime_and_syncs_default_token() {
        let temp = tempfile::tempdir().unwrap();
        let default_home = temp.path().join("host-gemini");
        let token_path = default_gemini_token_file(&default_home);
        let initial_token = br#"{"auth_method":"consumer","id_token_email":"default@example.invalid","token":{"access_token":"initial-access","refresh_token":"initial-refresh"}}"#;
        write_gemini_token_file(&token_path, initial_token).unwrap();

        let executable = temp.path().join("fake-agy");
        seeddesk_atomic_file::write(
            &executable,
            format!(
                r#"#!/bin/sh
set -eu
[ -z "${{DISPLAY-}}" ]
[ -z "${{WAYLAND_DISPLAY-}}" ]
[ -z "${{WAYLAND_SOCKET-}}" ]
[ -z "${{DBUS_SESSION_BUS_ADDRESS-}}" ]
[ -z "${{XAUTHORITY-}}" ]
[ "${{AGY_CLI_FORCE_FILE_TOKEN_STORAGE-}}" = "1" ]
[ "${{HOME}}" != "{host}" ]
[ -n "${{XDG_RUNTIME_DIR-}}" ]
[ -d "${{XDG_RUNTIME_DIR}}" ]
for opener in xdg-open gio sensible-browser x-www-browser gnome-open kde-open open; do
    if "$opener" "https://accounts.google.com/o/oauth2/auth?test=1" 2>/dev/null; then
        echo "opener $opener unexpectedly succeeded" >&2
        exit 71
    fi
done
token_file="${{ANTIGRAVITY_APP_DATA_DIR}}/antigravity-oauth-token"
grep -q 'initial-access' "$token_file"
printf '%s' '{{"auth_method":"consumer","id_token_email":"default@example.invalid","token":{{"access_token":"refreshed-access","refresh_token":"initial-refresh"}}}}' > "$token_file.new" && mv -- "$token_file.new" "$token_file"
printf '%s\n' '{{"command":{{"data":{{"groups":[{{"name":"Gemini Models","buckets":[{{"window":"5h","remaining_fraction":0.9,"reset_time":"2099-01-01T05:00:00Z"}},{{"window":"weekly","remaining_fraction":0.8,"reset_time":"2099-01-08T00:00:00Z"}}]}}]}}}}}}'
"#,
                host = default_home.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let store = AccountsStore::at(AccountProvider::Gemini, default_home.clone());
        let reads =
            || crate::accounts::gemini_keyring::DEFAULT_TOKEN_READS.with(|reads| reads.get());
        let before = reads();
        let windows = crate::read_gemini_usage(&store, &executable, None).unwrap();
        assert_eq!(windows.len(), 2);
        // The sign-in check and the CLI's sandbox share one reading.
        assert_eq!(reads() - before, 1, "the default token is read once");
        let synced = read_gemini_token_file(&token_path).unwrap().unwrap();
        assert!(String::from_utf8_lossy(&synced).contains("refreshed-access"));
    }

    #[test]
    fn gemini_sign_in_blocks_xdg_open_and_accepts_long_callback_url() {
        let temp = tempfile::tempdir().unwrap();
        let store = AccountsStore::at(AccountProvider::Gemini, temp.path().join("host-gemini"));
        let executable = temp.path().join("fake-agy");
        seeddesk_atomic_file::write(
            &executable,
            r#"#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then
    echo 1.5.21
    exit 0
fi
if [ "$1" = "acp" ] && [ "${2-}" = "--login" ]; then
    [ -z "${DISPLAY-}" ]
    [ -z "${WAYLAND_DISPLAY-}" ]
    [ -z "${WAYLAND_SOCKET-}" ]
    [ -z "${DBUS_SESSION_BUS_ADDRESS-}" ]
    if xdg-open "https://accounts.google.com/o/oauth2/auth?client_id=test" 2>/dev/null; then
        echo "xdg-open unexpectedly succeeded" >&2
        exit 72
    fi
    printf 'Open this link in a browser to log in with Google:\n\n'
    printf '  https://accounts.google.com/o/oauth2/auth?client_id=test&response_type=code\n\n'
    printf 'Then paste the authorization code, or the full URL of the page you land on, and press Enter:\n'
    IFS= read -r code
    case "$code" in
        https://antigravity.google/oauth-callback*code=4/*) ;;
        *) echo "Login failed: unexpected code" >&2; exit 1 ;;
    esac
    mkdir -p "${ANTIGRAVITY_APP_DATA_DIR}"
    token_file="${ANTIGRAVITY_APP_DATA_DIR}/antigravity-oauth-token"
    printf '%s' '{"auth_method":"consumer","id_token_email":"added@example.invalid","token":{"access_token":"added-access","refresh_token":"added-refresh"}}' > "$token_file.new" && chmod 600 "$token_file.new" && mv -- "$token_file.new" "$token_file"
    exit 0
fi
if [ "$1" = "--print" ] && [ "${2-}" = "/usage" ]; then
    grep -q 'added-access' "${ANTIGRAVITY_APP_DATA_DIR}/antigravity-oauth-token"
    printf '%s\n' '{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.95,"reset_time":"2099-01-08T00:00:00Z"}]}]}}}'
    exit 0
fi
exit 91
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

        let login = GeminiLogin::start(store.clone(), executable, None).unwrap();
        let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(30));
        let progress = login
            .await_progress(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                |progress| {
                    matches!(
                        progress,
                        LoginProgress::Waiting { .. }
                            | LoginProgress::Connected
                            | LoginProgress::Failed(_)
                            | LoginProgress::Cancelled
                    )
                },
            )
            .unwrap_or_else(|| {
                panic!("Gemini sign-in never offered a URL: {:?}", login.progress())
            });
        let LoginProgress::Waiting { url, code } = progress else {
            panic!("unexpected Gemini sign-in progress: {progress:?}");
        };
        assert!(code.is_none());
        assert!(url.starts_with(GEMINI_SIGN_IN_ADDRESS));
        let long_callback = format!(
            "https://antigravity.google/oauth-callback?state=xyz&code=4/{}&scope=openid",
            "a".repeat(1400)
        );
        assert!(long_callback.len() > crate::MAX_SIGN_IN_CODE_BYTES);
        login.submit_code(&long_callback).unwrap();
        let outcome = login
            .await_progress(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                |progress| {
                    matches!(
                        progress,
                        LoginProgress::Connected
                            | LoginProgress::Failed(_)
                            | LoginProgress::Cancelled
                    )
                },
            )
            .unwrap_or_else(|| panic!("Gemini sign-in did not finish: {:?}", login.progress()));
        assert_eq!(outcome, LoginProgress::Connected);
        let listed = store.read().unwrap();
        assert!(listed
            .accounts
            .iter()
            .any(|account| account.label == "added@example.invalid"));
    }

    /// A release before the one whose sign-in exchange goes through the
    /// sign-in's proxy is refused with the command that updates it, and its
    /// sign-in program is never started.
    #[test]
    fn gemini_sign_in_refuses_a_cli_release_older_than_its_floor() {
        let temp = tempfile::tempdir().unwrap();
        let store = AccountsStore::at(AccountProvider::Gemini, temp.path().join("host-gemini"));
        let cli = temp.path().join("cli");
        fs::create_dir(&cli).unwrap();
        let executable = cli.join("fake-agy");
        seeddesk_test_seal::descriptors::write_executable(
            &executable,
            br#"#!/bin/sh
printf '%s\n' "$*" >> "$(dirname "$0")/runs" # atomic-write: exempt read only after the fake CLI exited
if [ "$1" = "--version" ]; then
    echo 1.5.20
    exit 0
fi
exit 91
"#,
        )
        .unwrap();
        let login = GeminiLogin::start(store.clone(), executable, None).unwrap();
        let deadline = crate::tests_prelude::test_deadline(Duration::from_secs(30));
        let outcome = login
            .await_progress(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                |progress| {
                    matches!(
                        progress,
                        LoginProgress::Waiting { .. }
                            | LoginProgress::Connected
                            | LoginProgress::Failed(_)
                            | LoginProgress::Cancelled
                    )
                },
            )
            .unwrap_or_else(|| panic!("Gemini sign-in did not finish: {:?}", login.progress()));
        let LoginProgress::Failed(error) = &outcome else {
            panic!("an old Gemini CLI must be refused: {outcome:?}");
        };
        assert!(
            error.contains("Antigravity CLI 1.5.21 or newer")
                && error.contains("1.5.20")
                && error.contains("agy update"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(cli.join("runs")).unwrap(), "--version\n");
        assert_eq!(store.read().unwrap().accounts.len(), 1);
    }

    #[test]
    fn gemini_cli_releases_are_read_as_setup_reads_them() {
        assert_eq!(gemini_cli_release("1.5.21\n"), Some([1, 5, 21]));
        assert_eq!(gemini_cli_release("agy 1.6.0-beta+7"), Some([1, 6, 0]));
        assert_eq!(gemini_cli_release("1.5"), None);
        assert_eq!(gemini_cli_release("1.5.21.4"), None);
        assert_eq!(gemini_cli_release("agy version 1.5.21"), None);
        assert_eq!(gemini_cli_release("1.x.21"), None);
        assert!(GEMINI_SIGN_IN_MINIMUM_VERSION > [1, 5, 20]);
        assert!(GEMINI_QUARANTINE_MINIMUM_VERSION >= [1, 5, 30]);
    }

    #[test]
    fn gemini_quarantine_version_floor_allows_1_5_30_and_refuses_older_or_unreadable() {
        let temp = tempfile::tempdir().unwrap();
        let make_agy = |name: &str, version_line: &str| {
            let path = temp.path().join(name);
            let script = format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n    printf '%s\\n' '{version_line}'\n    exit 0\nfi\nexit 91\n"
            );
            seeddesk_test_seal::descriptors::write_executable(&path, script.as_bytes()).unwrap();
            path
        };

        for supported in ["1.5.30", "1.6.0"] {
            let exe = make_agy(&format!("agy-{supported}"), supported);
            refuse_gemini_release_too_old_for_quarantine(&exe).unwrap_or_else(|error| {
                panic!("{supported} must pass Quarantine floor: {error:#}")
            });
        }

        let old = make_agy("agy-1.5.29", "1.5.29");
        let old_error = refuse_gemini_release_too_old_for_quarantine(&old)
            .unwrap_err()
            .to_string();
        assert_eq!(
            old_error,
            "A Quarantine review needs Antigravity CLI 1.5.30 or newer, and this one is 1.5.29. \
             Update it with agy update, then start the review again."
        );

        let unreadable = make_agy("agy-bad", "not-a-version");
        let unreadable_error = refuse_gemini_release_too_old_for_quarantine(&unreadable)
            .unwrap_err()
            .to_string();
        assert!(
            unreadable_error.contains("has an unsupported CLI"),
            "{unreadable_error}"
        );

        let sign_in_ok = make_agy("agy-1.5.21", "1.5.21");
        let sandbox = GeminiCommandSandbox::for_default_account(&sign_in_ok, None, false).unwrap();
        refuse_gemini_release_too_old_to_sign_in(&sign_in_ok, &sandbox).unwrap();
    }

    #[test]
    fn gemini_accounts_store_supports_more_than_eight_accounts_up_to_sanity_limit() {
        let temp = tempfile::tempdir().unwrap();
        let store = AccountsStore::at(AccountProvider::Gemini, temp.path().join("gemini"));
        for index in 0..12 {
            let mut account = ProviderAccount::default_account(AccountProvider::Gemini.label());
            account.id = format!("{:032x}", index + 1);
            account.label = format!("user{index}@example.invalid");
            account.identity = Some(format!("id-{index}"));
            account.enabled = true;
            store.register(account).unwrap();
        }
        let listed = store.read().unwrap();
        // Default CLI login + 12 added accounts = 13 > old 8-account limit.
        assert_eq!(listed.accounts.len(), 13);
        assert_eq!(
            seeddesk_workflow::provider_accounts::MAX_PROVIDER_ACCOUNTS,
            128
        );
    }
}

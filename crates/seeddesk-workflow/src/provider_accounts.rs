//! The provider accounts a person connects in Mutator Settings, and the one
//! rule every process chooses among them by.
//!
//! The Mutator owns the list: it signs accounts in, reads their usage, and
//! writes `accounts.json` under its settings lock. Other processes, such as
//! the merge manager's automatic repairs, read the same list without the lock
//! — every write replaces the file whole — and choose an account the way a
//! new chat would. Each provider's ordinary state directory is its default
//! account; added accounts are private profiles beneath it.

use crate::{
    agent_models::SecurityOffering,
    merge_manager_protocol::RepairModel,
    provider_usage::{ProviderCapacity, ProviderUsage, UsageWindow},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// How many accounts one provider can have connected, its default one
/// included.
pub const MAX_PROVIDER_ACCOUNTS: usize = 128;
pub const DEFAULT_ACCOUNT: &str = "default";
pub const MAX_ACCOUNTS_BYTES: u64 = 2 * 1024 * 1024;
/// The directory beneath a provider's state directory that holds the list and
/// every added account's private profile.
pub const ACCOUNTS_DIRECTORY_NAME: &str = "seeddesk-accounts";
pub const ACCOUNTS_FILE_NAME: &str = "accounts.json";
const ACCOUNTS_SCHEMA: u32 = 1;
const MAX_ACCOUNT_FAILURE_MARKS: usize = 64;
/// The weekly share an account nothing has spent this week still has left.
/// A new chat takes such an account before it breaks into a part-spent week.
const WHOLE_WEEKLY_ALLOWANCE: u32 = 100;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccount {
    pub id: String,
    pub label: String,
    /// The name this account was given in Settings, or `None` while it is
    /// still known by the address it signed in with.
    #[serde(default)]
    pub name: Option<String>,
    pub identity: Option<String>,
    pub enabled: bool,
    /// Whether a person gave this account priority in Settings. A new chat
    /// starts on an account with priority whenever one of them can serve its
    /// model, and on the others only once none of them can.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub priority: bool,
    /// Manual Settings flag: account usage readings do not report Claude Mythos access.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mythos: bool,
    pub usage: ProviderUsage,
    pub limit_resets_available: Option<u64>,
    /// Display-only decimal text preserving provider precision; never use for eligibility (use
    /// usage.codex_capacity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_balance: Option<String>,
    /// A failure overrides any older, apparently nonempty reading. Each
    /// model keeps its own fence because a model-specific bucket can empty
    /// while another model still has capacity on the same subscription.
    #[serde(default)]
    pub failures: BTreeMap<String, u64>,
    /// Models explicitly refused on this sign-in, by context key. Access to
    /// a program and ordinary access to the same provider ID are distinct.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_refusals: BTreeMap<String, u64>,
    /// Timestamp when stored sign-in was last refused. Blocks all models on this account until a
    /// subsequent reading succeeds or the account is signed in again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_out: Option<u64>,
    /// Absence means unknown access; keeps legacy "codex_model_access" JSON key for compatibility.
    #[serde(
        default,
        rename = "codex_model_access",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_access: Option<ModelAccess>,
}

/// None value for a model means programs were not reported, not denial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelAccess {
    pub read_unix_ms: u64,
    pub models: BTreeMap<String, Option<Vec<String>>>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityAccess {
    Available,
    Unavailable,
    Unknown,
    Stale,
}

impl ModelAccess {
    pub fn is_current(&self, now: u64) -> bool {
        self.error.is_none()
            && now.saturating_sub(self.read_unix_ms) <= crate::provider_usage::USAGE_STALE_AFTER_MS
    }

    pub fn supports(&self, model: &str, program: &str, now: u64) -> bool {
        self.is_current(now) && self.lists(model, Some(program))
    }

    /// Compare the contents of two catalogues, including the last successful
    /// one retained after a probe failed. Admission also checks freshness.
    pub fn lists(&self, model: &str, program: Option<&str>) -> bool {
        self.models.get(model).is_some_and(|programs| {
            program.is_none_or(|required| {
                programs
                    .as_ref()
                    .is_some_and(|values| values.iter().any(|value| value == required))
            })
        })
    }

    /// The models this reading names under Daybreak Blue, whatever its age.
    pub fn blue_models(&self) -> impl Iterator<Item = &str> {
        self.models
            .iter()
            .filter(|(_, programs)| {
                programs
                    .as_ref()
                    .is_some_and(|programs| programs.iter().any(|name| name == "daybreakBlue"))
            })
            .map(|(model, _)| model.as_str())
    }

    pub fn security_access(&self, now: u64) -> SecurityAccess {
        if !self.is_current(now) {
            return SecurityAccess::Stale;
        }
        if self.blue_models().next().is_some() {
            SecurityAccess::Available
        } else if self.models.is_empty() || self.models.values().any(Option::is_none) {
            SecurityAccess::Unknown
        } else {
            SecurityAccess::Unavailable
        }
    }
}

impl ProviderAccount {
    /// The provider's own login, listed under the provider's name until a
    /// reading says what it is signed in as.
    pub fn default_account(provider_label: &str) -> Self {
        Self {
            id: DEFAULT_ACCOUNT.into(),
            label: provider_label.into(),
            name: None,
            identity: None,
            enabled: true,
            priority: false,
            mythos: false,
            usage: ProviderUsage::default(),
            limit_resets_available: None,
            credits_balance: None,
            failures: BTreeMap::new(),
            model_refusals: BTreeMap::new(),
            signed_out: None,
            model_access: None,
        }
    }

    /// What this account is called wherever a person reads it: the name they
    /// gave it, and the address it signed in with until they give it one.
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.label)
    }

    /// The included weekly share, without treating credits as a percentage.
    pub fn weekly_remaining(&self, model: impl Into<RepairModel>, now: u64) -> Option<u32> {
        match self.capacity(model, now) {
            ProviderCapacity::Included(left) => Some(left),
            _ => None,
        }
    }

    /// Access eligibility is independent of quota. Every selection path,
    /// including last-resort resume and login recovery, must use this fence.
    pub fn admits_model(&self, model: impl Into<RepairModel>, now: u64) -> bool {
        let model = model.into();
        let Some(spec) = model.spec() else {
            return true;
        };
        if self.model_refusals.contains_key(spec.context_key) {
            return false;
        }
        let Some(offering) = spec.security_offering() else {
            // Codex asks for the full catalogue, including hidden models.
            // Missing, empty, stale and failed readings leave access unknown.
            return self.model_access.as_ref().is_none_or(|access| {
                !access.is_current(now)
                    || access.models.is_empty()
                    || access.lists(spec.provider_id, None)
            });
        };
        self.signed_out.is_none()
            && match offering {
                SecurityOffering::DaybreakBlue => {
                    self.model_access.as_ref().is_some_and(|access| {
                        spec.codex_access_program
                            .is_some_and(|program| access.supports(spec.provider_id, program, now))
                    })
                }
                SecurityOffering::Mythos => self.mythos,
            }
    }

    pub fn security_access(&self, offering: SecurityOffering, now: u64) -> SecurityAccess {
        if self.signed_out.is_some() {
            return SecurityAccess::Unknown;
        }
        match offering {
            SecurityOffering::DaybreakBlue => self
                .model_access
                .as_ref()
                .map_or(SecurityAccess::Unknown, |access| {
                    access.security_access(now)
                }),
            SecurityOffering::Mythos if self.mythos => SecurityAccess::Available,
            SecurityOffering::Mythos => SecurityAccess::Unavailable,
        }
    }

    pub fn capacity(&self, model: impl Into<RepairModel>, now: u64) -> ProviderCapacity {
        let model = model.into();
        if !self.enabled
            || self.signed_out.is_some()
            || !self.admits_model(model, now)
            || self.quota_fenced(model, now)
        {
            ProviderCapacity::Unavailable
        } else {
            self.usage.capacity(model, now)
        }
    }

    /// Whether the account is known unable to serve this model. A current
    /// authoritative Codex credit reading can cover exhausted included usage.
    pub fn is_exhausted(&self, model: impl Into<RepairModel>, now: u64) -> bool {
        self.capacity(model, now) == ProviderCapacity::Unavailable
    }

    fn quota_fenced(&self, model: RepairModel, now: u64) -> bool {
        let Some(id) = model.provider_id() else {
            return false;
        };
        let read = self.usage.read_unix_ms.unwrap_or_default();
        self.failures.get(id).is_some_and(|failed| {
            read <= *failed || now < failed.saturating_add(60_000)
                // Polling the same credits after a real refusal does not
                // demonstrate recovery. Wait for included capacity or a new
                // sign-in rather than retrying indefinitely on that balance.
                || (model.backend() == Some(crate::merge_manager_protocol::RepairBackend::Codex)
                    && self.usage.codex_capacity.as_ref()
                        .and_then(|facts| facts.credits.as_ref()).is_some_and(|credits| credits.usable())
                    && !matches!(self.usage.capacity(model, now), ProviderCapacity::Included(_)))
        })
    }

    /// When the week this account's reading meters every model by starts
    /// over, or `None` when the reading does not say.
    fn weekly_resets_at(&self) -> Option<u64> {
        self.usage
            .windows
            .iter()
            .find(|window| window.scope.is_none() && window.label == "weekly")
            .and_then(|window| window.resets_at_unix_ms)
    }
}

/// Whether one metered window limits `model`: an unscoped window limits
/// every model, and a scoped one the model it names.
pub fn window_meters_model(window: &UsageWindow, model: impl Into<RepairModel>) -> bool {
    let model = model.into();
    window.scope.as_ref().is_none_or(|scope| {
        model
            .usage_scope_names()
            .iter()
            .any(|name| scope.eq_ignore_ascii_case(name))
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccounts {
    pub schema: u32,
    pub accounts: Vec<ProviderAccount>,
}

impl ProviderAccounts {
    pub fn new(provider_label: &str) -> Self {
        Self {
            schema: ACCOUNTS_SCHEMA,
            accounts: vec![ProviderAccount::default_account(provider_label)],
        }
    }

    /// Reject lists with an unknown schema, >MAX_PROVIDER_ACCOUNTS entries, duplicate or invalid
    /// identities, or oversized entries; formats errors with provider_label.
    pub fn validate(&self, provider_label: &str) -> Result<()> {
        // Every account can be removed, the default one included, so a list
        // may be empty until an account is added.
        ensure!(
            self.schema == ACCOUNTS_SCHEMA && self.accounts.len() <= MAX_PROVIDER_ACCOUNTS,
            "The saved {provider_label} account list is unsupported"
        );
        let mut seen = std::collections::BTreeSet::new();
        for account in &self.accounts {
            ensure!(
                valid_account_id(&account.id) && seen.insert(account.id.as_str()),
                "The saved {provider_label} account list contains an invalid or repeated account"
            );
            ensure!(
                account.label.len() <= 256
                    && account.name.as_ref().is_none_or(|name| name.len() <= 256)
                    && account.failures.len() <= MAX_ACCOUNT_FAILURE_MARKS
                    && account.model_refusals.len() <= MAX_ACCOUNT_FAILURE_MARKS,
                "The saved {provider_label} account entry is too large"
            );
        }
        Ok(())
    }

    /// Selects an enabled account with a current reading for model: priority accounts first, then
    /// unspent full-week accounts (earliest listed), then part-spent by earliest reset (least
    /// remaining breaks ties, unknown reset last), then credit-backed in list order without
    /// comparing balances to percentages.
    pub fn select(&self, model: impl Into<RepairModel>, now: u64) -> Option<&ProviderAccount> {
        self.select_where(model, now, |_| true)
    }

    /// [`Self::select`] among only the accounts `admit` accepts, for a caller
    /// that knows more about an account than its list does, such as a limit a
    /// provider stated to it alone.
    pub fn select_where(
        &self,
        model: impl Into<RepairModel>,
        now: u64,
        admit: impl Fn(&ProviderAccount) -> bool,
    ) -> Option<&ProviderAccount> {
        let model = model.into();
        self.select_among(model, now, |account| account.priority && admit(account))
            .or_else(|| self.select_among(model, now, &admit))
    }

    fn select_among(
        &self,
        model: RepairModel,
        now: u64,
        among: impl Fn(&ProviderAccount) -> bool,
    ) -> Option<&ProviderAccount> {
        let usable = || {
            self.accounts
                .iter()
                .filter(|account| among(account))
                .filter_map(move |account| {
                    account
                        .weekly_remaining(model, now)
                        .map(|left| (left, account))
                })
        };
        let resets_at = |account: &ProviderAccount| account.weekly_resets_at().unwrap_or(u64::MAX);
        usable()
            .find(|(left, _)| *left >= WHOLE_WEEKLY_ALLOWANCE)
            .or_else(|| {
                usable().min_by(|(left, a), (right, b)| {
                    resets_at(a)
                        .cmp(&resets_at(b))
                        .then_with(|| left.cmp(right))
                        .then_with(|| a.id.cmp(&b.id))
                })
            })
            .map(|(_, account)| account)
            .or_else(|| {
                self.accounts.iter().find(|account| {
                    among(account) && account.capacity(model, now) == ProviderCapacity::Credits
                })
            })
    }

    /// Best capacity across enabled accounts, shared by backend selection
    /// and automatic repairs. Credits remain a distinct fallback tier.
    pub fn capacity(&self, model: impl Into<RepairModel>, now: u64) -> ProviderCapacity {
        let model = model.into();
        self.accounts
            .iter()
            .filter(|account| account.enabled)
            .map(|account| account.capacity(model, now))
            .max()
            .unwrap_or(ProviderCapacity::Unavailable)
    }

    /// The strongest catalogued security model any enabled account has
    /// access to. Quota does not hide an entitlement; a chat on an
    /// exhausted one waits.
    pub fn best_security_model(&self, now: u64) -> Option<RepairModel> {
        crate::agent_models::OFFERED
            .iter()
            .copied()
            .map(|index| RepairModel::CATALOGUED[index])
            .filter(|model| {
                self.accounts
                    .iter()
                    .any(|account| account.enabled && account.admits_model(*model, now))
            })
            .filter_map(|model| model.spec()?.security_priority.map(|rank| (rank, model)))
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, model)| model)
    }

    pub fn for_conversation(
        &self,
        previous: Option<&str>,
        model: impl Into<RepairModel>,
        now: u64,
    ) -> Option<&ProviderAccount> {
        let model = model.into();
        let previous = previous
            .and_then(|id| self.account(id))
            .filter(|account| account.enabled && account.admits_model(model, now));
        previous
            .filter(|account| !account.is_exhausted(model, now))
            .or_else(|| self.select(model, now))
            // An unmeasured login cannot displace a chat waiting for its
            // sign-in or quota to recover. If the model itself was refused,
            // the old login is ineligible even for this fallback.
            .or(previous)
            .or_else(|| {
                self.accounts
                    .iter()
                    .find(|account| account.capacity(model, now) == ProviderCapacity::Unknown)
            })
            .or_else(|| {
                self.accounts
                    .iter()
                    .find(|account| account.enabled && account.admits_model(model, now))
            })
    }

    pub fn account(&self, id: &str) -> Option<&ProviderAccount> {
        self.accounts.iter().find(|account| account.id == id)
    }

    /// Whether the provider CLI's own login is listed; once removed, no chats start on it, its
    /// usage is no longer read, and listed accounts stand for themselves.
    pub fn lists_default(&self) -> bool {
        self.account(DEFAULT_ACCOUNT).is_some()
    }

    /// Whether multiple accounts or a non-default account exist, requiring the usage panel to show
    /// per-account rows and chats to name which account they run on.
    pub fn names_each_account(&self) -> bool {
        self.accounts.len() > 1 || !self.lists_default()
    }
}

pub fn valid_account_id(id: &str) -> bool {
    id == DEFAULT_ACCOUNT
        || (id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

pub fn accounts_directory(default_home: &Path) -> PathBuf {
    default_home.join(ACCOUNTS_DIRECTORY_NAME)
}

/// The validated account list of the provider whose state directory is
/// `default_home`, or `None` while the Mutator has never written one: the
/// provider then has only its own login.
pub fn read_provider_accounts(
    default_home: &Path,
    provider_label: &str,
) -> Result<Option<ProviderAccounts>> {
    let Some(accounts) = read_private_json::<ProviderAccounts>(
        &accounts_directory(default_home).join(ACCOUNTS_FILE_NAME),
    )?
    else {
        return Ok(None);
    };
    accounts.validate(provider_label)?;
    Ok(Some(accounts))
}

/// One bounded JSON record this user owns, or `None` when there is none.
pub fn read_private_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.len() <= MAX_ACCOUNTS_BYTES,
        "The account record is not a bounded private file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_ACCOUNTS_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_ACCOUNTS_BYTES,
        "The account record is too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weekly(scope: Option<&str>, used_percent: u32) -> UsageWindow {
        UsageWindow {
            label: "weekly".to_owned(),
            scope: scope.map(str::to_owned),
            used_percent,
            resets_at_unix_ms: None,
        }
    }

    #[test]
    fn a_model_family_scope_meters_every_model_of_that_family_and_no_other() {
        let fable = weekly(Some("Fable"), 100);
        assert!(window_meters_model(&fable, RepairModel::ClaudeFable51));
        assert!(window_meters_model(&fable, RepairModel::ClaudeFable));
        assert!(!window_meters_model(&fable, RepairModel::ClaudeOpus));
        assert!(!window_meters_model(&fable, RepairModel::ClaudeSonnet));
        assert!(window_meters_model(
            &weekly(Some("opus"), 1),
            RepairModel::ClaudeOpus
        ));
        assert!(window_meters_model(
            &weekly(None, 1),
            RepairModel::CodexAstra
        ));
        // Codex names a model's own limit by its display name, and a newer
        // Sol's limit never stops the older one.
        let sol = weekly(Some("GPT-6.1-Sol"), 100);
        assert!(window_meters_model(&sol, RepairModel::CodexSol61));
        assert!(!window_meters_model(&sol, RepairModel::CodexSol));
    }

    #[test]
    fn an_exhausted_scoped_week_keeps_only_its_own_model_off_an_account() {
        let mut account = ProviderAccount::default_account("Claude");
        account
            .usage
            .record_reading(vec![weekly(None, 20), weekly(Some("Fable"), 100)], 1_000);
        assert!(account.is_exhausted(RepairModel::ClaudeFable51, 1_001));
        assert_eq!(
            account.weekly_remaining(RepairModel::ClaudeOpus, 1_001),
            Some(80)
        );
        let mut listed = ProviderAccounts::new("Claude");
        listed.accounts = vec![account];
        assert!(listed.select(RepairModel::ClaudeFable51, 1_001).is_none());
        assert!(listed.select(RepairModel::ClaudeOpus, 1_001).is_some());
    }

    /// Guards earliest-reset draining plus tie-breakers: equal reset times drain least remaining
    /// allowance first, and unknown reset times sort last.
    #[test]
    fn a_part_spent_week_that_starts_over_soonest_is_drained_first() {
        let now = 1_000_000;
        let hour = 3_600_000;
        let account = |id: &str, used, resets_in: Option<u64>| {
            let mut account = ProviderAccount::default_account("Claude");
            account.id = id.to_owned();
            account.usage.record_reading(
                vec![UsageWindow {
                    resets_at_unix_ms: resets_in.map(|hours| now + hours * hour),
                    ..weekly(None, used)
                }],
                now,
            );
            account
        };
        let (first, second, third) = ("a".repeat(32), "b".repeat(32), "c".repeat(32));
        let mut listed = ProviderAccounts::new("Claude");
        listed.accounts = vec![
            account(DEFAULT_ACCOUNT, 80, Some(90)),
            account(&first, 10, Some(40)),
            account(&second, 70, Some(160)),
            account(&third, 90, None),
        ];
        let chosen = |listed: &ProviderAccounts| {
            listed
                .select(RepairModel::ClaudeOpus, now + 1)
                .map(|account| account.id.clone())
        };
        assert_eq!(
            chosen(&listed),
            Some(first.clone()),
            "the week starting over first is drained, not the one with least left"
        );

        listed.accounts[0].usage.windows[0].resets_at_unix_ms = Some(now + 40 * hour);
        assert_eq!(chosen(&listed), Some(DEFAULT_ACCOUNT.to_owned()));

        listed.accounts[0].usage.windows[0].used_percent = 100;
        listed.accounts[1].usage.windows[0].used_percent = 100;
        assert_eq!(chosen(&listed), Some(second));

        listed.accounts[2].enabled = false;
        assert_eq!(chosen(&listed), Some(third));
    }

    #[test]
    fn a_caller_can_hold_an_account_back_from_the_shared_choice() {
        let account = |id: &str, used| {
            let mut account = ProviderAccount::default_account("Claude");
            account.id = id.to_owned();
            account
                .usage
                .record_reading(vec![weekly(None, used)], 1_000);
            account
        };
        let mut listed = ProviderAccounts::new("Claude");
        listed.accounts = vec![account(DEFAULT_ACCOUNT, 40), account(&"a".repeat(32), 70)];
        let chosen = |admit: &dyn Fn(&ProviderAccount) -> bool| {
            listed
                .select_where(RepairModel::ClaudeOpus, 1_001, admit)
                .map(|account| account.id.clone())
        };
        assert_eq!(chosen(&|_| true), Some("a".repeat(32)));
        assert_eq!(
            chosen(&|account| account.id == DEFAULT_ACCOUNT),
            Some(DEFAULT_ACCOUNT.to_owned())
        );
        assert_eq!(chosen(&|_| false), None);
    }

    fn credit_account(
        weekly_used: u32,
        session_used: u32,
        has_credits: bool,
        unlimited: bool,
    ) -> ProviderAccount {
        use crate::provider_usage::{CodexCapacity, CodexCredits};
        let mut account = ProviderAccount::default_account("Codex");
        account.usage.record_reading(
            vec![
                weekly(None, weekly_used),
                UsageWindow {
                    label: "5-hour".into(),
                    ..weekly(None, session_used)
                },
            ],
            1_000,
        );
        account.usage.codex_capacity = Some(CodexCapacity {
            credits: Some(CodexCredits {
                has_credits,
                unlimited,
            }),
            ..CodexCapacity::default()
        });
        account
    }

    #[test]
    fn codex_credits_cover_either_or_both_exhausted_included_windows() {
        for (week, session) in [(100, 20), (31, 100), (100, 100)] {
            for (has_credits, unlimited) in [(true, false), (false, true)] {
                let account = credit_account(week, session, has_credits, unlimited);
                let listed = ProviderAccounts {
                    schema: ACCOUNTS_SCHEMA,
                    accounts: vec![account],
                };
                assert_eq!(
                    listed.capacity(RepairModel::CodexAstra, 1_001),
                    ProviderCapacity::Credits
                );
                assert_eq!(
                    listed.select(RepairModel::CodexAstra, 1_001).unwrap().id,
                    DEFAULT_ACCOUNT
                );
                assert_eq!(
                    listed.accounts[0].weekly_remaining(RepairModel::CodexAstra, 1_001),
                    None
                );
                assert!(listed.select(RepairModel::ClaudeOpus, 1_001).is_none());
            }
            let mut account = credit_account(week, session, false, false);
            account.credits_balance = Some("61498.125".into());
            assert!(
                account.is_exhausted(RepairModel::CodexAstra, 1_001),
                "display balance grants nothing"
            );
            account.usage.codex_capacity = None;
            assert!(account.is_exhausted(RepairModel::CodexAstra, 1_001));
        }
    }

    #[test]
    fn included_allowance_precedes_credits_within_each_explicit_priority_tier() {
        let mut credit = credit_account(100, 100, true, false);
        credit.id = "a".repeat(32);
        let mut included = credit_account(90, 20, false, false);
        included.id = "b".repeat(32);
        let mut listed = ProviderAccounts {
            schema: ACCOUNTS_SCHEMA,
            accounts: vec![credit, included],
        };
        assert_eq!(
            listed.select(RepairModel::CodexAstra, 1_001).unwrap().id,
            "b".repeat(32)
        );
        listed.accounts[0].priority = true;
        assert_eq!(
            listed.select(RepairModel::CodexAstra, 1_001).unwrap().id,
            "a".repeat(32)
        );
        listed.accounts[0].signed_out = Some(1_000);
        assert_eq!(
            listed.select(RepairModel::CodexAstra, 1_001).unwrap().id,
            "b".repeat(32)
        );
    }

    #[test]
    fn stale_credits_and_real_refusals_never_supply_automatic_capacity() {
        use crate::provider_usage::USAGE_STALE_AFTER_MS;
        let model = RepairModel::CodexAstra;
        let original = credit_account(100, 100, true, false);
        let mut account = original.clone();
        assert!(account.is_exhausted(model, 1_001 + USAGE_STALE_AFTER_MS));
        account.usage.record_failure("read failed", 1_001);
        assert!(account.is_exhausted(model, 1_002));
        account = original.clone();
        account.signed_out = Some(1_000);
        assert!(account.is_exhausted(model, 1_001));
        account = original.clone();
        account.usage.windows.push(weekly(Some("GPT-6-Astra"), 100));
        assert!(account.is_exhausted(model, 1_001));
        assert!(!account.is_exhausted(RepairModel::CodexSol61, 1_001));
        account = original.clone();
        account
            .usage
            .codex_capacity
            .as_mut()
            .unwrap()
            .refused_scopes
            .push(None);
        assert!(account.is_exhausted(model, 1_001));
        account = original;
        account
            .failures
            .insert(model.provider_id().unwrap().into(), 1_001);
        // Even repeated fresh readings of the same credit eligibility cannot
        // erase a real quota refusal while included usage is still spent.
        account.usage.read_unix_ms = Some(62_000);
        assert!(account.is_exhausted(model, 62_001));
        assert!(!account.is_exhausted(RepairModel::CodexSol61, 62_001));
        let windows = std::mem::take(&mut account.usage.windows);
        assert!(account.is_exhausted(model, 62_001 + USAGE_STALE_AFTER_MS));
        account.usage.windows = windows;
        account
            .usage
            .windows
            .iter_mut()
            .for_each(|window| window.used_percent = 10);
        assert_eq!(
            account.capacity(model, 62_001),
            ProviderCapacity::Included(90)
        );
    }

    #[test]
    fn the_store_reader_answers_none_until_the_mutator_writes_a_list() {
        let home = tempfile::tempdir().unwrap();
        assert!(read_provider_accounts(home.path(), "Claude")
            .unwrap()
            .is_none());
        std::fs::create_dir(accounts_directory(home.path())).unwrap();
        let listed = ProviderAccounts::new("Claude");
        seeddesk_atomic_file::write(
            accounts_directory(home.path()).join(ACCOUNTS_FILE_NAME),
            serde_json::to_vec(&listed).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_provider_accounts(home.path(), "Claude").unwrap(),
            Some(listed)
        );
    }
}

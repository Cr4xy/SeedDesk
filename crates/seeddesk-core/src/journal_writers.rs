//! Which journal lines belong to this account's SeedDesk, for every reader
//! that freezes them: the Mutator's raw journal snapshot and the broker's
//! application crash capsule.

/// Queried by identifier, not unit, because launched apps log from the login session cgroup rather
/// than the service unit. Because writers choose `SyslogIdentifier`, [`SeedDeskJournalWriters`]
/// binds it to journald-set fields.
pub const SEEDDESK_JOURNAL_IDENTIFIER_MATCH: &str = "SYSLOG_IDENTIFIER=seeddesk";

/// The root-run SeedDesk service of the older system-wide launch, whose
/// broker wrote as root. Its lines stay in the journal after a move to the
/// account launch.
const SEEDDESK_ROOT_SERVICE_UNIT: &str = "seeddesk.service";
/// The display-manager login preparer, one instance per connection. systemd
/// names a connection's instance `<connection>-<peer PID>-<peer UID>`.
const SEEDDESK_LOGIN_PREPARER_UNIT_PREFIX: &str = "seeddesk-login-preparer@";

/// Filter by _UID since SYSLOG_IDENTIFIER is spoofable; UID 0 is restricted to SeedDesk root units
/// (attributed by journald).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedDeskJournalWriters {
    account_uid: u32,
    root_units: std::collections::BTreeSet<String>,
}

impl SeedDeskJournalWriters {
    /// `recorded_units` is `journalctl --field=_SYSTEMD_UNIT` output; only this account's preparer
    /// instances are taken from it since their names cannot be known in advance. Passing an empty
    /// list keeps only the fixed root units.
    pub fn new(account_uid: u32, account_name: Option<&str>, recorded_units: &str) -> Self {
        let mut root_units =
            std::collections::BTreeSet::from([SEEDDESK_ROOT_SERVICE_UNIT.to_owned()]);
        root_units
            .extend(account_name.and_then(crate::authentication::identity::console_login_unit));
        root_units.extend(
            recorded_units
                .lines()
                .filter(|unit| login_preparer_unit_of(unit) == Some(account_uid))
                .map(str::to_owned),
        );
        Self {
            account_uid,
            root_units,
        }
    }

    /// The journalctl matches: the identifier with the account's own UID, or
    /// the identifier with UID 0 in one of the root units. Matches on one field
    /// are alternatives, and `+` separates the two alternatives.
    pub fn match_arguments(&self) -> Vec<String> {
        let mut arguments = vec![
            SEEDDESK_JOURNAL_IDENTIFIER_MATCH.to_owned(),
            format!("_UID={}", self.account_uid),
            "+".to_owned(),
            SEEDDESK_JOURNAL_IDENTIFIER_MATCH.to_owned(),
            "_UID=0".to_owned(),
        ];
        arguments.extend(
            self.root_units
                .iter()
                .map(|unit| format!("_SYSTEMD_UNIT={unit}")),
        );
        arguments
    }
}

fn login_preparer_unit_of(unit: &str) -> Option<u32> {
    let instance = unit
        .strip_prefix(SEEDDESK_LOGIN_PREPARER_UNIT_PREFIX)?
        .strip_suffix(".service")?;
    let parts: Vec<&str> = instance.split('-').collect();
    let [connection, pid, uid] = parts.as_slice() else {
        return None;
    };
    let decimal = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !(decimal(connection) && decimal(pid) && decimal(uid)) {
        return None;
    }
    uid.parse().ok()
}

#[cfg(test)]
#[path = "journal_writers_tests.rs"]
mod tests;

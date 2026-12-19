use super::*;

#[test]
fn a_frozen_journal_window_takes_only_lines_the_journal_attributes_to_this_account() {
    // `journalctl --field=_SYSTEMD_UNIT` names every unit any readable journal
    // file mentions, other accounts' included.
    let recorded_units = "\
session-4.scope
seeddesk.service
seeddesk-login@seedtest.service
seeddesk-login@intruder.service
seeddesk-login-preparer@0-4242-1000.service
seeddesk-login-preparer@7-5151-1000.service
seeddesk-login-preparer@1-4343-1001.service
seeddesk-login-preparer@2-4444-0.service
seeddesk-login-preparer@3-unknown.service
seeddesk-login-preparer@4-45-x1000.service
seeddesk-login-preparer@5-46-1000-1.service
seeddesk-login-preparer@-47-1000.service
seeddesk-login-preparer@8-48-1000.socket
user@1000.service
";
    let writers = SeedDeskJournalWriters::new(1000, Some("seedtest"), recorded_units);
    // Writers choose `SYSLOG_IDENTIFIER`, so it must bind to this account's UID or root within
    // SeedDesk's units for this account. Excludes other accounts' console/preparer units and
    // arbitrary root units.
    assert_eq!(
        writers.match_arguments(),
        vec![
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=1000",
            "+",
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=0",
            "_SYSTEMD_UNIT=seeddesk-login-preparer@0-4242-1000.service",
            "_SYSTEMD_UNIT=seeddesk-login-preparer@7-5151-1000.service",
            "_SYSTEMD_UNIT=seeddesk-login@seedtest.service",
            "_SYSTEMD_UNIT=seeddesk.service",
        ]
    );
    // An account name systemd would escape is asked for the way systemd names
    // its console unit; one NSS did not resolve leaves only the units the
    // journal itself names.
    assert!(SeedDeskJournalWriters::new(1000, Some("a-b"), "")
        .match_arguments()
        .contains(&"_SYSTEMD_UNIT=seeddesk-login@a\\x2db.service".to_owned()));
    assert_eq!(
        SeedDeskJournalWriters::new(1001, None, recorded_units).match_arguments(),
        vec![
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=1001",
            "+",
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=0",
            "_SYSTEMD_UNIT=seeddesk-login-preparer@1-4343-1001.service",
            "_SYSTEMD_UNIT=seeddesk.service",
        ]
    );
    // A reader that lists no units, as the crash capsule does, still binds
    // root's lines to the fixed root units for this account alone.
    assert_eq!(
        SeedDeskJournalWriters::new(1000, Some("seedtest"), "").match_arguments(),
        vec![
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=1000",
            "+",
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=0",
            "_SYSTEMD_UNIT=seeddesk-login@seedtest.service",
            "_SYSTEMD_UNIT=seeddesk.service",
        ]
    );
}

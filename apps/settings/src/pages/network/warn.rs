//! What Settings is still warning the desktop about this machine's networking.
//!
//! SeedDesk's warning triangle is a list of things that are **still true**, and
//! the network has three of them: a machine that has been off every
//! network for long enough that somebody probably did not mean it to be, a
//! machine on a network that wants somebody to sign in before it lets anything
//! through, and a machine whose network manager never came back. All three are
//! things a person would deal with if they knew, and all three go away the
//! moment they do — which is what makes them warnings rather than notifications
//! this app never sends.
//!
//! A network that merely seems not to reach the internet is deliberately not
//! one of them. All this app knows about that is the network manager's own
//! connectivity check, which fails for reasons that have nothing to do with the
//! internet — a blocked check server, a slow resolver, a VPN being rebuilt — and
//! runs only every few minutes, so its answer goes on standing long after the
//! network recovered. A row resting on it was wrong far more often than it was
//! useful, and somebody whose internet really is gone finds out from everything
//! else they are doing. The window still shows how far the network reaches.
//!
//! None of the rows is raised the instant it becomes true. A machine goes
//! offline for a moment every time a laptop lid closes, a network takes a few
//! seconds to hand out an address, and a network manager takes a little while
//! to start at the beginning of a session; a badge for any of those would be
//! the desktop shouting about something nobody has got wrong. Each row
//! therefore states the moment it starts standing at, and the desktop puts it
//! up then — with the window long since closed, and without this app having to
//! stay awake for it.
//!
//! Every row names the network page as the section a press on it opens, so a
//! person who presses one finds Settings on the page that deals with it rather
//! than on whichever page it opens on.
//!
//! The document is written through the shared writer
//! (`seeddesk_app_services::warnings`), by Settings' background half and by
//! nothing else.
//! One writer means the rows are always the whole truth about this machine's
//! networking as it currently stands, rather than two processes each stating
//! the part of it they happen to know. It is Settings' one document, so a page
//! that comes to have warnings of its own states them through the same half.

#[allow(unused_imports)]
use crate::pages::network::enterprise::MethodPresentation as _;
#[allow(unused_imports)]
use crate::pages::network::model::{
    DevicePresentation as _, KindPresentation as _, NetworkPresentation as _,
    ReachPresentation as _, SecurityPresentation as _, StatePresentation as _,
};
use std::path::Path;

use seeddesk_app_services::warnings::{Warning, WarningList};

/// Settings' catalog identity, which its warnings document is named for.
const APPLICATION: &str = "settings";

/// The section of Settings a press on one of these rows opens: the network
/// page, by the name the desktop asks for it by.
const SECTION: &str = "network";

pub const OFFLINE_KEY: &str = "offline";
pub const PORTAL_KEY: &str = "portal";
pub const NO_MANAGER_KEY: &str = "no-manager";

/// How long a machine may be off every network before saying so is telling
/// somebody something they did not already know. Closing a laptop lid, walking
/// between two rooms, or restarting a router all cost a minute or two.
pub const OFFLINE_GRACE: u64 = 3 * 60;

/// Grace period (2 min) before warning on a captive portal: portals are positively detected rather
/// than failed checks, so this only covers newly joined networks being signed into.
pub const PORTAL_GRACE: u64 = 2 * 60;

/// How long a session may go without a network manager before that is worth a
/// row. A session starts its services, and the start of a session is exactly
/// when this app's half is started too.
pub const NO_MANAGER_GRACE: u64 = 60;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Concerns {
    pub missing_since: Option<u64>,
    pub offline_since: Option<u64>,
    pub portal_since: Option<u64>,
}

fn row(key: &str, title: &str, detail: &str, since: u64, grace: u64) -> Warning {
    Warning {
        show_after: i64::try_from(since.saturating_add(grace)).ok(),
        section: Some(SECTION.to_owned()),
        ..Warning::new(key, title, detail)
    }
}

#[must_use]
fn rows(concerns: &Concerns) -> Vec<Warning> {
    let mut rows = Vec::new();
    if let Some(since) = concerns.missing_since {
        rows.push(row(
            NO_MANAGER_KEY,
            crate::service_locale::text("This machine's network manager is not answering"),
            crate::service_locale::text(
                "Nothing can be connected or disconnected until it is back",
            ),
            since,
            NO_MANAGER_GRACE,
        ));
    }
    if let Some(since) = concerns.offline_since {
        rows.push(row(
            OFFLINE_KEY,
            crate::service_locale::text("This machine is not on any network"),
            crate::service_locale::text("Open Network in Settings to connect one"),
            since,
            OFFLINE_GRACE,
        ));
    }
    if let Some(since) = concerns.portal_since {
        rows.push(row(
            PORTAL_KEY,
            crate::service_locale::text("This network wants somebody to sign in"),
            crate::service_locale::text("Open it in a browser to get the rest of the way"),
            since,
            PORTAL_GRACE,
        ));
    }
    rows
}

#[cfg(test)]
pub fn document(concerns: &Concerns) -> Result<String, String> {
    WarningList::document(&rows(concerns))
}

/// Writes the warning list under `home` only if its content changed; returns `Ok(true)` if written.
pub fn publish(home: &Path, concerns: &Concerns) -> Result<bool, String> {
    WarningList::below(home, APPLICATION).publish(&rows(concerns))
}

#[cfg(test)]
mod tests {
    use super::{
        document, publish, rows, Concerns, APPLICATION, NO_MANAGER_GRACE, NO_MANAGER_KEY,
        OFFLINE_GRACE, OFFLINE_KEY, PORTAL_GRACE, PORTAL_KEY,
    };
    use seeddesk_app_services::warnings::WarningList;
    use seeddesk_app_storage::test_support::Directory;
    use std::path::Path;

    fn after(since: u64, grace: u64) -> Option<i64> {
        i64::try_from(since + grace).ok()
    }

    #[test]
    fn a_machine_nobody_needs_warning_about_states_no_rows() {
        let concerns = Concerns::default();
        assert!(rows(&concerns).is_empty());
        let encoded = document(&concerns).expect("a document");
        assert!(encoded.contains("\"schema\": 1"), "{encoded}");
        assert!(encoded.contains("\"warnings\": []"), "{encoded}");
    }

    #[test]
    fn a_machine_on_no_network_is_only_a_row_once_it_has_been_a_while() {
        let stated = rows(&Concerns {
            offline_since: Some(1_000),
            ..Concerns::default()
        });
        assert_eq!(stated.len(), 1);
        assert_eq!(stated[0].key, OFFLINE_KEY);
        assert_eq!(stated[0].title, "This machine is not on any network");
        assert_eq!(stated[0].show_after, after(1_000, OFFLINE_GRACE));
    }

    #[test]
    fn a_network_that_wants_a_sign_in_says_so_after_a_while() {
        let portal = rows(&Concerns {
            portal_since: Some(50),
            ..Concerns::default()
        });
        assert_eq!(portal.len(), 1);
        assert_eq!(portal[0].key, PORTAL_KEY);
        assert_eq!(portal[0].title, "This network wants somebody to sign in");
        assert!(portal[0].detail.contains("browser"));
        assert_eq!(portal[0].show_after, after(50, PORTAL_GRACE));
    }

    #[test]
    fn a_missing_network_manager_is_a_row_after_a_session_has_had_time_to_start_one() {
        let stated = rows(&Concerns {
            missing_since: Some(500),
            ..Concerns::default()
        });
        assert_eq!(stated.len(), 1);
        assert_eq!(stated[0].key, NO_MANAGER_KEY);
        assert_eq!(stated[0].show_after, after(500, NO_MANAGER_GRACE));
    }

    #[test]
    fn each_concern_is_one_row_and_no_more() {
        let stated = rows(&Concerns {
            missing_since: Some(1),
            offline_since: Some(2),
            portal_since: Some(3),
        });
        assert_eq!(stated.len(), 3);
        let mut keys = stated
            .iter()
            .map(|row| row.key.as_str())
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(keys, vec![NO_MANAGER_KEY, OFFLINE_KEY, PORTAL_KEY]);
    }

    #[test]
    fn the_document_is_written_once_and_then_only_when_it_changes() {
        let home = Directory::new("sd-settings-warn-publish");
        let concerns = Concerns {
            offline_since: Some(1_000),
            ..Concerns::default()
        };
        assert!(publish(&home.path, &concerns).expect("a first write"));
        assert!(
            !publish(&home.path, &concerns).expect("a second look"),
            "nothing has changed, so nothing is written"
        );
        let list = WarningList::below(&home.path, APPLICATION);
        let written = std::fs::read_to_string(list.path()).expect("the document");
        assert_eq!(written, document(&concerns).expect("a document"));

        assert!(publish(&home.path, &Concerns::default()).expect("a clearing write"));
        let cleared = std::fs::read_to_string(list.path()).expect("the document");
        assert!(cleared.contains("\"warnings\": []"), "{cleared}");
    }

    #[test]
    fn the_document_is_where_the_desktop_looks_for_this_app() {
        assert!(WarningList::below(Path::new("/home/somebody"), APPLICATION)
            .path()
            .ends_with(".local/state/seeddesk/warnings/settings.json"));
    }

    #[test]
    fn every_row_opens_the_network_page() {
        let encoded = document(&Concerns {
            missing_since: Some(1),
            offline_since: Some(2),
            portal_since: Some(3),
        })
        .expect("a document");
        let parsed: serde_json::Value = serde_json::from_str(&encoded).expect("JSON");
        let rows = parsed["warnings"].as_array().expect("rows");
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row["section"], "network", "{row}");
            assert_eq!(
                crate::activation::page_of(row["section"].as_str().unwrap_or_default()),
                Some(crate::page::PageId::Network)
            );
        }
    }
    #[test]
    fn german_background_rows_rebuild_without_changing_activation_or_grace() {
        use seeddesk_locale::Language;
        let concerns = Concerns {
            missing_since: Some(10),
            offline_since: Some(20),
            portal_since: Some(30),
        };
        let english = crate::service_locale::in_language(Language::English, || rows(&concerns));
        let german = crate::service_locale::in_language(Language::German, || rows(&concerns));
        assert_eq!(
            german
                .iter()
                .find(|row| row.key == PORTAL_KEY)
                .unwrap()
                .title,
            "Dieses Netzwerk erfordert eine Anmeldung"
        );
        for (before, after) in english.iter().zip(&german) {
            assert_eq!(before.key, after.key);
            assert_eq!(before.section, after.section);
            assert_eq!(before.show_after, after.show_after);
            assert_ne!(before.title, after.title);
            assert_ne!(before.detail, after.detail);
        }
    }
}

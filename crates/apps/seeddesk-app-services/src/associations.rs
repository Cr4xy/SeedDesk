//! One reading of a person's application associations, for every app that
//! shows or changes one.
//!
//! The MIME Applications specification puts a person's choices in a short list
//! of files consulted in a fixed order, and every desktop on the machine reads
//! that same list. This module is that order, once: which files there are,
//! which of them a person can write, what the three association groups in each
//! of them mean, and how a choice is recorded so that the next program to look
//! finds it.
//!
//! Two questions are deliberately kept apart. **What opens this today** is
//! [`resolve`], which reads the whole chain including the machine's own files,
//! so a settings window can say that a choice was inherited rather than made.
//! **What did this person choose** is [`user_choice`], which reads only the
//! files a person's own tools write; that is the narrower question a file being
//! opened asks, because a vendor default that cannot start is not a promise
//! anybody made and must not stop the file from opening.
//!
//! Writing is always read-modify-write against the file as it is at that
//! moment, never against a copy held while a window was open: another program
//! on this machine may have written a line between the two, and the whole file
//! is what would be lost. Nothing here holds a parsed file across an edit.

pub use crate::association_backend::*;
#[cfg(test)]
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(test)]
fn shadowing_paths(written: &Path) -> Vec<PathBuf> {
    user_chain()
        .into_iter()
        .map(|source| source.path)
        .take_while(|path| path != written)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &Path, scope: Scope) -> Source {
        Source {
            path: path.to_path_buf(),
            scope,
        }
    }

    #[test]
    fn a_link_scheme_and_a_repository_app_have_exact_spellings() {
        assert_eq!(scheme_type("HTTPS"), "x-scheme-handler/https");
        assert_eq!(type_scheme("x-scheme-handler/mailto"), Some("mailto"));
        assert_eq!(type_scheme("text/plain"), None);
        assert_eq!(seeddesk_association_id("paint"), "seeddesk-paint.desktop");
        assert_eq!(
            seeddesk_application_id("seeddesk-paint.desktop"),
            Some("paint")
        );
        assert_eq!(seeddesk_application_id("seeddesk-.desktop"), None);
        assert_eq!(seeddesk_application_id("firefox.desktop"), None);
    }

    #[test]
    fn only_a_table_holdable_identity_and_type_are_accepted() {
        assert!(valid_association_id("org.gnome.TextEditor.desktop"));
        assert!(!valid_association_id("../etc/passwd"));
        assert!(!valid_association_id("a b.desktop"));
        assert!(!valid_association_id(&"x".repeat(256)));
        assert!(valid_mime_type("x-scheme-handler/https"));
        assert!(valid_mime_type("inode/directory"));
        assert!(!valid_mime_type("text"));
        assert!(!valid_mime_type("text/plain;charset=utf-8"));
        assert!(!valid_mime_type("a/b/c"));
    }

    #[test]
    fn the_three_groups_are_read_apart_and_only_the_first_default_counts() {
        let contents = "[Added Associations]\ntext/plain=extra.desktop;other.desktop;\n\
                        [Removed Associations]\ntext/plain=banished.desktop;\n\
                        [Default Applications]\ntext/plain=chosen.desktop;second.desktop;\n\
                        [Default Applications]\ntext/plain=later.desktop;\n";
        let file = File::parse(contents);
        assert_eq!(
            file.default.get("text/plain"),
            Some(&vec![
                "chosen.desktop".to_owned(),
                "second.desktop".to_owned()
            ])
        );
        assert_eq!(
            file.added.get("text/plain"),
            Some(&vec![
                "extra.desktop".to_owned(),
                "other.desktop".to_owned()
            ])
        );
        assert_eq!(
            file.removed.get("text/plain"),
            Some(&vec!["banished.desktop".to_owned()])
        );
        assert_eq!(file.default.get("image/png"), None);
    }

    #[test]
    fn an_explicit_nothing_is_told_from_saying_nothing() {
        let file = File::parse("[Default Applications]\ntext/plain=\n");
        assert_eq!(file.default.get("text/plain"), Some(&Vec::new()));
        assert_eq!(file.default.get("audio/mpeg"), None);
    }

    /// A type is one key however it was spelled, because a table that told
    /// `Text/Plain` from `text/plain` would hold two answers for one thing.
    #[test]
    fn a_types_spelling_is_folded_and_a_key_no_table_can_hold_is_dropped() {
        let file = File::parse(
            "[Default Applications]\nTEXT/Plain=chosen.desktop;\nnonsense=other.desktop;\n",
        );
        assert_eq!(
            file.default.get("text/plain"),
            Some(&vec!["chosen.desktop".to_owned()])
        );
        assert_eq!(file.default.len(), 1);
    }

    #[test]
    fn a_user_file_wins_and_the_machines_own_answer_is_reported_as_inherited() {
        let directory = crate::test_support::Directory::new("associations-precedence");
        let root = &directory.path;
        let user = root.join("user-mimeapps.list");
        let system = root.join("system-mimeapps.list");
        seeddesk_atomic_file::write(
            &system,
            "[Default Applications]\ntext/plain=vendor.desktop;\n\
             [Added Associations]\ntext/plain=vendor.desktop;spare.desktop;\n",
        )
        .unwrap();
        let sources = [source(&user, Scope::User), source(&system, Scope::System)];

        let inherited = resolve_in(&sources, "text/plain");
        assert_eq!(inherited.effective.as_deref(), Some("vendor.desktop"));
        assert!(!inherited.is_user_override());
        assert_eq!(inherited.origin.as_ref().unwrap().scope, Scope::System);
        assert_eq!(inherited.added, ["vendor.desktop", "spare.desktop"]);

        seeddesk_atomic_file::write(&user, "[Default Applications]\ntext/plain=mine.desktop;\n")
            .unwrap();
        let chosen = resolve_in(&sources, "text/plain");
        assert_eq!(chosen.effective.as_deref(), Some("mine.desktop"));
        assert!(chosen.is_user_override());
        assert!(chosen.is_shared_with_other_desktops());
        assert_eq!(chosen.user_scope, Some(Scope::User));
    }

    #[test]
    fn a_desktop_specific_user_file_shadows_the_shared_one_and_is_not_shared() {
        let directory = crate::test_support::Directory::new("associations-desktop-specific");
        let root = &directory.path;
        let specific = root.join("seeddesk-mimeapps.list");
        let shared = root.join("mimeapps.list");
        seeddesk_atomic_file::write(
            &specific,
            "[Default Applications]\ntext/plain=seeddesk-notepad.desktop;\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            &shared,
            "[Default Applications]\ntext/plain=shared.desktop;\n",
        )
        .unwrap();
        let sources = [
            source(&specific, Scope::UserDesktop),
            source(&shared, Scope::User),
        ];
        let resolution = resolve_in(&sources, "text/plain");
        assert_eq!(
            resolution.effective.as_deref(),
            Some("seeddesk-notepad.desktop")
        );
        assert!(resolution.is_user_override());
        assert!(
            !resolution.is_shared_with_other_desktops(),
            "a desktop-specific choice is this desktop's alone"
        );
    }

    #[test]
    fn a_default_is_written_the_way_xdg_mime_writes_one() {
        let written = with_default("", "text/plain", "editor.desktop");
        assert_eq!(
            written,
            "[Default Applications]\ntext/plain=editor.desktop;\n\n[Added Associations]\ntext/plain=editor.desktop;\n"
        );
        let existing = "# mine\n[Added Associations]\nimage/png=viewer.desktop;\ntext/plain=old.desktop;editor.desktop;\n\n[Default Applications]\nimage/png=viewer.desktop\ntext/plain=old.desktop;\n";
        let written = with_default(existing, "text/plain", "editor.desktop");
        assert_eq!(
            written,
            "# mine\n[Added Associations]\nimage/png=viewer.desktop;\ntext/plain=editor.desktop;old.desktop;\n\n[Default Applications]\nimage/png=viewer.desktop\ntext/plain=editor.desktop;\n"
        );
        let again = with_default(&written, "text/plain", "editor.desktop");
        assert_eq!(
            again, written,
            "recording the same choice twice changes nothing"
        );
        let other = with_default(&written, "text/x-rust", "seeddesk-notepad.desktop");
        assert!(other.contains("text/x-rust=seeddesk-notepad.desktop;\n"));
        assert!(other.contains("text/plain=editor.desktop;\n"));
    }

    #[test]
    fn matching_mime_keys_keep_their_spelling_and_merge_duplicate_lines() {
        let existing = "# mine\n[Default Applications]\n\
                        application/vnd.ms-word.document.macroEnabled.12=old.desktop;\n\
                        # keep this\nAPPLICATION/VND.MS-WORD.DOCUMENT.MACROENABLED.12=other.desktop;\n\
                        image/png=viewer.desktop;\n[Added Associations]\n\
                        Application/vnd.ms-word.document.macroEnabled.12=old.desktop;Editor.desktop;editor.desktop;\n\
                        # programs\napplication/vnd.ms-word.document.macroenabled.12=extra.desktop;editor.desktop;\n";
        let written = with_default(
            existing,
            "APPLICATION/VND.MS-WORD.DOCUMENT.MACROENABLED.12",
            "editor.desktop",
        );
        assert_eq!(written, "# mine\n[Default Applications]\n\
                            # keep this\nAPPLICATION/VND.MS-WORD.DOCUMENT.MACROENABLED.12=editor.desktop;\n\
                            image/png=viewer.desktop;\n[Added Associations]\n\
                            Application/vnd.ms-word.document.macroEnabled.12=editor.desktop;old.desktop;Editor.desktop;extra.desktop;\n\
                            # programs\n");
        assert_eq!(
            with_default(
                &written,
                "application/vnd.ms-word.document.macroenabled.12",
                "editor.desktop"
            ),
            written
        );
    }

    #[test]
    fn lowercase_duplicates_above_the_exact_mime_key_do_not_replace_its_spelling() {
        let mime_type = "application/vnd.ms-word.document.macroEnabled.12";
        let existing = "[Default Applications]\n\
                        application/vnd.ms-word.document.macroenabled.12=old.desktop;\n\
                        # default\napplication/vnd.ms-word.document.macroEnabled.12=gnome.desktop;\n\
                        application/vnd.ms-word.document.macroEnabled.12=later.desktop;\n\
                        image/png=viewer.desktop;\n[Added Associations]\n\
                        application/vnd.ms-word.document.macroenabled.12=old.desktop;Editor.desktop;\n\
                        # added\napplication/vnd.ms-word.document.macroEnabled.12=gnome.desktop;editor.desktop;\n\
                        application/vnd.ms-word.document.macroEnabled.12=extra.desktop;\n";
        let written = with_default(existing, mime_type, "editor.desktop");
        assert_eq!(written, "[Default Applications]\n\
                            # default\napplication/vnd.ms-word.document.macroEnabled.12=editor.desktop;\n\
                            image/png=viewer.desktop;\n[Added Associations]\n\
                            # added\napplication/vnd.ms-word.document.macroEnabled.12=editor.desktop;old.desktop;Editor.desktop;gnome.desktop;extra.desktop;\n");
        assert_eq!(with_default(&written, mime_type, "editor.desktop"), written);
    }

    #[test]
    fn without_an_exact_mime_key_the_first_spelling_is_kept() {
        let existing =
            "[Default Applications]\nText/Plain=old.desktop;\ntext/plain=other.desktop;\n\
                        [Added Associations]\nText/Plain=old.desktop;\ntext/plain=other.desktop;\n";
        assert_eq!(
            with_default(existing, "TEXT/PLAIN", "editor.desktop"),
            "[Default Applications]\nText/Plain=editor.desktop;\n\
             [Added Associations]\nText/Plain=editor.desktop;old.desktop;other.desktop;\n"
        );
    }

    #[test]
    fn a_single_mixed_case_mime_key_keeps_its_spelling() {
        let existing = "[Default Applications]\napplication/vnd.ms-word.document.macroEnabled.12=old.desktop;\n\
                        [Added Associations]\napplication/vnd.ms-word.document.macroEnabled.12=old.desktop;\n";
        assert_eq!(
            with_default(existing, "application/vnd.ms-word.document.macroenabled.12", "editor.desktop"),
            "[Default Applications]\napplication/vnd.ms-word.document.macroEnabled.12=editor.desktop;\n\
             [Added Associations]\napplication/vnd.ms-word.document.macroEnabled.12=editor.desktop;old.desktop;\n"
        );
    }

    #[test]
    fn a_new_mime_key_uses_the_callers_spelling() {
        let mime_type = "application/vnd.ms-word.document.macroEnabled.12";
        let types = checked_types(&[mime_type.to_owned(), mime_type.to_ascii_uppercase()]).unwrap();
        assert_eq!(types, [mime_type]);
        let written = with_default("", &types[0], "Editor.desktop");
        assert_eq!(
            written
                .matches(&format!("{mime_type}=Editor.desktop;"))
                .count(),
            2
        );
        assert!(!written.contains("macroenabled"));
    }

    #[test]
    fn shadow_clearing_removes_all_matching_spellings_and_keeps_other_lines() {
        let existing = "# mine\n[Default Applications]\n\
                        application/vnd.ms-word.document.macroenabled.12=old.desktop;\n\
                        # keep\napplication/vnd.ms-word.document.macroEnabled.12=other.desktop;\n\
                        image/png=viewer.desktop;\n[Added Associations]\n\
                        Application/vnd.ms-word.document.macroEnabled.12=old.desktop;\n";
        for mime_type in [
            "application/vnd.ms-word.document.macroenabled.12",
            "application/vnd.ms-word.document.macroEnabled.12",
            "APPLICATION/VND.MS-WORD.DOCUMENT.MACROENABLED.12",
        ] {
            assert_eq!(without_default(existing, mime_type).as_deref(),
                       Some("# mine\n[Default Applications]\n# keep\nimage/png=viewer.desktop;\n[Added Associations]\n\
                             Application/vnd.ms-word.document.macroEnabled.12=old.desktop;\n"));
        }
    }

    #[test]
    fn shadow_clearing_reaches_every_repeated_default_group() {
        for first in ["text/plain=first.desktop;\n", ""] {
            let existing = format!(
                "# mine\n[Default Applications]\n{first}image/png=viewer.desktop;\n\
                 [Default Applications]\n# keep\nText/Plain=later.desktop;\n\
                 [Added Associations]\ntext/plain=added.desktop;\n\
                 [Removed Associations]\ntext/plain=removed.desktop;\n"
            );
            assert_eq!(
                without_default(&existing, "text/plain").as_deref(),
                Some(
                    "# mine\n[Default Applications]\nimage/png=viewer.desktop;\n\
                      [Default Applications]\n# keep\n\
                      [Added Associations]\ntext/plain=added.desktop;\n\
                      [Removed Associations]\ntext/plain=removed.desktop;\n"
                )
            );
        }
    }

    #[test]
    fn a_shadowing_default_is_cleared_and_a_silent_file_is_left_alone() {
        let shadowing =
            "[Default Applications]\ntext/plain=other.desktop;\nimage/png=viewer.desktop;\n";
        assert_eq!(
            without_default(shadowing, "text/plain").as_deref(),
            Some("[Default Applications]\nimage/png=viewer.desktop;\n")
        );
        assert_eq!(without_default(shadowing, "audio/mpeg"), None);
        assert_eq!(
            without_default(
                "[Added Associations]\ntext/plain=x.desktop;\n",
                "text/plain"
            ),
            None
        );
    }

    /// Only the files that stand in front of the written one shadow it. A
    /// lower-priority file of this person's states something that no longer
    /// answers; rewriting it would be editing a setting nobody asked about.
    #[test]
    fn only_a_file_that_would_shadow_the_choice_is_cleared_of_it() {
        let chain = user_chain();
        assert!(!chain.is_empty(), "the test runner supplies a private home");
        let written = chain
            .iter()
            .find(|source| source.scope == Scope::User)
            .map(|source| source.path.clone())
            .expect("the shared user file is always in the chain");
        let shadowing = shadowing_paths(&written);
        assert!(
            shadowing.iter().all(|path| path != &written),
            "the file being written is not one of its own shadows"
        );
        let after: Vec<_> = chain
            .iter()
            .skip_while(|source| source.path != written)
            .skip(1)
            .map(|source| source.path.clone())
            .collect();
        for path in after {
            assert!(
                !shadowing.contains(&path),
                "{} is consulted after the written file and must be left alone",
                path.display()
            );
        }
    }

    /// Guards against clobbering concurrent edits while a settings window stays open for minutes.
    /// The file is re-read at write time so lines added by another program in between are
    /// preserved.
    #[test]
    fn an_edit_made_while_a_window_was_open_survives_the_write() {
        let directory = crate::test_support::Directory::new("associations-concurrent");
        let path = directory.path.join("mimeapps.list");
        seeddesk_atomic_file::write(&path, "[Default Applications]\ntext/plain=first.desktop;\n")
            .unwrap();
        let stale = fs::read_to_string(&path).unwrap();

        seeddesk_atomic_file::write(
            &path,
            "[Default Applications]\ntext/plain=first.desktop;\naudio/mpeg=player.desktop;\n",
        )
        .unwrap();

        let fresh = fs::read_to_string(&path).unwrap();
        let written = with_default(&fresh, "text/plain", "chosen.desktop");
        assert!(written.contains("audio/mpeg=player.desktop;"));
        assert!(written.contains("text/plain=chosen.desktop;"));
        assert!(
            !with_default(&stale, "text/plain", "chosen.desktop").contains("audio/mpeg"),
            "the stale copy is exactly what must never be written back"
        );
    }

    #[test]
    fn a_type_that_no_table_can_state_is_refused_before_anything_is_written() {
        assert!(checked_types(&["text/plain".to_owned()]).is_ok());
        assert!(checked_types(&[]).is_err());
        assert!(checked_types(&["nonsense".to_owned()]).is_err());
        assert_eq!(
            checked_types(&["TEXT/Plain".to_owned(), "text/plain".to_owned()]).unwrap(),
            ["TEXT/Plain"]
        );
    }

    #[test]
    fn saving_a_default_preserves_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let Some(environment) = crate::test_support::isolated_test("association-permissions")
        else {
            return;
        };
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
        let path = environment.home.join(".config/mimeapps.list");
        seeddesk_atomic_file::write(&path, "# private preferences\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        set_default(&["text/plain".into()], "editor.desktop").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("# private preferences"));
    }

    #[test]
    fn repository_app_default_writes_short_and_full_pair_and_reads_full_back() {
        let directory = crate::test_support::Directory::new("associations-repo-pair");
        let root = &directory.path;
        let specific = root.join("seeddesk-mimeapps.list");
        let shared = root.join("mimeapps.list");
        let sources = [
            source(&specific, Scope::UserDesktop),
            source(&shared, Scope::User),
        ];

        // A removed short entry in a shadowing user file is cleared when choosing
        // the full repository-qualified name.
        seeddesk_atomic_file::write(
            &specific,
            "[Removed Associations]\nimage/png=seeddesk-paint.desktop;other.desktop;\n",
        )
        .unwrap();

        set_default_in(
            &sources,
            &shared,
            &["image/png".to_owned()],
            "seeddesk-paint.photos.desktop",
        )
        .unwrap();

        let disk = fs::read_to_string(&shared).unwrap();
        assert!(
            disk.contains(
                "[Default Applications]\nimage/png=seeddesk-paint.desktop;seeddesk-paint.photos.desktop;\n"
            ),
            "first name is short for older builds, second is full: {disk}"
        );
        assert!(
            disk.contains("[Added Associations]\nimage/png=seeddesk-paint.desktop;\n"),
            "Added group keeps the short name: {disk}"
        );

        let shadow_disk = fs::read_to_string(&specific).unwrap();
        assert!(
            !shadow_disk.contains("seeddesk-paint.desktop"),
            "short name cleared from Removed Associations in shadowing file: {shadow_disk}"
        );
        assert!(shadow_disk.contains("other.desktop"));

        // Reading back collapses the pair to the full name everywhere.
        let resolved = resolve_in(&sources, "image/png");
        assert_eq!(
            resolved.effective.as_deref(),
            Some("seeddesk-paint.photos.desktop")
        );
        assert_eq!(
            resolved.user_choice.as_deref(),
            Some("seeddesk-paint.photos.desktop")
        );
        assert_eq!(resolved.candidates, ["seeddesk-paint.photos.desktop"]);
        assert_eq!(resolved.added, ["seeddesk-paint.desktop"]);

        // Choosing another program replaces the whole pair.
        set_default_in(
            &sources,
            &shared,
            &["image/png".to_owned()],
            "org.gnome.Loupe.desktop",
        )
        .unwrap();
        let replaced = fs::read_to_string(&shared).unwrap();
        assert!(replaced.contains("image/png=org.gnome.Loupe.desktop;\n"));
        assert!(!replaced.contains("seeddesk-paint.photos.desktop"));

        // Short name alone, mismatched-id pair, and ordinary installed list read unchanged.
        let parsed = File::parse(
            "[Default Applications]\n\
             image/jpeg=seeddesk-paint.desktop;\n\
             image/webp=seeddesk-paint.desktop;seeddesk-other.photos.desktop;\n\
             text/plain=editor.desktop;viewer.desktop;\n",
        );
        assert_eq!(
            parsed.default.get("image/jpeg").unwrap(),
            &["seeddesk-paint.desktop"]
        );
        assert_eq!(
            parsed.default.get("image/webp").unwrap(),
            &["seeddesk-paint.desktop", "seeddesk-other.photos.desktop"]
        );
        assert_eq!(
            parsed.default.get("text/plain").unwrap(),
            &["editor.desktop", "viewer.desktop"]
        );

        // same_program matches exact, or short recorded vs full offered, never another repo or repo->builtin.
        assert!(same_program(
            "seeddesk-paint.photos.desktop",
            "seeddesk-paint.photos.desktop"
        ));
        assert!(same_program(
            "seeddesk-paint.desktop",
            "seeddesk-paint.photos.desktop"
        ));
        assert!(!same_program(
            "seeddesk-paint.photos.desktop",
            "seeddesk-paint.studio.desktop"
        ));
        assert!(!same_program(
            "seeddesk-paint.photos.desktop",
            "seeddesk-paint.desktop"
        ));
        assert!(same_program(
            "seeddesk-paint.desktop",
            "seeddesk-paint.desktop"
        ));
    }
}

//! Bulk-rename dialog flow: reuses the single-rename dialog with a second field, delegates
//! semantics to crate::bulk_rename, and re-plans on every edit so the preview matches execution.
use super::*;
use crate::bulk_rename::{self, Plan, Problem};

/// How many renames the preview spells out; the rest are counted.
const PREVIEW_LINES: usize = 200;

impl App {
    /// Open the dialog for renaming every chosen entry, gathering the whole
    /// choice first when the list holds more than its window shows.
    pub(super) fn begin_rename_many(&mut self) {
        if self.gather_listing_paths(
            crate::listing_worker::SelectionPurpose::Rename,
            crate::listing_model::PathFilter::Everything,
        ) {
            return;
        }
        self.prepare_bulk_rename(self.selected_paths());
    }

    /// The dialog for renaming `paths`, which are in the order the list shows
    /// them, so numbers count down the list as it is seen.
    pub(super) fn prepare_bulk_rename(&mut self, paths: Vec<PathBuf>) {
        if paths.len() < 2 || self.working() || self.dialog.is_some() {
            return;
        }
        let count = paths.len();
        let mut dialog = Dialog::new(
            DialogKind::RenameMany { paths },
            ui::counted("rename_many.title", count, &[]),
            ui::key("rename_many.unchanged"),
        )
        .with_field(Field::new(""))
        .confirming(ui::key("Rename"));
        dialog.unlock_other = Some(Field::new(""));
        self.dialog = Some(dialog);
        self.sync_bulk_rename();
    }

    fn bulk_rename_plan(&self) -> Option<Plan> {
        let dialog = self.dialog.as_ref()?;
        let DialogKind::RenameMany { paths } = &dialog.kind else {
            return None;
        };
        let entries: Vec<(PathBuf, String)> = paths
            .iter()
            .map(|path| (path.clone(), files::display_name(path)))
            .collect();
        let find = dialog.passphrase_field().map_or("", Field::text);
        let replace = dialog.auto_lock_field().map_or("", Field::text);
        Some(if self.searching() {
            bulk_rename::plan(&entries, std::iter::empty::<&str>(), find, replace)
        } else {
            bulk_rename::plan(&entries, self.resident_names(), find, replace)
        })
    }

    /// The names of every entry of the open directory this window holds.
    /// A list larger than its window holds only part of them; the worker
    /// checks the rest on disk before it renames anything.
    fn resident_names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.name.as_str()).chain(
            self.listing
                .shown
                .iter()
                .flat_map(|window| window.rows.iter())
                .map(|row| row.value.name.as_str()),
        )
    }

    pub(super) fn sync_bulk_rename(&mut self) {
        let Some(plan) = self.bulk_rename_plan() else {
            return;
        };
        let dialog = self.dialog.as_mut().expect("an open bulk rename");
        if dialog.busy() {
            return;
        }
        let complaint: Option<ui::Presented> = match &plan.problem {
            None | Some(Problem::Unchanged) => None,
            Some(Problem::Unusable { name }) => {
                files::name_complaint(name).map(ui::Presented::from)
            }
            Some(Problem::Twice { name }) => Some(ui::format_presented(
                "rename_many.twice",
                &[("name", name)],
                "File operation failed",
                name.clone(),
            )),
            Some(Problem::Taken { name }) => Some(ui::format_presented(
                "Something here is already called {name}.",
                &[("name", name)],
                "File operation failed",
                name.clone(),
            )),
        };
        let message: ui::Presented = if plan.renames.is_empty() {
            ui::key("rename_many.unchanged").into()
        } else {
            let mut lines: Vec<String> = plan
                .renames
                .iter()
                .take(PREVIEW_LINES)
                .map(|rename| format!("{} \u{2192} {}", rename.from, rename.to))
                .collect();
            if plan.renames.len() > PREVIEW_LINES {
                lines.push(ui::plural(
                    "rename_many.more",
                    plan.renames.len() - PREVIEW_LINES,
                    &[(
                        "count",
                        &crate::regional::integer(plan.renames.len() - PREVIEW_LINES),
                    )],
                ));
            }
            ui::Presented::with_detail(
                ui::counted(
                    "rename_many.preview",
                    plan.renames.len(),
                    &[("asked", &crate::regional::integer(plan.asked))],
                ),
                lines.join("\n"),
            )
        };
        dialog.set_label(1, message);
        dialog.set_complaint(complaint);
    }

    /// Start renaming what the open bulk rename plans, or say why not.
    /// Answers whether the dialog was a bulk rename.
    pub(super) fn confirm_bulk_rename(&mut self) -> bool {
        let Some(plan) = self.bulk_rename_plan() else {
            return false;
        };
        if self.dialog.as_ref().is_some_and(Dialog::busy) {
            return true;
        }
        if !plan.ready() {
            // A plan that would replace something already says so; one that
            // changes nothing says what to type.
            let dialog = self.dialog.as_mut().expect("an open bulk rename");
            if dialog.complaint.is_none() {
                dialog.set_complaint(Some(ui::key("rename_many.unchanged").into()));
            }
            return true;
        }
        if let Some(reason) = self.foreground_dialog_refusal() {
            self.dialog.as_mut().unwrap().set_complaint(Some(reason));
            return true;
        }
        self.window_paste = None;
        self.set_busy_owned(ui::key("Renaming…"));
        self.ask(Request::RenameMany {
            renames: plan
                .renames
                .into_iter()
                .map(|rename| (rename.path, rename.to))
                .collect(),
        });
        let admitted = self.pending_file_identity();
        if let Some(dialog) = &mut self.dialog {
            dialog.name_attempt = admitted;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{plain, raw_app, Directory};

    #[track_caller]
    fn app_with(names: &[&str]) -> (Directory, App) {
        let home = Directory::new("bulk-rename");
        for name in names {
            home.write(name, name);
        }
        let mut app = raw_app(&home.path, &home.path);
        app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
        (home, app)
    }

    fn typed(app: &mut App, text: &str) {
        for character in text.chars() {
            app.press_char(plain(), &character.to_string());
        }
    }

    #[test]
    fn the_dialog_previews_every_new_name_and_asks_for_one_batch() {
        let (home, mut app) = app_with(&[]);
        let paths: Vec<PathBuf> = ["IMG_1.jpg", "IMG_2.jpg", "other.txt"]
            .iter()
            .map(|name| home.path.join(name))
            .collect();
        app.prepare_bulk_rename(paths.clone());
        assert!(matches!(
            app.dialog.as_ref().unwrap().kind,
            DialogKind::RenameMany { .. }
        ));
        typed(&mut app, "IMG_");
        app.press_key(Key::Tab);
        typed(&mut app, "Paris_");
        let dialog = app.dialog.as_ref().unwrap();
        assert!(
            dialog.message.contains("IMG_1.jpg \u{2192} Paris_1.jpg"),
            "{}",
            dialog.message
        );
        assert!(dialog.message.contains("IMG_2.jpg \u{2192} Paris_2.jpg"));
        assert!(!dialog.message.contains("other.txt"));
        assert_eq!(dialog.complaint, None);
        app.take_requests();
        app.press_key(Key::Enter);
        let mut requests = app.take_requests();
        assert_eq!(requests.len(), 1);
        let Request::FileOperation(operation) = requests.pop().unwrap() else {
            panic!("a bulk rename is one file operation");
        };
        assert_eq!(
            operation.into_parts().1,
            Request::RenameMany {
                renames: vec![
                    (paths[0].clone(), "Paris_1.jpg".into()),
                    (paths[1].clone(), "Paris_2.jpg".into()),
                ]
            }
        );
    }

    #[test]
    fn a_pattern_that_gives_two_entries_one_name_cannot_be_confirmed() {
        let (home, mut app) = app_with(&[]);
        app.prepare_bulk_rename(vec![home.path.join("a.txt"), home.path.join("b.txt")]);
        app.press_key(Key::Tab);
        typed(&mut app, "same");
        let dialog = app.dialog.as_ref().unwrap();
        assert!(
            dialog
                .complaint
                .as_deref()
                .is_some_and(|c| c.contains("same.txt")),
            "{:?}",
            dialog.complaint
        );
        app.take_requests();
        app.press_key(Key::Enter);
        assert!(app.take_requests().is_empty());
        assert!(app.dialog.is_some());
        // A number in the pattern tells them apart again.
        typed(&mut app, " #");
        assert_eq!(app.dialog.as_ref().unwrap().complaint, None);
        assert!(app
            .dialog
            .as_ref()
            .unwrap()
            .message
            .contains("b.txt \u{2192} same 2.txt"));
    }

    /// A real window edits its fields through the shell, which tells the app
    /// only that the text changed; the app never sees the keys.
    #[test]
    fn typing_and_pasting_in_a_real_window_keep_the_preview_and_collisions_current() {
        use crate::shell::{test::TestWindow, Window};
        let (home, mut app) = app_with(&[]);
        app.prepare_bulk_rename(vec![
            home.path.join("IMG_1.jpg"),
            home.path.join("IMG_2.jpg"),
        ]);
        let mut window = TestWindow::open(
            seeddesk_app_ui::stall::SeedDeskComponent::from_id("bulk-rename-fixture").unwrap(),
            Window::new("Rename", 900, 600),
            |_, _| crate::test_helpers::TestShellBrowser(app),
        );
        let shown = |window: &TestWindow<crate::test_helpers::TestShellBrowser>| {
            let dialog = window.app().0.dialog.as_ref().unwrap();
            (
                dialog.message.to_string(),
                dialog.complaint.as_deref().map(str::to_owned),
            )
        };
        window.type_text("IMG");
        let (message, complaint) = shown(&window);
        assert!(message.contains("IMG_1.jpg \u{2192} _1.jpg"), "{message}");
        assert_eq!(complaint, None);

        window.put_text_on_clipboard("_1");
        window.chord(
            crate::shell::Modifiers {
                ctrl: true,
                ..Default::default()
            },
            crate::shell::Keysym::v,
        );
        window.settle_transfers();
        let (message, _) = shown(&window);
        assert!(message.contains("IMG_1.jpg \u{2192} .jpg"), "{message}");
        assert!(!message.contains("IMG_2.jpg"), "{message}");

        window.press_key(Key::Tab);
        window.type_text("IMG_2");
        let (_, complaint) = shown(&window);
        assert!(
            complaint
                .as_deref()
                .is_some_and(|c| c.contains("IMG_2.jpg")),
            "the collision shows before any other key: {complaint:?}"
        );
        window.type_text("b");
        let (message, complaint) = shown(&window);
        assert!(
            message.contains("IMG_1.jpg \u{2192} IMG_2b.jpg"),
            "{message}"
        );
        assert_eq!(complaint, None);
    }

    #[test]
    fn the_worker_renames_the_batch_as_one_undo_step_and_refuses_a_taken_name() {
        let (home, _app) = app_with(&["a.txt", "b.txt", "taken.txt"]);
        let mut history = crate::recovery::History::default();
        let renames = vec![
            (home.path.join("a.txt"), "1.txt".to_owned()),
            (home.path.join("b.txt"), "2.txt".to_owned()),
        ];
        let outcome = crate::worker::perform_with_history(
            Request::RenameMany {
                renames: renames.clone(),
            },
            &mut history,
            &mut |_| {},
        );
        assert!(!outcome.failed, "{}", outcome.message);
        assert!(home.path.join("1.txt").exists() && home.path.join("2.txt").exists());
        assert!(!home.path.join("a.txt").exists());
        history.undo(|_, _| {}).unwrap();
        assert!(home.path.join("a.txt").exists() && home.path.join("b.txt").exists());
        assert!(!home.path.join("1.txt").exists());

        let outcome = crate::worker::perform_with_history(
            Request::RenameMany {
                renames: vec![
                    (home.path.join("a.txt"), "fresh.txt".to_owned()),
                    (home.path.join("b.txt"), "taken.txt".to_owned()),
                ],
            },
            &mut history,
            &mut |_| {},
        );
        assert!(outcome.failed);
        // Nothing was renamed, not even the entry whose name was free.
        assert!(home.path.join("a.txt").exists());
        assert!(!home.path.join("fresh.txt").exists());
        assert_eq!(
            std::fs::read(home.path.join("taken.txt")).unwrap(),
            b"taken.txt"
        );
    }
}

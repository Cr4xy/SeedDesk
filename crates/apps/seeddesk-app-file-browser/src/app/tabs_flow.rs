//! Active tab state lives in App's own fields while inactive tabs store only folder, history,
//! selection, and search, restored via App::enter on switch. Also active in file chooser windows;
//! the tab strip stays hidden until at least two tabs are open.
use super::*;
use crate::tabs::Step;

/// What a tab that is not being shown keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tab {
    directory: PathBuf,
    back: Vec<file_search::HistoryStop>,
    forward: Vec<file_search::HistoryStop>,
    chosen: Option<PathBuf>,
    search: Option<file_search::SavedSearch>,
    search_contents: bool,
}

/// The slot at `shown` is empty; the active tab's state lives on `App`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tabs {
    slots: Vec<Tab>,
    shown: usize,
    /// How far the strip has been scrolled, as it was last laid out.
    pub(crate) scroll: i32,
    pub(crate) wheel: crate::scroll_view::WheelAccumulator,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            slots: vec![Tab::default()],
            shown: 0,
            scroll: 0,
            wheel: crate::scroll_view::WheelAccumulator::new(),
        }
    }
}

/// The most tabs one window holds; past this a new one is refused rather
/// than squeezed onto a strip nobody can read.
pub const MOST_TABS: usize = 64;

impl App {
    pub fn tab_count(&self) -> usize {
        self.tabs.slots.len()
    }

    pub fn shown_tab(&self) -> usize {
        self.tabs.shown
    }

    pub fn tab_directories(&self) -> Vec<&Path> {
        self.tabs
            .slots
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                if index == self.tabs.shown {
                    self.directory.as_path()
                } else {
                    tab.directory.as_path()
                }
            })
            .collect()
    }

    /// Returns persistable tabs (local folders and Trash) and the active index for session restore.
    /// Omits network/phone/device paths whose connections may not exist on restart; if the active
    /// tab is omitted, selects the next tab (or None if none remain).
    pub fn lasting_tabs(&self) -> Option<(Vec<PathBuf>, usize)> {
        let kept = self
            .tab_directories()
            .into_iter()
            .enumerate()
            .filter(|(_, directory)| {
                *directory == Path::new(crate::trash::VIEW)
                    || !(managed_session_path(directory) || self.natively_listed(directory))
            })
            .collect::<Vec<_>>();
        let last = kept.len().checked_sub(1)?;
        let front = kept
            .iter()
            .filter(|(index, _)| *index < self.tabs.shown)
            .count()
            .min(last);
        Some((
            kept.into_iter()
                .map(|(_, directory)| directory.to_path_buf())
                .collect(),
            front,
        ))
    }

    /// Restores local/Trash tabs up to MOST_TABS without adding a Back step, skipping missing or
    /// non-local paths and advancing front on skip. Checks folder existence synchronously at
    /// startup (matching start-folder handling) rather than via a worker.
    pub fn restore_tabs(&mut self, folders: &[PathBuf], front: usize) -> bool {
        if !self.tabs_available() {
            return false;
        }
        let room = MOST_TABS + 1 - self.tab_count();
        let kept = folders
            .iter()
            .enumerate()
            .filter(|(_, folder)| {
                folder.as_path() == Path::new(crate::trash::VIEW)
                    || (!managed_session_path(folder) && folder.is_dir())
            })
            .take(room)
            .collect::<Vec<_>>();
        let Some(last) = kept.len().checked_sub(1) else {
            return false;
        };
        let front = kept
            .iter()
            .filter(|(index, _)| *index < front)
            .count()
            .min(last);
        let mut kept = kept.into_iter().map(|(_, folder)| folder.clone());
        let first = kept.next().expect("at least one folder is kept");
        if first != self.directory {
            self.context_menu = None;
            self.select_folder(&first);
            self.enter(&first);
        }
        let start = self.tabs.shown;
        for (offset, directory) in kept.enumerate() {
            self.tabs.slots.insert(
                start + 1 + offset,
                Tab {
                    directory,
                    ..Tab::default()
                },
            );
        }
        self.show_tab(start + front);
        true
    }

    pub fn tab_titles(&self) -> Vec<String> {
        self.tab_directories()
            .into_iter()
            .map(|directory| {
                if directory == Path::new(crate::trash::VIEW) {
                    ui::text("Trash").to_owned()
                } else {
                    files::display_name(directory)
                }
            })
            .collect()
    }

    /// Whether tabs can be opened, shown or closed now: not while a question
    /// stands in front of the window.
    pub(crate) fn tabs_available(&self) -> bool {
        self.dialog.is_none() && !self.network.panel_open()
    }

    pub fn new_tab(&mut self) {
        let directory = self.directory.clone();
        self.open_tab(directory, true);
    }

    /// Open a tab on `directory` just after the shown one, showing it when
    /// `show` says so and leaving it waiting behind the shown one otherwise.
    pub fn open_tab(&mut self, directory: PathBuf, show: bool) {
        if !self.tabs_available() {
            return;
        }
        if self.tab_count() >= MOST_TABS {
            self.say_quiet(ui::owned("tabs.most", &[("count", &MOST_TABS.to_string())]));
            return;
        }
        self.note_file_manager_input();
        let at = self.tabs.shown + 1;
        self.tabs.slots.insert(
            at,
            Tab {
                directory,
                ..Tab::default()
            },
        );
        if show {
            self.show_tab(at);
        }
    }

    /// Open the chosen folder in a tab of its own, behind the shown one.
    pub(super) fn open_selection_in_new_tab(&mut self) {
        if let Some(entry) = self
            .single_selection()
            .filter(|entry| entry.is_directory())
            .cloned()
        {
            self.open_tab(entry.path, false);
        }
    }

    pub const TAB_ACTION: WidgetSource = widget_source!(Action);

    pub fn show_tab(&mut self, index: usize) {
        if index == self.tabs.shown || index >= self.tab_count() || !self.tabs_available() {
            return;
        }
        self.note_file_manager_input();
        self.context_menu = None;
        // The strip stays where it stands rather than jumping back to
        // where it was last turned; it only moves if the tab shown next is
        // not wholly on it.
        if let Some(strip) = crate::layout::compute(self).tabs {
            self.tabs.scroll = strip.offset;
        }
        let saved_search = self.saved_search();
        let saved_contents = self.search_contents;
        if self.searching() {
            let root = self.file_search.as_ref().unwrap().root.clone();
            self.cancel_file_search();
            self.directory = root;
        }
        let leaving = Tab {
            directory: self.directory.clone(),
            back: std::mem::take(&mut self.back),
            forward: std::mem::take(&mut self.forward),
            chosen: self.single_selection().map(|entry| entry.path.clone()),
            search: saved_search,
            search_contents: saved_contents,
        };
        self.tabs.slots[self.tabs.shown] = leaving;
        let arriving = std::mem::take(&mut self.tabs.slots[index]);
        self.tabs.shown = index;
        self.back = arriving.back;
        self.forward = arriving.forward;
        self.search_contents = arriving.search_contents;
        self.select_folder(&arriving.directory);
        self.enter(&arriving.directory);
        if let Some(search) = arriving.search {
            self.restore_saved_search(search);
        } else if let Some(path) = arriving.chosen {
            self.listing_selection = Some(path);
        }
    }

    /// Close tab `index`. The last tab is never closed: it is the window.
    pub fn close_tab(&mut self, index: usize) {
        if self.tab_count() < 2 || index >= self.tab_count() || !self.tabs_available() {
            return;
        }
        if index == self.tabs.shown {
            let next = if index + 1 < self.tab_count() {
                index + 1
            } else {
                index - 1
            };
            self.show_tab(next);
        }
        self.tabs.slots.remove(index);
        if index < self.tabs.shown {
            self.tabs.shown -= 1;
        }
    }

    /// Push the wheel down where the pointer is: over a folder, open it in a
    /// tab behind the shown one, as a browser opens a link; over a tab, close
    /// it. Answers whether the window looks different for it.
    pub fn middle_press(&mut self) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let target = layout::compute(self).target_at(f64::from(x), f64::from(y));
        let count = self.tab_count();
        match target {
            Some(Target::Tab(index) | Target::TabClose(index)) => self.close_tab(index),
            Some(Target::Row(index)) => {
                let Some(folder) = self
                    .row(index)
                    .filter(|entry| entry.is_directory() && !self.in_trash())
                    .map(|entry| entry.path.clone())
                else {
                    return false;
                };
                self.open_tab(folder, false);
            }
            _ => return false,
        }
        self.tab_count() != count
    }

    pub fn close_shown_tab(&mut self) {
        self.close_tab(self.tabs.shown);
    }

    /// Show the next or the previous tab, going round.
    pub fn step_tab(&mut self, step: Step) {
        let count = self.tab_count();
        if count > 1 {
            self.show_tab(crate::tabs::stepped(self.tabs.shown, count, step));
        }
    }

    pub(crate) fn strip_tabs<'a>(&self, titles: &'a [String]) -> Vec<crate::tabs::Tab<'a>> {
        titles
            .iter()
            .enumerate()
            .map(|(index, title)| crate::tabs::Tab::new(title).chosen(index == self.tabs.shown))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{control, rect_centre, render_pixels, seeded_app, Directory};

    #[track_caller]
    fn window() -> (Directory, App) {
        let (home, mut app) =
            seeded_app("tabs", &["photos", "music"], &[("music/song.ogg", b"la")]);
        app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
        (home, app)
    }

    #[test]
    fn one_tab_draws_no_strip_and_a_second_keeps_each_folder_and_its_history() {
        let (home, mut app) = window();
        assert_eq!(app.tab_count(), 1);
        assert!(app.layout_now().tabs.is_none());
        let without = app.layout_now().list.area;

        app.press_char(control(), "t");
        assert_eq!(app.tab_count(), 2);
        assert_eq!(app.shown_tab(), 1);
        let layout = app.layout_now();
        let strip = layout.tabs.as_ref().expect("a strip for two tabs");
        assert_eq!(strip.slots.len(), 2);
        assert!(
            layout.list.area.y > without.y,
            "the strip stands above the list"
        );

        app.go(&home.join("music"));
        app.finish_fixture_checks();
        app.finish_fixture_listing();
        assert_eq!(app.directory, home.join("music"));
        assert!(app.can_go_back());
        assert_eq!(app.tab_titles()[1], "music");

        app.press_key_mod(Key::PageUp, control());
        assert_eq!(app.shown_tab(), 0);
        assert_eq!(app.directory, home.path);
        assert!(!app.can_go_back());
        app.press_key_mod(Key::Tab, control());
        assert_eq!(app.directory, home.join("music"));
        assert!(app.can_go_back());
    }

    #[test]
    fn closing_the_shown_tab_shows_its_neighbour_and_the_last_tab_stays() {
        let (home, mut app) = window();
        app.open_tab(home.join("photos"), false);
        app.open_tab(home.join("music"), false);
        assert_eq!(app.shown_tab(), 0);
        assert_eq!(
            app.tab_directories(),
            [
                home.path.as_path(),
                &home.join("music"),
                &home.join("photos")
            ]
        );
        app.show_tab(1);
        assert_eq!(app.directory, home.join("music"));
        app.press_char(control(), "w");
        assert_eq!(app.tab_count(), 2);
        assert_eq!(app.directory, home.join("photos"));
        assert_eq!(app.shown_tab(), 1);
        app.close_tab(0);
        assert_eq!(app.tab_count(), 1);
        assert_eq!(app.shown_tab(), 0);
        assert_eq!(app.directory, home.join("photos"));
        app.press_char(control(), "w");
        assert_eq!(app.tab_count(), 1, "the window's last tab is never closed");
    }

    #[test]
    fn a_saved_window_keeps_local_tabs_and_the_trash_but_no_network_location() {
        let (home, mut app) = window();
        let share = PathBuf::from(crate::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY)
            .join("share");
        app.open_tab(home.join("photos"), false);
        app.open_tab(share, false);
        app.open_tab(PathBuf::from(crate::trash::VIEW), false);
        app.show_tab(2);
        assert_eq!(
            app.lasting_tabs(),
            Some((
                vec![
                    home.path.clone(),
                    PathBuf::from(crate::trash::VIEW),
                    home.join("photos"),
                ],
                2,
            )),
            "the tab after the share is in front in its place"
        );
        app.show_tab(0);
        assert_eq!(app.lasting_tabs().map(|(_, front)| front), Some(0));
    }

    #[test]
    fn restoring_tabs_passes_over_what_is_gone_and_shows_the_next_one_in_its_place() {
        let (home, mut app) = window();
        let missing = home.join("gone");
        assert!(!app.restore_tabs(&[missing.clone(), PathBuf::from("relative")], 0));
        assert_eq!(app.tab_count(), 1);
        assert_eq!(app.directory, home.path, "nothing kept, nothing moved");

        assert!(app.restore_tabs(
            &[
                home.join("music"),
                missing,
                home.join("photos"),
                PathBuf::from(crate::trash::VIEW),
            ],
            1,
        ));
        assert_eq!(
            app.tab_directories(),
            [
                home.join("music").as_path(),
                &home.join("photos"),
                Path::new(crate::trash::VIEW),
            ]
        );
        assert_eq!(
            app.shown_tab(),
            1,
            "photos stands where the gone folder stood"
        );
        assert_eq!(app.directory, home.join("photos"));
        app.show_tab(0);
        assert_eq!(app.directory, home.join("music"));
        assert!(!app.can_go_back(), "nobody walked to the first folder");
    }

    #[test]
    fn a_folder_opens_in_a_tab_behind_and_the_strip_answers_the_pointer() {
        let (home, mut app) = window();
        let photos = app.row_index_of("photos");
        app.land_on(photos);
        app.open_selection_in_new_tab();
        assert_eq!(app.tab_count(), 2);
        assert_eq!(app.shown_tab(), 0, "a folder opened in a tab waits behind");
        let strip = app.layout_now().tabs.unwrap();
        let (x, y) = rect_centre(strip.slots[1].visible);
        assert_eq!(app.layout_now().target_at(x, y), Some(Target::Tab(1)));
        app.activate(Target::Tab(1), false);
        assert_eq!(app.directory, home.join("photos"));
        app.activate(Target::NewTab, false);
        assert_eq!(app.tab_count(), 3);
        app.activate(Target::TabClose(2), false);
        assert_eq!(app.tab_count(), 2);
        let _ = render_pixels(&app, false);
    }

    #[test]
    fn the_wheel_over_a_full_strip_turns_the_strip_to_reach_tabs_past_its_edge() {
        let (home, mut app) = window();
        for _ in 0..20 {
            app.open_tab(home.join("photos"), false);
        }
        let strip = app.layout_now().tabs.unwrap();
        assert!(strip.travel > 0, "twenty-one tabs do not fit the strip");
        let edge = strip
            .slots
            .iter()
            .rev()
            .find(|slot| slot.visible.width > 0)
            .unwrap()
            .index;
        app.activate(Target::Tab(edge), false);
        assert_eq!(app.shown_tab(), edge);
        let strip = app.layout_now().tabs.unwrap();
        let beyond = edge + 1;
        assert_eq!(
            strip.slot(beyond).unwrap().visible.width,
            0,
            "the tab after the shown one stands past the strip's edge"
        );

        let list_before = app.scroll;
        app.hover_rect(strip.view);
        app.reset_wheel_routing();
        assert!(app.scroll_wheel(crate::scroll_view::Wheel::notches(1)));
        assert_eq!(app.scroll, list_before, "the list behind stays put");
        let turned = app.layout_now().tabs.unwrap();
        assert!(turned.offset > strip.offset, "the wheel turned the strip");
        let reached = turned.slot(beyond).unwrap().visible;
        assert!(reached.width > 0, "the next tab came onto the strip");
        let (x, y) = rect_centre(reached);
        assert_eq!(app.layout_now().target_at(x, y), Some(Target::Tab(beyond)));
        assert!(
            turned.slot(edge).unwrap().visible == turned.slot(edge).unwrap().area,
            "the shown tab still stands wholly on the strip"
        );

        app.reset_wheel_routing();
        assert!(app.scroll_wheel(crate::scroll_view::Wheel::pixels(-10.0)));
        assert_eq!(app.layout_now().tabs.unwrap().offset, turned.offset - 10);
        let turned = app.layout_now().tabs.unwrap();

        let on_strip = turned
            .slots
            .iter()
            .find(|slot| slot.index != edge && slot.visible == slot.area && slot.visible.width > 0)
            .unwrap()
            .index;
        app.activate(Target::Tab(on_strip), false);
        assert_eq!(app.shown_tab(), on_strip);
        assert_eq!(app.layout_now().tabs.unwrap().offset, turned.offset);
    }
}

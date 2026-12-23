//! Active tab state lives in App's own fields while inactive tabs store only folder, history,
//! selection, scroll position, and search, restored via App::enter on switch. Also active in file chooser windows;
//! the tab strip stays hidden until at least two tabs are open.
use super::*;
use crate::tabs::Step;
use seeddesk_app_ui::clipboard::ContentRetirement;
use seeddesk_app_widgets::reorder::Move;
use std::path::Component;

/// What a tab that is not being shown keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tab {
    directory: PathBuf,
    back: Vec<file_search::HistoryStop>,
    forward: Vec<file_search::HistoryStop>,
    chosen: Option<PathBuf>,
    /// Several chosen entries, by path where the window knew every one of
    /// them, and with the listing that holds the choice otherwise.
    selected: Vec<PathBuf>,
    listing: Option<Box<crate::listing_model::Window>>,
    /// Whether the person chose them rather than the window.
    deliberate: bool,
    scroll: usize,
    search: Option<file_search::SavedSearch>,
    search_contents: bool,
}

/// Where a tab being shown again stood, until its folder or its search has
/// been read and it can stand there again.
pub(super) struct TabRestore {
    scroll: usize,
    selected: Vec<PathBuf>,
    deliberate: bool,
    /// Anything the person does meanwhile keeps the view where they put it.
    revision: u64,
}

/// The slot at `shown` is empty; the active tab's state lives on `App`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tabs {
    slots: Vec<Tab>,
    shown: usize,
    /// How far the strip has been scrolled, as it was last laid out.
    pub(crate) scroll: i32,
    pub(crate) wheel: crate::scroll_view::WheelAccumulator,
    /// Closed tabs and the place each stood at, the last one closed last.
    closed: Vec<(usize, Tab)>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            slots: vec![Tab::default()],
            shown: 0,
            scroll: 0,
            wheel: crate::scroll_view::WheelAccumulator::new(),
            closed: Vec::new(),
        }
    }
}

/// The most tabs one window holds; past this a new one is refused rather
/// than squeezed onto a strip nobody can read.
pub const MOST_TABS: usize = 64;

/// How many closed tabs can be opened again, the oldest forgotten first.
const CLOSED_TABS: usize = 32;

/// What each tab is called: its folder's name, with as many of the folders
/// above it before it as tell it from another tab's folder of the same name.
/// Two tabs on one folder are called alike.
fn titles(directories: &[&Path], trash: &str) -> Vec<String> {
    let names: Vec<_> = directories
        .iter()
        .map(|directory| {
            if *directory == Path::new(crate::trash::VIEW) {
                trash.to_owned()
            } else {
                files::display_name(directory)
            }
        })
        .collect();
    let mut called: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, name) in names.iter().enumerate() {
        called.entry(name).or_default().push(index);
    }
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let directory = directories[index];
            let rivals: Vec<Vec<Component<'_>>> = called[name.as_str()]
                .iter()
                .map(|other| directories[*other])
                .filter(|other| *other != directory)
                .map(|other| other.components().collect())
                .collect();
            if rivals.is_empty() || directory == Path::new(crate::trash::VIEW) {
                return name.clone();
            }
            let steps: Vec<_> = directory.components().collect();
            (2..steps.len())
                .map(|count| &steps[steps.len() - count..])
                .find(|end| !rivals.iter().any(|rival| rival.ends_with(end)))
                .map_or_else(
                    || directory.display().to_string(),
                    |end| end.iter().collect::<PathBuf>().display().to_string(),
                )
        })
        .collect()
}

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
                *directory == Path::new(crate::trash::VIEW) || self.lasting_folder(directory)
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

    /// Whether `directory` is a folder of this machine that can be there the
    /// next time, rather than one a connection or a device stands behind.
    pub(super) fn lasting_folder(&self, directory: &Path) -> bool {
        pinned_flow::lasting(&self.remote.file_request_policy(), directory)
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
        titles(&self.tab_directories(), ui::text("Trash"))
    }

    /// A press on a tab shows it when it is let go of there, and carries it
    /// along the strip when the pointer walks away with it.
    pub(super) fn press_tab(&mut self) {
        if let (Some(strip), Some((x, y))) = (layout::compute(self).tabs, self.pointer) {
            strip.reorder_press(&mut self.tab_reorder, f64::from(x), f64::from(y));
        }
    }

    pub(crate) fn carrying_tab(&self) -> bool {
        self.tab_reorder.dragging()
    }

    /// The pointer moved with a tab held; answers whether the strip looks
    /// different for it.
    pub(super) fn carry_tab(&mut self, layout: &layout::Layout, x: f64, y: f64) -> bool {
        if !self.tab_reorder.held() {
            return false;
        }
        let Some(strip) = &layout.tabs else {
            return self.tab_reorder.cancel();
        };
        let changed = strip.reorder_motion(&mut self.tab_reorder, x, y);
        if self.tab_reorder.dragging() {
            // It is being moved, so letting go of it is no click on it.
            self.press.cancel();
        }
        changed
    }

    /// Put a carried tab down where the line stands. Answers whether one was
    /// being carried, which makes the release this one's alone.
    pub(super) fn release_tab(&mut self) -> bool {
        let carried = self.tab_reorder.dragging();
        let movement = self.tab_reorder.release(self.tab_count());
        if !carried {
            return false;
        }
        self.cancel_press();
        self.clear_press_tracking();
        self.last_click = None;
        if let Some(movement) = movement {
            self.reorder_tab(movement);
        }
        true
    }

    fn reorder_tab(&mut self, movement: Move) {
        if !self.tabs_available() {
            return;
        }
        // The strip stays where it stands, as when another tab is shown.
        if let Some(strip) = layout::compute(self).tabs {
            self.tabs.scroll = strip.offset;
        }
        if movement.apply(&mut self.tabs.slots) {
            self.tabs.shown = movement.index(self.tabs.shown);
        }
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
        self.tab_reorder.cancel();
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
        self.tabs.slots[self.tabs.shown] = self.leave_tab();
        let arriving = std::mem::take(&mut self.tabs.slots[index]);
        self.tabs.shown = index;
        self.back = arriving.back;
        self.forward = arriving.forward;
        self.search_contents = arriving.search_contents;
        self.select_folder(&arriving.directory);
        let held = arriving.listing.is_some();
        self.enter_showing(&arriving.directory, arriving.listing.map(|held| *held));
        if let Some(search) = arriving.search {
            self.restore_saved_search(search);
        } else if let Some(path) = arriving.chosen {
            self.listing_selection = Some(path);
        }
        if held {
            self.chosen_by_the_person = arriving.deliberate;
        }
        if self.row_count() > 0 {
            self.scroll_to_line(arriving.scroll);
        }
        self.tab_restore = Some(TabRestore {
            scroll: arriving.scroll,
            selected: if held { Vec::new() } else { arriving.selected },
            deliberate: arriving.deliberate,
            revision: self.intent_revision,
        });
    }

    /// What the shown tab keeps while another is shown.
    fn leave_tab(&mut self) -> Tab {
        let search = self.saved_search();
        let count = self.selection_count();
        let selected = if count > 1 || (count == 1 && search.is_some()) {
            let known = self.selected_paths();
            if known.len() == count {
                known
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        // A listing knows every chosen entry however many there are; a
        // search's own listing is made anew when the search runs again.
        let listing = (count > 1 && search.is_none())
            .then(|| self.listing.shown.clone().map(Box::new))
            .flatten();
        let tab = Tab {
            directory: self
                .file_search
                .as_ref()
                .map_or_else(|| self.directory.clone(), |search| search.root.clone()),
            back: std::mem::take(&mut self.back),
            forward: std::mem::take(&mut self.forward),
            chosen: self.single_selection().map(|entry| entry.path.clone()),
            selected,
            listing,
            deliberate: self.chosen_by_the_person,
            scroll: self.scroll.offset(),
            search,
            search_contents: self.search_contents,
        };
        if self.searching() {
            self.cancel_file_search();
            self.directory.clone_from(&tab.directory);
        }
        tab
    }

    pub(super) fn scroll_to_line(&mut self, line: usize) {
        let extent = layout::table(self).extent();
        self.scroll.set(line, extent);
    }

    /// Once the shown tab's folder or search has been read whole, choose what
    /// was chosen in it and stand where it stood.
    pub(super) fn restore_tab_view(&mut self) {
        let Some(restore) = &mut self.tab_restore else {
            return;
        };
        if restore.revision != self.intent_revision {
            self.tab_restore = None;
            return;
        }
        let selected = std::mem::take(&mut restore.selected);
        let deliberate = restore.deliberate;
        if !self.listing_settled() {
            if let Some(restore) = &mut self.tab_restore {
                restore.selected = selected;
            }
            return;
        }
        if !selected.is_empty() {
            if self.uses_listing_model() {
                // Its answer comes back here for the scroll position.
                if let Some(cleanup) = ContentRetirement::acquire() {
                    self.reveal_listing_paths(selected, cleanup.into_shared());
                    return;
                }
            } else {
                self.rebuild(SelectionMemory {
                    cursor: selected.first().cloned(),
                    anchor: selected.first().cloned(),
                    paths: selected.into_iter().collect(),
                    had_rows: true,
                });
            }
        }
        if let Some(restore) = self.tab_restore.take() {
            if self.selection_count() > 1 {
                self.chosen_by_the_person = deliberate;
            }
            self.scroll_to_line(restore.scroll);
        }
    }

    pub(super) fn can_reopen_tab(&self) -> bool {
        self.tabs_available() && !self.tabs.closed.is_empty()
    }

    /// Open the tab closed last again, where it stood, and show it.
    pub fn reopen_tab(&mut self) {
        if !self.can_reopen_tab() {
            return;
        }
        if self.tab_count() >= MOST_TABS {
            self.say_quiet(ui::owned("tabs.most", &[("count", &MOST_TABS.to_string())]));
            return;
        }
        let Some((index, tab)) = self.tabs.closed.pop() else {
            return;
        };
        self.tab_reorder.cancel();
        let at = index.min(self.tab_count());
        self.tabs.slots.insert(at, tab);
        if at <= self.tabs.shown {
            self.tabs.shown += 1;
        }
        self.show_tab(at);
    }

    /// Close tab `index`. The last tab is never closed: it is the window.
    pub fn close_tab(&mut self, index: usize) {
        if self.tab_count() < 2 || index >= self.tab_count() || !self.tabs_available() {
            return;
        }
        self.tab_reorder.cancel();
        if index == self.tabs.shown {
            let next = if index + 1 < self.tab_count() {
                index + 1
            } else {
                index - 1
            };
            self.show_tab(next);
        }
        let mut closed = self.tabs.slots.remove(index);
        if index < self.tabs.shown {
            self.tabs.shown -= 1;
        }
        // An open tab may hold its whole folder; what is closed holds no
        // more of one than the folders remembered for walking back do.
        if closed
            .listing
            .as_ref()
            .is_some_and(|held| held.source_count > REMEMBERED_ENTRY_LIMIT as u64)
        {
            closed.listing = None;
        }
        if self.tabs.closed.len() == CLOSED_TABS {
            self.tabs.closed.remove(0);
        }
        self.tabs.closed.push((index, closed));
    }

    /// Push the wheel down where the pointer is: over a folder, wherever the
    /// window names one, open it in a tab behind the shown one, as a browser
    /// opens a link; over a tab, close it. Answers whether the window looks
    /// different for it.
    pub fn middle_press(&mut self) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let layout = layout::compute(self);
        let target = layout.target_at(f64::from(x), f64::from(y));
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
            Some(Target::Crumb(index)) => {
                let Some((_, folder, _)) = layout.toolbar.crumbs.get(index) else {
                    return false;
                };
                self.open_tab(folder.clone(), false);
            }
            Some(target) => {
                let Some((folder, _)) = self.sidebar_folder(target) else {
                    return self.explain_missing_pin(target);
                };
                self.open_tab(folder, false);
            }
            None => return false,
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
    use crate::test_helpers::{
        control, control_shift, rect_centre, render_pixels, seeded_app, Directory,
    };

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

    /// Carry the tab at `from` until the pointer is at `x`, and let go there.
    #[track_caller]
    fn carry(app: &mut App, from: usize, x: i32) {
        let strip = app.layout_now().tabs.expect("a strip");
        let (at, y) = rect_centre(strip.slot(from).unwrap().visible);
        app.pointer_moved(at, y);
        assert!(app.press());
        app.pointer_moved(f64::from(x), y);
        assert!(app.carrying_tab());
    }

    #[test]
    fn a_tab_dragged_along_the_strip_stands_where_the_line_was_and_keeps_its_folder() {
        let (home, mut app) = window();
        app.open_tab(home.join("photos"), false);
        app.open_tab(home.join("music"), false);
        assert_eq!(app.tab_titles()[1..], ["music", "photos"]);
        let strip = app.layout_now().tabs.unwrap();

        // The shown tab goes behind the last one and stays the shown one.
        carry(&mut app, 0, strip.slots[2].area.right() - 2);
        let pixels = render_pixels(&app, true);
        let end = strip.slots[2].area.right();
        assert!(crate::test_helpers::carries_colour(
            &pixels,
            &app,
            Rect::new(end - 3, strip.view.y, 6, strip.view.height),
            crate::tabs::accent(),
        ));
        assert_eq!(app.shown_tab(), 0, "nothing moves before it is let go of");
        app.release(100);
        assert_eq!(
            app.tab_directories(),
            [
                home.join("music").as_path(),
                &home.join("photos"),
                &home.path
            ]
        );
        assert_eq!(app.shown_tab(), 2);
        assert_eq!(app.directory, home.path);

        // One behind it changes places without being shown.
        let first = app.layout_now().tabs.unwrap().slots[0].area;
        carry(&mut app, 1, first.x + 2);
        app.release(200);
        assert_eq!(app.tab_titles()[..2], ["photos", "music"]);
        assert_eq!(app.shown_tab(), 2);

        // Away from the strip, and after Escape, it stays where it was.
        let before = app.tab_titles();
        carry(&mut app, 0, strip.slots[2].area.right() - 2);
        let body = app.layout_now().list.body;
        app.hover_rect(body);
        app.release(300);
        assert_eq!(app.tab_titles(), before);
        carry(&mut app, 0, strip.slots[2].area.right() - 2);
        assert!(app.press_key(Key::Escape));
        app.release(400);
        assert_eq!(app.tab_titles(), before);

        // A press that stays on the tab still shows it.
        let tab = app.layout_now().tabs.unwrap().slots[1].visible;
        app.click_rect(tab, 500);
        assert_eq!(app.directory, home.join("music"));
    }

    #[test]
    fn closing_a_tab_while_one_is_carried_puts_the_carried_one_back() {
        let (home, mut app) = window();
        app.open_tab(home.join("photos"), false);
        app.open_tab(home.join("music"), false);
        let end = app.layout_now().tabs.unwrap().slots[2].area.right();
        carry(&mut app, 0, end - 2);
        app.close_tab(1);
        app.reopen_tab();
        let order = app.tab_titles();
        app.release(100);
        assert_eq!(app.tab_titles(), order);
    }

    #[test]
    fn tabs_whose_folders_share_a_name_say_which_is_which() {
        let called = |paths: &[&str]| {
            titles(
                &paths.iter().map(Path::new).collect::<Vec<_>>(),
                "Papierkorb",
            )
        };
        assert_eq!(
            called(&[
                "/home/me/app-a/src",
                "/home/me/app-b/src",
                "/home/me/Downloads"
            ]),
            ["app-a/src", "app-b/src", "Downloads"]
        );
        assert_eq!(
            called(&["/w/a/crates/ui/src", "/w/b/crates/ui/src", "/w/b/other/src"]),
            ["a/crates/ui/src", "b/crates/ui/src", "other/src"]
        );
        assert_eq!(
            called(&["/src", "/me/src", "/me/src"]),
            ["/src", "me/src", "me/src"],
            "the folder at the root says its whole path, and one folder in two tabs one name"
        );
        assert_eq!(
            called(&[crate::trash::VIEW, "/me/Papierkorb", "/"]),
            ["Papierkorb", "me/Papierkorb", "/"]
        );

        let (home, mut app) = seeded_app("tabs-alike", &["app-a/src", "app-b/src"], &[]);
        app.resized(1000, 640);
        app.open_tab(home.join("app-a/src"), false);
        app.open_tab(home.join("app-b/src"), false);
        assert_eq!(app.tab_titles()[1..], ["app-b/src", "app-a/src"]);
        let _ = render_pixels(&app, true);
        app.close_tab(2);
        assert_eq!(app.tab_titles()[1..], ["src"], "one alone needs no more");
    }

    #[test]
    fn closed_tabs_open_again_newest_first_where_they_stood() {
        let (home, mut app) = window();
        app.open_tab(home.join("photos"), false);
        app.open_tab(home.join("music"), true);
        app.finish_fixture_listing();
        let song = app.row_index_of("song.ogg");
        app.select(song);
        app.go(&home.join("photos"));
        app.finish_fixture_listing();
        app.go_back();
        app.finish_fixture_listing();
        assert!(app.can_go_forward());
        app.press_char(control(), "w");
        app.close_tab(1);
        assert_eq!(app.tab_directories(), [home.path.as_path()]);

        app.press_char(control_shift(), "T");
        app.finish_fixture_listing();
        assert_eq!(app.tab_count(), 2);
        assert_eq!(app.directory, home.join("photos"));
        app.press_char(control_shift(), "T");
        app.finish_fixture_listing();
        assert_eq!(app.shown_tab(), 1, "it stands where it was closed");
        assert_eq!(app.directory, home.join("music"));
        assert!(
            !app.can_go_back() && app.can_go_forward(),
            "its history too"
        );
        assert_eq!(
            app.tab_directories(),
            [
                home.path.as_path(),
                &home.join("music"),
                &home.join("photos")
            ]
        );
        let reopen = commands::id::REOPEN_TAB;
        assert!(!app.command_table().get(reopen).unwrap().enabled);
        app.reopen_tab();
        assert_eq!(app.tab_count(), 3);
    }

    #[test]
    fn only_so_many_closed_tabs_are_kept() {
        let (home, mut app) = window();
        for _ in 0..CLOSED_TABS + 3 {
            app.open_tab(home.join("photos"), false);
            app.close_tab(1);
        }
        assert_eq!(app.tabs.closed.len(), CLOSED_TABS);
    }

    #[test]
    fn a_tab_keeps_its_scroll_position_and_every_chosen_entry() {
        let names: Vec<_> = (0..80).map(|index| format!("item-{index:02}")).collect();
        let files: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), b"x".as_slice()))
            .collect();
        let (home, mut app) = seeded_app("tabs-scroll", &["zz"], &files);
        app.resized(720, 420);
        for index in [3, 9, 12, 40, 41] {
            app.toggle_selection(index);
        }
        let chosen = app.selected_names();
        app.scroll_to_line(20);
        app.open_tab(home.join("zz"), true);
        app.finish_fixture_listing();
        assert_eq!(app.scroll.offset(), 0);
        app.show_tab(0);
        app.finish_fixture_listing();
        assert_eq!(app.scroll.offset(), 20);
        assert_eq!(app.selected_names(), chosen);

        // Closed and opened again, it stands there still.
        app.close_tab(0);
        app.finish_fixture_listing();
        app.reopen_tab();
        app.finish_fixture_listing();
        assert_eq!(app.scroll.offset(), 20);
        assert_eq!(app.selected_names(), chosen);

        // What the person does before the folder is read again wins.
        app.show_tab(1);
        app.finish_fixture_listing();
        app.show_tab(0);
        app.select(0);
        app.finish_fixture_listing();
        assert_eq!(app.selected_names(), [app.row(0).unwrap().name.clone()]);
        assert_eq!(app.scroll.offset(), 0);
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

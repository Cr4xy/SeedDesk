//! Quick-look preview dialog opened by Space via crate::preview; refuses key-named files and takes
//! a film's frame only where no tile has taken one.
//! Stands at once, saying the file is being read, and drops replies for any file it has left.
use super::*;
use crate::picture::Picture;

/// What confirming a look does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Confirm {
    /// Open the file with its program.
    #[default]
    Open,
    /// Answer the file question around this browser with the file, on a
    /// button with the question's own word.
    Choose(String),
    /// Nothing: the question is not about an existing file, so a look can
    /// only be put away.
    Nothing,
}

pub(super) struct Looking {
    entry: Entry,
    stamp: Stamp,
    /// The reading still waited for.
    ticket: Option<preview::LookTicket>,
}

impl Drop for Looking {
    fn drop(&mut self) {
        if let Some(ticket) = &self.ticket {
            ticket.withdraw();
        }
    }
}

/// Looking for the next file that way, from row `at` on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Step {
    forward: bool,
    at: usize,
}

fn beside(index: usize, forward: bool) -> Option<usize> {
    if forward {
        index.checked_add(1)
    } else {
        index.checked_sub(1)
    }
}

impl App {
    pub(crate) fn look_available(&self) -> bool {
        self.dialog.is_none()
            && !self.in_trash()
            && (!self.projected_root() || self.remote_readable_path(&self.directory))
            && self
                .single_selection()
                .is_some_and(|entry| entry.kind == files::Kind::File)
    }

    pub(super) fn begin_look(&mut self) -> bool {
        if !self.look_available() {
            return false;
        }
        let entry = self.single_selection().cloned().expect("one chosen file");
        self.look_at(entry);
        true
    }

    /// Ask for a look at `entry` and show that it is being read. A look still
    /// being read for another file is given up.
    fn look_at(&mut self, entry: Entry) {
        let stamp = Stamp::of(&entry);
        let ticket = preview::LookTicket::default();
        self.preview_jobs.retain(|job| job.look.is_none());
        self.preview_jobs.push(preview::Job {
            stamp: stamp.clone(),
            generation: self.generation.load(Ordering::Relaxed),
            look: Some(ticket.clone()),
            // The frame a film's tile shows serves here too.
            whole: !matches!(self.previews.get(&stamp), Some(Preview::Picture(_))),
        });
        let dialog = self.look_dialog(&entry, None, true, ui::key("look.loading"));
        self.look = Some(Looking {
            entry,
            stamp,
            ticket: Some(ticket),
        });
        self.stand_look(dialog);
    }

    fn look_stands(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::Look { .. }))
    }

    pub(crate) fn look_loading(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::Look { loading: true, .. }))
    }

    /// The folder this look was being read for is left or read anew, so no
    /// answer will come.
    pub(super) fn abandon_loading_look(&mut self) {
        if self.look_loading() {
            self.dialog = None;
            self.look = None;
        }
    }

    pub(super) fn close_look(&mut self) -> bool {
        if !self.look_stands() {
            return false;
        }
        self.dialog = None;
        self.look = None;
        self.look_step = None;
        true
    }

    pub(super) fn looked(&mut self, made: preview::Made) -> bool {
        if !self.look_loading() || made.generation != self.generation.load(Ordering::Relaxed) {
            return false;
        }
        let Some(looking) = self
            .look
            .as_mut()
            .filter(|looking| looking.ticket.is_some() && looking.stamp == made.stamp)
        else {
            return false;
        };
        looking.ticket = None;
        let entry = looking.entry.clone();
        // Video looks reuse the cached thumbnail frame when Preview::Nothing is returned.
        let preview = match made.preview {
            Preview::Nothing => match self.previews.get(&made.stamp) {
                Some(Preview::Picture(picture)) => Preview::Picture(Arc::clone(picture)),
                _ => Preview::Nothing,
            },
            other => other,
        };
        self.show_look(&entry, preview, made.original);
        true
    }

    fn show_look(&mut self, entry: &Entry, preview: Preview, original: Option<(i32, i32)>) {
        let (date, size) = self.entry_date_and_size(entry);
        let args = [("size", size.as_str()), ("date", date.as_str())];
        let (picture, message): (Option<Arc<Picture>>, ui::Presented) = match preview {
            Preview::Picture(picture) => {
                // The picture drawn is a smaller copy; only the file's own
                // size is worth saying.
                let message = match original {
                    Some((width, height)) => {
                        let shape = format!("{width} \u{d7} {height}");
                        ui::owned(
                            "look.picture",
                            &[("size", &size), ("date", &date), ("shape", &shape)],
                        )
                    }
                    None => ui::owned("look.details", &args),
                };
                (Some(picture), message.into())
            }
            Preview::Lines(lines) => (
                None,
                ui::Presented::with_detail(ui::owned("look.details", &args), lines.join("\n")),
            ),
            Preview::Withheld => (None, ui::owned("look.withheld", &args).into()),
            Preview::Nothing => {
                let key = if self.look_confirm == Confirm::Open {
                    "look.nothing"
                } else {
                    "look.nothing.here"
                };
                (None, ui::owned(key, &args).into())
            }
        };
        let dialog = self.look_dialog(entry, picture, false, message);
        self.stand_look(dialog);
    }

    fn look_dialog(
        &self,
        entry: &Entry,
        picture: Option<Arc<Picture>>,
        loading: bool,
        message: impl Into<ui::Presented>,
    ) -> Dialog {
        let kind = DialogKind::Look {
            path: entry.path.clone(),
            picture,
            loading,
        };
        let name = entry.name.clone();
        match &self.look_confirm {
            Confirm::Open => Dialog::new(kind, name, message)
                .confirming(ui::key("Open"))
                .cancelling(ui::key("Close")),
            Confirm::Choose(verb) => Dialog::new(kind, name, message)
                .confirming(verb.clone())
                .cancelling(ui::key("Close")),
            Confirm::Nothing => Dialog::close_only(kind, name, message),
        }
    }

    /// Show `dialog`, in place of the look already standing when there is
    /// one: its answers keep the keys, and one that had to move takes no
    /// press until it has stood still.
    fn stand_look(&mut self, dialog: Dialog) {
        if !self.look_stands() {
            self.dialog = Some(dialog);
            return;
        }
        self.change_dialog_guarded(|standing| {
            let (identity, focus) = (standing.identity, standing.key_focus);
            *standing = dialog;
            standing.identity = identity;
            standing.key_focus = focus;
        });
    }

    pub(super) fn confirm_look(&mut self) -> bool {
        if !self.look_stands() {
            return false;
        }
        let entry = self.look.as_ref().map(|looking| looking.entry.clone());
        self.close_look();
        match (entry, &self.look_confirm) {
            // Exactly the file looked at, whatever the list chose meanwhile.
            (Some(entry), Confirm::Open) => self.open_entry(entry),
            (Some(entry), Confirm::Choose(_)) => self.look_choice = Some(entry.path),
            (_, Confirm::Nothing) | (None, _) => {}
        }
        true
    }

    /// The file a confirmed look answers the file question with.
    pub(crate) fn take_look_choice(&mut self) -> Option<PathBuf> {
        self.look_choice.take()
    }

    pub(super) fn look_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        text: Option<&str>,
    ) -> bool {
        if !self.look_stands() {
            return false;
        }
        if key == Key::Space || (key == Key::Character && text == Some(" ")) {
            return self.close_look();
        }
        if modifiers != TextFieldModifiers::default() {
            return false;
        }
        match key {
            Key::Left | Key::Right => self.step_look(key == Key::Right),
            // What can be scrolled keeps these two keys for scrolling.
            Key::Up | Key::Down
                if !layout::dialog_of(self)
                    .is_some_and(|placed| placed.frame.message_extent.scrolls()) =>
            {
                self.step_look(key == Key::Down);
            }
            _ => return false,
        }
        true
    }

    /// Look at the nearest file before or after this one, passing over
    /// folders. At either end the look stays where it is.
    fn step_look(&mut self, forward: bool) {
        let Some(looking) = &self.look else {
            return;
        };
        let from = self
            .row_index(&looking.entry.path)
            .or_else(|| self.file_navigation_index());
        if let Some(at) = from.and_then(|index| beside(index, forward)) {
            self.find_look(Step { forward, at });
        }
    }

    fn find_look(&mut self, Step { forward, at }: Step) {
        self.look_step = None;
        let mut next = Some(at);
        while let Some(index) = next.filter(|index| *index < self.row_count()) {
            match self.row(index) {
                Some(entry) if entry.kind == files::Kind::File => {
                    let entry = entry.clone();
                    self.select(index);
                    self.look_at(entry);
                    return;
                }
                Some(_) => next = beside(index, forward),
                // Only the rows near the screen are here; bringing this one
                // onto it asks for it.
                None => {
                    self.look_step = Some(Step { forward, at: index });
                    let table = layout::table(self);
                    self.scroll.reveal(table.line_of(index), 1, table.extent());
                    self.service_listing_model();
                    return;
                }
            }
        }
        self.scroll_to_selection();
    }

    /// Rows have arrived, perhaps the ones a step was waiting for.
    pub(super) fn continue_look_step(&mut self) {
        let Some(step) = self.look_step else {
            return;
        };
        if !self.look_stands() {
            self.look_step = None;
        } else if step.at >= self.row_count() || self.row(step.at).is_some() {
            self.find_look(step);
        }
    }

    pub(crate) fn look_picture(&self) -> Option<&Arc<Picture>> {
        match &self.dialog.as_ref()?.kind {
            DialogKind::Look { picture, .. } => picture.as_ref(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{plain, render_pixels, seeded_app, Directory};

    #[track_caller]
    fn window(files: &[(&str, &[u8])]) -> (Directory, App) {
        let (home, mut app) = seeded_app("look", &[], files);
        app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
        (home, app)
    }

    #[track_caller]
    fn choose(app: &mut App, name: &str) {
        let index = app.row_index_of(name);
        app.land_on(index);
    }

    fn picture(width: u32, height: u32) -> Vec<u8> {
        let rgba = vec![200u8; (width * height * 4) as usize];
        crate::png::encode(width, height, &rgba).unwrap()
    }

    fn answers(app: &App) -> (Vec<Rect>, Rect) {
        let frame = layout::dialog_of(app).expect("the look").frame;
        (frame.buttons, frame.panel)
    }

    fn space(app: &mut App) -> bool {
        app.press_char(plain(), " ")
    }

    #[test]
    fn space_shows_a_text_file_larger_and_space_puts_it_away() {
        let (_home, mut app) = window(&[("notes.txt", b"first line\nsecond line\n")]);
        choose(&mut app, "notes.txt");
        assert!(space(&mut app));
        assert!(app.look_loading(), "it says at once that it is being read");
        assert!(app.spinning());
        let _ = render_pixels(&app, true);
        let (buttons, _) = answers(&app);
        app.work_now();
        assert!(!app.look_loading() && !app.spinning());
        assert_eq!(answers(&app).0, buttons, "the answers stay where they are");
        let dialog = app.dialog.as_ref().expect("the look");
        assert!(matches!(
            dialog.kind,
            DialogKind::Look { picture: None, .. }
        ));
        assert_eq!(dialog.title, "notes.txt");
        assert!(dialog.message.contains("second line"), "{}", dialog.message);
        assert!(app.filter.is_empty(), "Space typed nothing into the filter");
        assert!(space(&mut app));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn a_picture_is_decoded_larger_than_its_tile_and_keeps_its_shape() {
        let (width, height) = (600u32, 300u32);
        let rgba = vec![200u8; (width * height * 4) as usize];
        let png = crate::png::encode(width, height, &rgba).unwrap();
        let (_home, mut app) = window(&[("wide.png", &png)]);
        choose(&mut app, "wide.png");
        assert!(space(&mut app));
        app.work_now();
        let picture = app.look_picture().expect("a picture");
        assert_eq!((picture.width(), picture.height()), (600, 300));
        assert!(app.dialog.as_ref().unwrap().message.contains("600"));
        let _ = render_pixels(&app, false);
    }

    #[test]
    fn a_picture_drawn_smaller_still_says_how_large_the_file_is() {
        let (_home, mut app) = window(&[("large.png", &picture(2400, 1200))]);
        choose(&mut app, "large.png");
        assert!(space(&mut app));
        app.work_now();
        let drawn = app.look_picture().expect("a picture");
        assert_eq!((drawn.width(), drawn.height()), (1024, 512));
        let message = &app.dialog.as_ref().unwrap().message;
        assert!(message.contains("2400 \u{d7} 1200"), "{message}");
        assert!(!message.contains("1024"), "{message}");
        let _ = render_pixels(&app, true);
    }

    #[test]
    fn a_frame_borrowed_from_a_films_tile_claims_no_size() {
        let (_home, mut app) = window(&[("film.mp4", b"\0\0\0\x20ftypisom")]);
        choose(&mut app, "film.mp4");
        let entry = app.single_selection().unwrap().clone();
        let frame = Arc::new(Picture::new(2, 2, vec![0; 4]).unwrap());
        app.previews
            .insert(Stamp::of(&entry), Preview::Picture(frame), true);
        assert!(space(&mut app));
        assert!(
            app.preview_jobs.iter().all(|job| !job.whole),
            "no second frame is taken"
        );
        app.work_now();
        assert!(app.look_picture().is_some());
        let message = &app.dialog.as_ref().unwrap().message;
        assert!(!message.contains('\u{d7}'), "{message}");
    }

    #[test]
    fn a_film_without_a_tile_has_its_frame_taken_for_the_look() {
        let (_home, mut app) = window(&[("film.mp4", b"\0\0\0\x20ftypisom")]);
        choose(&mut app, "film.mp4");
        assert!(space(&mut app));
        let looks = app.take_preview_jobs();
        let look = looks.iter().find(|job| job.look.is_some()).expect("a look");
        assert!(look.whole, "the list view takes no frames of its own");
    }

    #[test]
    fn left_and_right_step_over_folders_and_stop_at_either_end() {
        let dir = Directory::new("look-steps");
        for name in ["a-folder", "m-folder"] {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        for name in ["b.txt", "z.txt"] {
            dir.write(name, name);
        }
        dir.write("k.png", picture(40, 30));
        let mut app = crate::test_helpers::fixture_app(&dir.path);
        app.toggle_directories_first();
        assert_eq!(
            app.row_names(),
            ["a-folder", "b.txt", "k.png", "m-folder", "z.txt"]
        );
        choose(&mut app, "b.txt");
        assert!(space(&mut app));
        app.work_now();
        let identity = app.dialog.as_ref().unwrap().identity();
        let title = |app: &App| app.dialog.as_ref().unwrap().title.clone();

        for (key, expected) in [
            (Key::Left, "b.txt"),
            (Key::Right, "k.png"),
            (Key::Right, "z.txt"),
            (Key::Right, "z.txt"),
            (Key::Left, "k.png"),
        ] {
            assert!(app.press_key(key));
            app.work_now();
            assert_eq!(title(&app), expected, "{key:?}");
            assert_eq!(app.selected_names(), [expected], "the list follows");
            assert_eq!(app.dialog.as_ref().unwrap().identity(), identity);
        }
    }

    #[test]
    fn up_and_down_scroll_long_text_and_step_past_anything_shorter() {
        let long = (0..200)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        let (_home, mut app) = window(&[
            ("a.png", &picture(40, 30)),
            ("b.txt", long.as_bytes()),
            ("c.txt", b"short"),
        ]);
        choose(&mut app, "a.png");
        assert!(space(&mut app));
        app.work_now();
        assert!(app.press_key(Key::Down), "a picture has nothing to scroll");
        app.work_now();
        assert_eq!(app.dialog.as_ref().unwrap().title, "b.txt");

        assert!(app.press_key(Key::Down));
        let dialog = app.dialog.as_ref().unwrap();
        assert_eq!(dialog.title, "b.txt", "long text keeps the key");
        assert!(dialog.message_scroll.offset() > 0);
        let _ = render_pixels(&app, true);
        assert!(app.press_key(Key::Up));
        assert_eq!(app.dialog.as_ref().unwrap().message_scroll.offset(), 0);

        assert!(app.press_key(Key::Right), "Right steps past text too");
        app.work_now();
        assert_eq!(app.dialog.as_ref().unwrap().title, "c.txt");
        assert!(app.press_key(Key::Up));
        app.work_now();
        assert_eq!(app.dialog.as_ref().unwrap().title, "b.txt");
    }

    #[test]
    fn stepping_on_withdraws_the_reading_it_leaves_and_drops_its_answer() {
        let (_home, mut app) = window(&[("a.txt", b"first"), ("b.txt", b"second")]);
        choose(&mut app, "a.txt");
        assert!(space(&mut app));
        let left = app
            .take_preview_jobs()
            .into_iter()
            .find(|job| job.look.is_some());
        let left = left.expect("a look was asked for");
        assert!(app.press_key(Key::Right));
        assert!(left.look.as_ref().unwrap().withdrawn());
        assert!(!app.previewed(left.make_now()), "the old answer is dropped");
        assert!(app.look_loading());
        app.work_now();
        let dialog = app.dialog.as_ref().unwrap();
        assert!(dialog.message.contains("second"), "{}", dialog.message);

        assert!(app.press_key(Key::Left));
        let closed = app
            .take_preview_jobs()
            .into_iter()
            .find(|job| job.look.is_some());
        assert!(app.press_key(Key::Escape));
        let closed = closed.expect("a look was asked for");
        assert!(closed.look.as_ref().unwrap().withdrawn());
        assert!(!app.previewed(closed.make_now()));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn enter_opens_exactly_the_file_looked_at() {
        let (home, mut app) = window(&[("a.txt", b"first"), ("b.txt", b"second")]);
        choose(&mut app, "a.txt");
        assert!(space(&mut app));
        assert!(app.press_key(Key::Right));
        app.work_now();
        app.take_requests();
        assert!(app.press_key(Key::Enter));
        assert!(app.dialog.is_none());
        let opened = app.take_request_matching("an Open", |request| match request {
            Request::Open { path, .. } => Some(path),
            _ => None,
        });
        assert_eq!(opened, home.join("b.txt"));
    }

    #[test]
    fn a_file_named_as_a_key_is_never_read_and_an_answer_for_another_file_is_dropped() {
        let (_home, mut app) = window(&[("id_ed25519", b"secret"), ("plain.txt", b"text")]);
        choose(&mut app, "id_ed25519");
        assert!(space(&mut app));
        app.work_now();
        let dialog = app.dialog.as_ref().expect("the look");
        assert!(!dialog.message.contains("secret"), "{}", dialog.message);
        assert!(space(&mut app));
        choose(&mut app, "plain.txt");
        assert!(space(&mut app));
        assert!(space(&mut app), "put away before it was read");
        app.work_now();
        assert!(app.dialog.is_none(), "nothing is shown once it is put away");
    }
}
